//! Installed packages and activation state. A single atomic record selects immutable executables.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::builtin::{self, Feature};
use crate::extcatalog::{self, Catalog, MAX_PROGRAM, TARGET, digest, valid_digest};
use crate::extmanifest::{Manifest, valid_executable, valid_id};
use crate::filelock::FileLock;
use crate::upgrade::Version;

const RELEASE: &str = env!("CARGO_PKG_VERSION");
const PROGRAM: &str = if cfg!(windows) { "leaf.exe" } else { "leaf" };
const MAX_NATIVE: u64 = 256 * 1024 * 1024;
const MAX_STATE: u64 = 8 * 1024 * 1024;
static LOCAL: OnceLock<Result<State, String>> = OnceLock::new();

const RELEASE_KEY: &str = leaf_assets::RELEASE_KEY;

pub fn local() -> Result<&'static State, String> {
    if let Some(state) = LOCAL.get() {
        return state.as_ref().map_err(Clone::clone);
    }
    let state = if cfg!(test) || !crate::progress::default_path().is_absolute() {
        Ok(State::default())
    } else {
        Store::here().and_then(|store| store.load())
    };
    LOCAL.get_or_init(|| state).as_ref().map_err(Clone::clone)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub manifest: Manifest,
    pub sha256: String,
    pub source: Option<String>,
}

impl Installed {
    pub fn check(&self) -> Result<(), String> {
        self.manifest.check()?;
        if !valid_digest(&self.sha256)
            || self
                .source
                .as_ref()
                .is_some_and(|s| s.contains(char::is_control))
        {
            return Err("invalid installed extension metadata.".into());
        }
        Ok(())
    }

    /// Refuses an extension installed before a leaf release reserved its name.
    /// This isn't part of `check`: one such entry would make the whole record
    /// unreadable, and with it every other extension and built-in command.
    pub fn check_name(&self) -> Result<(), String> {
        let id = &self.manifest.id;
        if builtin::reserved(id) {
            return Err(format!(
                "`{id}` is now built into Leaf, so your `{id}` extension no longer runs. Run `leaf extension remove {id}` to remove it."
            ));
        }
        Ok(())
    }

    pub fn allowed(&self, catalog: Option<&Catalog>) -> Result<(), String> {
        self.check_name()?;
        let id = &self.manifest.id;
        if let Some(source) = &self.source {
            let listing = catalog.and_then(|c| c.find(id)).ok_or_else(|| {
                format!("no verified record for {id}. Refresh with `leaf extension list`.")
            })?;
            if &listing.source != source || listing.manifest.author != self.manifest.author {
                return Err(format!(
                    "the publisher of {id} has changed. Check `leaf extension info {id}`."
                ));
            }
            if listing.withdrawn.contains(&self.manifest.version) {
                return Err(format!(
                    "the publisher withdrew {id} {}. Run `leaf extension update {id}`.",
                    self.manifest.version
                ));
            }
            if Version::parse(&listing.manifest.version) < Version::parse(&self.manifest.version) {
                return Err(format!(
                    "the cached catalog predates {id} {}. Refresh with `leaf extension list`.",
                    self.manifest.version
                ));
            }
            if listing.manifest.version == self.manifest.version
                && (listing.manifest != self.manifest || listing.artifact()?.sha256 != self.sha256)
            {
                return Err(format!(
                    "the installed release of {id} doesn't match the signed catalog. Check `leaf extension info {id}`."
                ));
            }
        }
        Ok(())
    }

    fn replaces(&self, old: &Self) -> Result<(), String> {
        let id = &self.manifest.id;
        if old.source != self.source || old.manifest.author != self.manifest.author {
            return Err(format!(
                "the publisher or source of {id} changed. Check `leaf extension info {id}` and remove the old copy before installing from a new source."
            ));
        }
        if self.source.is_some() {
            if Version::parse(&old.manifest.version) > Version::parse(&self.manifest.version) {
                return Err(format!(
                    "refusing an older release of {id}. Use `leaf extension rollback {id}`."
                ));
            }
            if old.manifest.version == self.manifest.version
                && (old.sha256 != self.sha256 || old.manifest != self.manifest)
            {
                return Err(format!(
                    "the publisher changed {id} {}. Nothing changed.",
                    old.manifest.version
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Native {
    sha256: String,
    stamp: Option<FileStamp>,
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "lowercase")]
enum Retired {
    Community {
        id: String,
        sha256: String,
        executable: String,
    },
    Native {
        release: String,
        provider: String,
        sha256: String,
    },
}

impl Retired {
    fn community(package: Installed) -> Self {
        Self::Community {
            id: package.manifest.id,
            sha256: package.sha256,
            executable: package.manifest.executable,
        }
    }

    fn native(release: &str, provider: &str, old: &Native) -> Self {
        Self::Native {
            release: release.into(),
            provider: provider.into(),
            sha256: old.sha256.clone(),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Community {
                id,
                sha256,
                executable,
            } => valid_id(id) && valid_digest(sha256) && valid_executable(executable),
            Self::Native {
                release,
                provider,
                sha256,
            } => {
                valid_id(provider)
                    && valid_digest(sha256)
                    && (release == RELEASE_KEY
                        || release.split_once('/').is_some_and(|(version, target)| {
                            Version::parse(version).is_some_and(|v| v.to_string() == version)
                                && !target.is_empty()
                                && target
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                        }))
            }
        }
    }
}

fn local_release(key: &str) -> bool {
    key == RELEASE_KEY
        || key.split_once('/').is_some_and(|(version, target)| {
            target == TARGET && Version::parse(version).is_some_and(|v| v.to_string() == version)
        })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

#[cfg(unix)]
fn stamp(meta: &fs::Metadata) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    (meta.ctime_nsec() != 0 && meta.mtime_nsec() != 0).then(|| FileStamp {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.len(),
        changed: (meta.ctime(), meta.ctime_nsec()),
        modified: (meta.mtime(), meta.mtime_nsec()),
    })
}

#[cfg(not(unix))]
fn stamp(_: &fs::Metadata) -> Option<FileStamp> {
    None
}

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    pub profile: Option<String>,
    pub disabled: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub packages: BTreeMap<String, Installed>,
    pub previous: BTreeMap<String, Installed>,
    added: BTreeSet<String>,
    releases: BTreeMap<String, BTreeMap<String, Native>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<Host>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    retired: BTreeSet<Retired>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    release: String,
    path: PathBuf,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<FileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    swap: Option<Swap>,
}

impl Host {
    fn cleanup_swap(&self, published: bool) {
        if let Some(swap) = &self.swap
            && let Err(e) = swap.cleanup(&self.path, published)
        {
            eprintln!(
                "leaf: couldn't remove the installer backup in {} ({e}).",
                self.path.with_file_name(&swap.name).display()
            );
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Eq, PartialEq)]
struct FileId(u64, u64);

impl FileId {
    #[cfg(unix)]
    fn of(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        Ok(Self(info.dev(), info.ino()))
    }

    #[cfg(windows)]
    fn of(file: &File) -> io::Result<Self> {
        let info = winapi_util::file::information(file)?;
        Ok(Self(info.volume_serial_number(), info.file_index()))
    }

    fn directory(path: &Path) -> io::Result<Self> {
        if !path.symlink_metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        #[cfg(unix)]
        return Self::of(&File::open(path)?);
        #[cfg(windows)]
        return Self::of(winapi_util::Handle::from_path_any(path)?.as_file());
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Swap {
    name: String,
    directory: FileId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Previous>,
    #[serde(default)]
    refresh_already_queued: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
enum Previous {
    Absent,
    File(FileId),
    Link(PathBuf),
}

impl Previous {
    fn at(path: &Path) -> io::Result<Self> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::Absent),
            Err(e) => Err(e),
            Ok(info) if info.is_symlink() => fs::read_link(path).map(Self::Link),
            Ok(info) if info.is_file() => FileId::of(&File::open(path)?).map(Self::File),
            Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        }
    }
}

impl Swap {
    fn valid_name(name: &str) -> bool {
        name.strip_prefix(".leaf-swap-").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    }

    fn unpublished(&self, host: &Path, identity: &FileId) -> bool {
        let dir = host.with_file_name(&self.name);
        match FileId::directory(&dir) {
            Ok(id) if id == self.directory => {
                let staged = dir.join(PROGRAM);
                match staged.symlink_metadata() {
                    Ok(info) => {
                        return info.is_file()
                            && File::open(staged)
                                .and_then(|f| FileId::of(&f))
                                .as_ref()
                                .ok()
                                == Some(identity);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return false,
                }
                if !matches!(Previous::at(&dir.join("previous")), Ok(Previous::Absent)) {
                    return false;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
        self.previous.as_ref().is_some_and(|previous| {
            Previous::at(host)
                .as_ref()
                .is_ok_and(|current| current == previous)
        })
    }

    fn cleanup(&self, host: &Path, published: bool) -> io::Result<()> {
        if !Self::valid_name(&self.name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = host.with_file_name(&self.name);
        match FileId::directory(&dir) {
            Ok(id) if id == self.directory => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            _ => {
                return Err(io::Error::other(format!(
                    "{} is no longer the installer folder",
                    dir.display()
                )));
            }
        }
        for file in ["previous", PROGRAM] {
            if published && file == PROGRAM {
                continue;
            }
            if let Err(e) = fs::remove_file(dir.join(file))
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(e);
            }
        }
        fs::remove_dir(dir)
    }
}

impl State {
    fn requested(&self, feature: Feature) -> bool {
        !self.removed.contains(feature.id())
            && (self.profile.as_deref() == Some("standard")
                || (self.profile.as_deref() == Some("reader") && feature == Feature::Reader)
                || self.added.contains(feature.id()))
    }

    pub fn installed(&self, feature: Feature) -> bool {
        feature.linked()
            || (self.requested(feature) && self.native(feature.provider().id()).is_some())
    }

    /// Whether an extension installed before its name was reserved is still here.
    pub fn replaced(&self, id: &str) -> bool {
        self.packages
            .get(id)
            .is_some_and(|p| p.check_name().is_err())
    }

    fn native(&self, provider: &str) -> Option<&Native> {
        self.releases.get(RELEASE_KEY)?.get(provider)
    }

    fn check_host(&self, id: &str) -> Result<(), String> {
        if self
            .host
            .as_ref()
            .is_some_and(|host| host.release != RELEASE_KEY)
        {
            return Err(format!(
                "Leaf was replaced. Nothing changed. Run `leaf extension install {id}` again with the installed host."
            ));
        }
        Ok(())
    }

    fn check_update(&self, expected: &Installed) -> Result<(), String> {
        let id = &expected.manifest.id;
        match self.packages.get(id) {
            None => Err(format!(
                "{id} isn't installed. Run `leaf extension install {id}`."
            )),
            Some(current) if current != expected => Err(format!(
                "{id} changed during the update. Nothing changed. Run `leaf extension update {id}` again."
            )),
            Some(_) => Ok(()),
        }
    }

    pub fn enabled(&self, feature: Feature) -> bool {
        feature.supported()
            && self.installed(feature)
            && !self.disabled.contains(feature.id())
            && !self.removed.contains(feature.id())
    }

    pub fn profile(&self) -> &'static str {
        if builtin::linked().is_some() {
            return "linked";
        }
        match self.profile.as_deref() {
            Some("reader") => "reader",
            Some("standard") => "standard",
            _ => "custom",
        }
    }

    pub fn preset(&mut self, profile: &str) -> Result<(), String> {
        for &f in builtin::ALL {
            if self.requested(f) && self.native(f.provider().id()).is_some() {
                self.added.insert(f.id().into());
            }
        }
        self.change_profile(profile)
    }

    pub fn change_profile(&mut self, profile: &str) -> Result<(), String> {
        if !matches!(profile, "standard" | "reader" | "custom") {
            return Err("choose `leaf extension profile standard`, `reader` or `custom`.".into());
        }
        self.profile = Some(profile.into());
        for &feature in builtin::ALL {
            if profile == "standard" || (profile == "reader" && feature == Feature::Reader) {
                self.disabled.remove(feature.id());
            } else {
                self.disabled.insert(feature.id().into());
            }
        }
        Ok(())
    }

    pub fn toggle(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        if let Some(feature) = builtin::find(id)
            && !feature.supported()
        {
            return feature.require();
        }
        if enabled && builtin::find(id).is_some_and(Feature::linked) {
            self.removed.remove(id);
        }
        if !self.packages.contains_key(id) && !builtin::find(id).is_some_and(|f| self.installed(f))
        {
            return Err(format!(
                "`{id}` isn't installed. Run `leaf extension install {id}`."
            ));
        }
        if enabled {
            self.disabled.remove(id);
        } else {
            self.disabled.insert(id.into());
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        for (id, pkg) in self.packages.iter().chain(&self.previous) {
            pkg.check()?;
            if id != &pkg.manifest.id {
                return Err("extension name does not match its manifest.".into());
            }
        }
        if self
            .releases
            .values()
            .flatten()
            .any(|(id, record)| !valid_digest(&record.sha256) || !valid_id(id))
            || self.host.as_ref().is_some_and(|host| {
                !host.path.is_absolute()
                    || !valid_digest(&host.sha256)
                    || host.release.is_empty()
                    || host
                        .swap
                        .as_ref()
                        .is_some_and(|swap| !Swap::valid_name(&swap.name))
            })
            || self.retired.iter().any(|file| !file.valid())
            || self
                .disabled
                .iter()
                .chain(&self.removed)
                .chain(&self.added)
                .any(|id| !valid_id(id))
            || self
                .profile
                .as_deref()
                .is_some_and(|p| !matches!(p, "standard" | "reader" | "custom"))
        {
            return Err("invalid extension installation record.".into());
        }
        Ok(())
    }
}

pub struct Store {
    pub root: PathBuf,
    pub catalog_key: Option<String>,
}

pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    read_open(&open_file(path)?, path, limit)
}

fn open_file(path: &Path) -> Result<File, String> {
    let problem = |e: io::Error| format!("couldn't read {} ({e}).", path.display());
    if !path.symlink_metadata().map_err(problem)?.is_file() {
        return Err(format!("{} must be a regular file.", path.display()));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path).map_err(problem)
}

fn read_open(file: &File, path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let problem = |e: io::Error| format!("couldn't read {} ({e}).", path.display());
    let info = file.metadata().map_err(problem)?;
    if !info.is_file() || !(1..=limit).contains(&info.len()) {
        return Err(format!(
            "{} must be a regular file between 1 and {limit} bytes.",
            path.display()
        ));
    }
    let mut data = Vec::with_capacity(info.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut data)
        .map_err(problem)?;
    if data.len() as u64 != info.len() {
        return Err(format!(
            "{} changed while reading. Try again.",
            path.display()
        ));
    }
    Ok(data)
}

pub fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    persist(path, data, false).map(drop)
}

fn persist(path: &Path, data: &[u8], executable: bool) -> Result<File, String> {
    prepare_file(path, data, executable)?
        .persist(path)
        .map_err(|e| format!("couldn't save {} ({}).", path.display(), e.error))
}

fn prepare_file(path: &Path, data: &[u8], executable: bool) -> Result<NamedTempFile, String> {
    let folder = path.parent().ok_or("invalid extension directory.")?;
    let fail = |e: io::Error| format!("couldn't save {} ({e}).", path.display());
    fs::create_dir_all(folder).map_err(fail)?;
    let mut temp = NamedTempFile::new_in(folder).map_err(fail)?;
    temp.write_all(data).map_err(fail)?;
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(fail)?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    temp.as_file().sync_all().map_err(fail)?;
    Ok(temp)
}

impl Store {
    pub fn here() -> Result<Self, String> {
        let root = crate::progress::default_path().with_file_name("extensions");
        if !root.is_absolute() {
            return Err(
                "set HOME or XDG_DATA_HOME to an absolute path before managing extensions.".into(),
            );
        }
        let store = Self {
            root,
            catalog_key: option_env!("LEAF_EXTENSION_PUBLIC_KEY").map(str::to_owned),
        };
        store.check_folder(&store.root)?;
        Ok(store)
    }

    fn check_folder(&self, folder: &Path) -> Result<(), String> {
        for dir in folder.ancestors() {
            if !dir.starts_with(&self.root) {
                break;
            }
            match dir.symlink_metadata() {
                Ok(meta) if !meta.is_dir() => {
                    return Err(format!(
                        "{} isn't a regular extension directory. Restore it before managing extensions.",
                        dir.display()
                    ));
                }
                Err(e)
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    return Err(format!("couldn't inspect {} ({e}).", dir.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn lock(&self) -> Result<File, String> {
        self.lock_with(|retry| {
            if cfg!(test) {
                Ok(())
            } else {
                crate::plugin::notify_install(retry)
            }
        })
    }

    fn lock_with(&self, notify: impl Fn(bool) -> Result<(), String>) -> Result<File, String> {
        let mut lock = self.acquire()?;
        loop {
            self.recover_swap()?;
            let Some((delivery, retry)) = self.claim_refresh()? else {
                return Ok(lock);
            };
            lock.unlock().map_err(|e| {
                format!(
                    "couldn't unlock {} before refreshing Rex ({e}).",
                    self.root.display()
                )
            })?;
            drop(lock);
            let result = notify(retry);
            lock = self.acquire()?;
            drop(delivery);
            if let Err(why) = result {
                eprintln!(
                    "leaf: the extension changes are saved, but Rex's palette didn't update ({why}). Run `leaf version` to retry."
                );
                self.recover_swap()?;
                return Ok(lock);
            }
            fs::remove_file(self.refreshing())
                .map_err(|e| format!("couldn't finish the Rex refresh ({e})."))?;
        }
    }

    fn acquire(&self) -> Result<File, String> {
        let fail = |e: io::Error| format!("couldn't lock {} ({e}).", self.root.display());
        self.check_folder(&self.root)?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&self.root).map_err(fail)?;
        if self
            .root
            .join("lock")
            .symlink_metadata()
            .is_ok_and(|m| !m.is_file())
        {
            return Err("the extension lock must be a regular file.".into());
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(self.root.join("lock"))
            .map_err(fail)?;
        lock.lock().map_err(fail)?;
        Ok(lock)
    }

    fn record(&self) -> PathBuf {
        self.root.join("state.json")
    }

    fn pending(&self) -> PathBuf {
        self.root.join("pending.json")
    }

    fn refresh_marker(&self) -> PathBuf {
        self.root.join("refresh-rex")
    }

    fn refreshing(&self) -> PathBuf {
        self.root.join("refreshing-rex")
    }

    pub fn resume_install(&self) -> Result<(), String> {
        for path in [self.pending(), self.refresh_marker(), self.refreshing()] {
            match path.symlink_metadata() {
                Ok(_) => {
                    drop(self.lock()?);
                    break;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(e) => return Err(format!("couldn't check for an interrupted install ({e}).")),
            }
        }
        Ok(())
    }

    fn claim_refresh(&self) -> Result<Option<(FileLock, bool)>, String> {
        let path = self.refreshing();
        let fail = |e| format!("couldn't start the Rex refresh ({e}).");
        let (delivery, retry) = if path.try_exists().map_err(fail)? {
            (open_file(&path)?, true)
        } else if self.refresh_marker().try_exists().map_err(fail)? {
            (File::create_new(&path).map_err(fail)?, false)
        } else {
            return Ok(None);
        };
        let delivery = match FileLock::try_new(delivery) {
            Ok(lock) => lock,
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(e)) => return Err(fail(e)),
        };
        self.clear_refresh()?;
        Ok(Some((delivery, retry)))
    }

    fn clear_refresh(&self) -> Result<(), String> {
        match fs::remove_dir(self.refresh_marker()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("couldn't clear the Rex refresh marker ({e}).")),
        }
    }

    fn discard_pending(&self, host: Option<&Host>) -> Result<(), String> {
        if !host
            .and_then(|h| h.swap.as_ref())
            .is_some_and(|swap| swap.refresh_already_queued)
        {
            self.clear_refresh()?;
        }
        let pending = self.pending();
        fs::remove_file(&pending)
            .map_err(|e| format!("couldn't clear {} ({e}).", pending.display()))
    }

    fn recover_swap(&self) -> Result<(), String> {
        let pending = self.pending();
        let Some(next) = self.read_record(&pending)? else {
            if self.refresh_marker().exists()
                && let Some(host) = self.active()?.host
            {
                host.cleanup_swap(true);
            }
            return Ok(());
        };
        let host = next
            .host
            .ok_or("the pending installation has no host. Run the Leaf installer again.")?;
        let Some(identity) = &host.identity else {
            return Err("the pending installation has no staged host identity. Restore the previous host before retrying the installer.".into());
        };
        let published = match host.path.symlink_metadata() {
            Ok(info) if info.is_file() => {
                let file = open_file(&host.path)?;
                let id = FileId::of(&file)
                    .map_err(|e| format!("couldn't identify {} ({e}).", host.path.display()))?;
                if &id == identity
                    && digest(&read_open(&file, &host.path, MAX_NATIVE)?) != host.sha256
                {
                    return Err(format!(
                        "{} changed during installation. The installer backup is unchanged.",
                        host.path.display()
                    ));
                }
                &id == identity
            }
            Ok(_) => false,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(format!(
                    "couldn't inspect {} ({e}). Retry the installation.",
                    host.path.display()
                ));
            }
        };
        if published {
            self.commit_swap()?;
        } else {
            if let Some(swap) = &host.swap
                && !swap.unpublished(&host.path, identity)
            {
                return Err(format!(
                    "couldn't verify the staged, installed or restored host. The backup in {} is unchanged.",
                    host.path.with_file_name(&swap.name).display()
                ));
            }
            self.discard_pending(Some(&host))?;
        }
        host.cleanup_swap(published);
        Ok(())
    }

    fn commit_swap(&self) -> Result<(), String> {
        if let Err(e) = fs::create_dir(self.refresh_marker())
            && !(e.kind() == io::ErrorKind::AlreadyExists
                && self
                    .refresh_marker()
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir()))
        {
            return Err(format!("couldn't record the pending Rex refresh ({e})."));
        }
        fs::rename(self.pending(), self.record())
            .map_err(|e| format!("couldn't save {} ({e}).", self.record().display()))
    }

    pub fn load(&self) -> Result<State, String> {
        self.resume_install()?;
        self.active()
    }

    fn active(&self) -> Result<State, String> {
        Ok(self.read_record(&self.record())?.unwrap_or_default())
    }

    fn read_record(&self, path: &Path) -> Result<Option<State>, String> {
        match path.symlink_metadata() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(format!("couldn't inspect {} ({e}).", path.display())),
            Ok(_) => {}
        }
        let state: State = serde_json::from_slice(&read(path, MAX_STATE)?).map_err(|e| {
            format!(
                "couldn't read {} ({e}). Restore the last valid file.",
                path.display()
            )
        })?;
        state.validate()?;
        Ok(Some(state))
    }

    fn prepare_record(&self, state: &State) -> Result<NamedTempFile, String> {
        state.validate()?;
        let data = serde_json::to_vec(state).map_err(|e| e.to_string())?;
        if data.len() as u64 > MAX_STATE {
            return Err("the extension list exceeds the size limit. Nothing changed.".into());
        }
        prepare_file(&self.record(), &data, false)
    }

    fn save(&self, state: &State) -> Result<(), String> {
        self.commit_record(self.prepare_record(state)?)
    }

    fn commit_record(&self, record: NamedTempFile) -> Result<(), String> {
        record
            .persist(self.record())
            .map(drop)
            .map_err(|e| format!("couldn't save {} ({}).", self.record().display(), e.error))
    }

    pub fn edit<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, String>,
    ) -> Result<T, String> {
        let _lock = self.lock()?;
        let mut state = self.active()?;
        let result = change(&mut state)?;
        self.save(&state)?;
        self.retry_cleanup(&mut state);
        Ok(result)
    }

    fn native_path(&self, id: &str, hash: &str) -> PathBuf {
        self.native_folder(id).join(hash).join(PROGRAM)
    }

    fn native_folder(&self, id: &str) -> PathBuf {
        self.root
            .join("builtin")
            .join(RELEASE)
            .join(TARGET)
            .join(id)
    }

    fn remove_native(&self, dir: &Path, hash: &str) -> Result<(), String> {
        self.remove_program(dir, hash, PROGRAM)
    }

    fn remove_program(&self, dir: &Path, hash: &str, name: &str) -> Result<(), String> {
        let folder = dir.join(hash);
        self.check_folder(&folder)?;
        let program = folder.join(name);
        if let Err(e) = fs::remove_file(&program)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("couldn't remove {} ({e}).", program.display()));
        }
        let _ = fs::remove_dir(&folder);
        let _ = fs::remove_dir(dir);
        Ok(())
    }

    fn verified_native(&self, id: &str, native: &Native) -> Result<PathBuf, String> {
        let path = self.native_path(id, &native.sha256);
        self.check_folder(&self.native_folder(id).join(&native.sha256))?;
        let reinstall =
            || format!("{id} is missing or has changed. Run `leaf extension install {id}`.");
        let meta = path.symlink_metadata().map_err(|_| reinstall())?;
        if !meta.is_file() || !(1..=MAX_NATIVE).contains(&meta.len()) {
            return Err(reinstall());
        }
        if !executable(&meta) {
            return Err(reinstall());
        }
        if native.stamp.is_some() && stamp(&meta) == native.stamp {
            return Ok(path);
        }
        let mut digest = Sha256::new();
        let mut file = File::open(&path)
            .map_err(|_| reinstall())?
            .take(MAX_NATIVE + 1);
        let mut chunk = [0; 64 * 1024];
        loop {
            let n = file.read(&mut chunk).map_err(|_| reinstall())?;
            if n == 0 {
                break;
            }
            digest.update(&chunk[..n]);
        }
        if crate::upgrade::hex(&digest.finalize()) != native.sha256 {
            return Err(reinstall());
        }
        Ok(path)
    }

    fn path(&self, package: &Installed) -> PathBuf {
        self.root
            .join("community")
            .join(&package.manifest.id)
            .join(&package.sha256)
            .join(&package.manifest.executable)
    }

    pub fn verified(&self, package: &Installed) -> Result<PathBuf, String> {
        package.check()?;
        let path = self.path(package);
        self.check_folder(path.parent().ok_or("invalid extension directory.")?)?;
        let bytes = read(&path, MAX_PROGRAM)?;
        if digest(&bytes) != package.sha256
            || !path.symlink_metadata().is_ok_and(|m| executable(&m))
        {
            return Err(format!(
                "{} has changed since installation. Reinstall it from a trusted source.",
                package.manifest.id
            ));
        }
        Ok(path)
    }

    /// Checks a package against the cached catalog, which a local install doesn't need.
    pub fn check_allowed(&self, package: &Installed) -> Result<(), String> {
        // Removal is the fix for a reserved name, even if the catalog can't be read.
        package.check_name()?;
        let catalog = match package.source {
            Some(_) => Catalog::cached(self)?,
            None => None,
        };
        package.allowed(catalog.as_ref())
    }

    pub fn up_to_date(&self, expected: &Installed, package: &Installed) -> Result<bool, String> {
        let _lock = self.lock()?;
        let mut state = self.active()?;
        state.check_update(expected)?;
        if expected != package || self.verified(expected).is_err() {
            return Ok(false);
        }
        package.allowed(Catalog::cached(self)?.as_ref())?;
        self.retry_cleanup(&mut state);
        Ok(true)
    }

    pub fn install(
        &self,
        package: Installed,
        bytes: &[u8],
        update: Option<&Installed>,
    ) -> Result<(), String> {
        package.check()?;
        let id = package.manifest.id.clone();
        builtin::check_name(&id)?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_PROGRAM || package.sha256 != digest(bytes) {
            return Err(format!(
                "the download for {id} did not match its checksum. Nothing changed."
            ));
        }
        self.edit(|state| {
            if let Some(expected) = update {
                if expected.manifest.id != id {
                    return Err("the downloaded extension ID changed. Nothing changed.".into());
                }
                state.check_update(expected)?;
            }
            self.check_allowed(&package)?;
            if let Some(old) = state.packages.get(&id) {
                package.replaces(old)?;
                if old != &package
                    && let Some(retired) = state.previous.insert(id.clone(), old.clone())
                {
                    state.retired.insert(Retired::community(retired));
                }
            } else {
                state.disabled.remove(&id);
            }
            self.install_program(&self.path(&package), bytes)?;
            state.packages.insert(id.clone(), package);
            Ok(())
        })
    }

    pub fn cleanup(&self) -> Result<(), String> {
        let _lock = self.lock()?;
        self.collect(&mut self.active()?)
    }

    fn retry_cleanup(&self, state: &mut State) {
        if let Err(why) = self.collect(state) {
            eprintln!(
                "leaf: the extension selection is saved, but cleanup is incomplete. {why} Run `leaf extension cleanup` to retry."
            );
        }
    }

    fn remove_community(
        &self,
        id: &str,
        sha256: &str,
        executable: &str,
        keep: [Option<&Installed>; 2],
    ) -> Result<(), String> {
        let dir = self.root.join("community").join(id);
        let folder = dir.join(sha256);
        let retired = folder.join(executable);
        for package in keep.into_iter().flatten() {
            if package.sha256 != sha256 {
                continue;
            }
            let name = &package.manifest.executable;
            if name == executable {
                return Ok(());
            }
            if name.eq_ignore_ascii_case(executable) {
                self.check_folder(&folder)?;
                let active = folder.join(name);
                let same = || -> io::Result<bool> {
                    if !retired.symlink_metadata()?.is_file()
                        || !active.symlink_metadata()?.is_file()
                    {
                        return Ok(false);
                    }
                    same_file::is_same_file(&retired, &active)
                };
                match same() {
                    Ok(true) => return Ok(()),
                    Ok(false) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(format!("couldn't compare installed files for {id} ({e})."));
                    }
                }
            }
        }
        self.remove_program(&dir, sha256, executable)
    }

    fn collect(&self, state: &mut State) -> Result<(), String> {
        let before = state.retired.len();
        let mut error = None;
        state.retired.retain(|file| {
            let result = match file {
                Retired::Community {
                    id,
                    sha256,
                    executable,
                } => self.remove_community(
                    id,
                    sha256,
                    executable,
                    [state.packages.get(id), state.previous.get(id)],
                ),
                Retired::Native {
                    release,
                    provider,
                    sha256,
                } => {
                    if !local_release(release) {
                        return true;
                    }
                    if state
                        .releases
                        .get(release)
                        .and_then(|r| r.get(provider))
                        .is_some_and(|p| &p.sha256 == sha256)
                    {
                        return false;
                    }
                    self.remove_native(
                        &self.root.join("builtin").join(release).join(provider),
                        sha256,
                    )
                }
            };
            if let Err(why) = result {
                error.get_or_insert(why);
                return true;
            }
            false
        });
        if before != state.retired.len() {
            self.save(state)?;
        }
        error.map_or(Ok(()), Err)
    }

    /// Removes a community extension or a built-in feature. If a feature took
    /// the name of an installed extension, the extension goes first.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        if let Some(feature) = builtin::find(id)
            && !self.load()?.packages.contains_key(id)
        {
            if feature.linked() {
                return Err(format!(
                    "{id} is linked into this portable build. Run `leaf extension disable {id}` or use the modular installer to remove its files."
                ));
            }
            let _lock = self.lock()?;
            let mut state = self.active()?;
            if !state.installed(feature) {
                return Err(format!("{id} isn't installed."));
            }
            state.removed.insert(id.into());
            state.added.remove(id);
            state.disabled.remove(id);
            let provider = feature.provider();
            let last = !builtin::ALL
                .iter()
                .any(|f| f.provider() == provider && state.installed(*f));
            if last {
                for (key, packages) in &mut state.releases {
                    if local_release(key)
                        && let Some(old) = packages.remove(provider.id())
                    {
                        state
                            .retired
                            .insert(Retired::native(key, provider.id(), &old));
                    }
                }
            }
            self.save(&state)?;
            self.retry_cleanup(&mut state);
            return Ok(());
        }
        self.edit(|state| {
            let current = state
                .packages
                .remove(id)
                .ok_or_else(|| format!("{id} isn't installed."))?;
            state.retired.insert(Retired::community(current));
            if let Some(previous) = state.previous.remove(id) {
                state.retired.insert(Retired::community(previous));
            }
            // A built-in feature that took the name shares this flag.
            if builtin::find(id).is_none() {
                state.disabled.remove(id);
            }
            Ok(())
        })
    }

    pub fn rollback(&self, id: &str) -> Result<(), String> {
        self.edit(|state| {
            let old = state
                .previous
                .remove(id)
                .ok_or_else(|| format!("there's no previous version of {id}."))?;
            self.check_allowed(&old)?;
            self.verified(&old)?;
            if let Some(current) = state.packages.insert(id.to_owned(), old) {
                state.previous.insert(id.to_owned(), current);
            }
            Ok(())
        })
    }

    pub fn provision(&self, dir: &Path, profile: &str, options: &[String]) -> Result<(), String> {
        let host = std::env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|e| e.to_string())?;
        if !dir.is_absolute()
            || !dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            || dir.canonicalize().ok().as_ref() != Some(&host.with_file_name("extensions"))
        {
            return Err("provision only installs the extensions folder beside the staged host. Run the Leaf installer.".into());
        }
        let (upgrade, destination) = match options {
            [] => (false, None),
            [flag, path] if matches!(flag.as_str(), "--install" | "--upgrade") => {
                let dest = Path::new(path);
                let stage = host.parent().ok_or("missing installer directory")?;
                if !dest.is_absolute()
                    || !stage.file_name().is_some_and(|name| {
                        let name = name.to_string_lossy();
                        name.starts_with(".leaf-install")
                            || (flag == "--upgrade" && name.starts_with(".leaf-upgrade-"))
                    })
                    || dest.parent().and_then(|p| p.canonicalize().ok()).as_deref()
                        != stage.parent()
                {
                    return Err("the installer must stage Leaf in the destination folder.".into());
                }
                (flag == "--upgrade", Some(dest))
            }
            _ => return Err("unexpected provision options. Run the Leaf installer.".into()),
        };
        self.provision_from(dir, profile, upgrade, download_native, |state| {
            if let Some(dest) = destination {
                self.replace_host(state, &host, dest)
            } else {
                self.save(state)
            }
        })?;
        if destination.is_some() {
            if let Err(why) = self.resume_install() {
                eprintln!(
                    "leaf: the host and profile are installed, but the Rex refresh is pending ({why}). Run `leaf version` to retry."
                );
            }
        } else {
            crate::plugin::notify_extensions_changed();
        }
        Ok(())
    }

    fn prepare_swap(&self, state: &mut State, next: &Path, dest: &Path) -> Result<(), String> {
        let file = open_file(next)?;
        let bytes = read_open(&file, next, MAX_NATIVE)?;
        let identity =
            FileId::of(&file).map_err(|e| format!("couldn't identify the staged host ({e})."))?;
        let swap = if let Some(dir) = next.parent()
            && dir.parent() == dest.parent()
            && next.file_name().is_some_and(|name| name == PROGRAM)
            && let Some(name) = dir
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|name| Swap::valid_name(name))
        {
            Some(Swap {
                name: name.into(),
                directory: FileId::directory(dir)
                    .map_err(|e| format!("couldn't identify the installer folder ({e})."))?,
                previous: Some(
                    Previous::at(&dir.join("previous"))
                        .map_err(|e| format!("couldn't identify the installer backup ({e})."))?,
                ),
                refresh_already_queued: self
                    .refresh_marker()
                    .try_exists()
                    .map_err(|e| format!("couldn't check the previous Rex refresh ({e})."))?,
            })
        } else {
            None
        };
        state.host = Some(Host {
            release: RELEASE_KEY.into(),
            path: dest.into(),
            sha256: digest(&bytes),
            identity: Some(identity),
            swap,
        });
        self.prepare_record(state)?
            .persist(self.pending())
            .map(drop)
            .map_err(|e| {
                format!(
                    "couldn't stage the installation ({}). Nothing changed.",
                    e.error
                )
            })
    }

    fn replace_host(&self, state: &mut State, host: &Path, dest: &Path) -> Result<(), String> {
        let fail = |e: io::Error| {
            format!(
                "couldn't replace {} ({e}). The active profile is unchanged.",
                dest.display()
            )
        };
        let swap = tempfile::Builder::new()
            .prefix(".leaf-swap-")
            .tempdir_in(dest.parent().ok_or("missing destination folder")?)
            .map_err(fail)?;
        let previous = swap.path().join("previous");
        let existed = match dest.symlink_metadata() {
            Ok(meta) if meta.is_symlink() && dest.is_file() => {
                let target = fs::read_link(dest).map_err(fail)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, &previous).map_err(fail)?;
                #[cfg(windows)]
                if let Err(error) = std::os::windows::fs::symlink_file(&target, &previous) {
                    fs::hard_link(dest, &previous).map_err(fail)?;
                    if fs::read_link(&previous).ok().as_ref() != Some(&target) {
                        return Err(fail(error));
                    }
                }
                true
            }
            Ok(meta) if meta.is_file() => {
                fs::hard_link(dest, &previous)
                    .or_else(|_| fs::copy(dest, &previous).map(drop))
                    .map_err(fail)?;
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Ok(_) => {
                return Err(format!(
                    "{} isn't a regular file. Nothing changed.",
                    dest.display()
                ));
            }
            Err(e) => return Err(fail(e)),
        };
        let next = swap.path().join(PROGRAM);
        fs::copy(host, &next).map_err(fail)?;
        File::options()
            .read(true)
            .write(cfg!(windows))
            .open(&next)
            .and_then(|file| file.sync_all())
            .map_err(fail)?;
        self.prepare_swap(state, &next, dest)?;
        if let Err(why) = fs::rename(&next, dest) {
            fs::remove_file(self.pending()).map_err(fail)?;
            return Err(fail(why));
        }
        if let Err(error) = self.commit_swap() {
            let restore = if existed {
                fs::rename(&previous, dest)
            } else {
                fs::remove_file(dest)
            };
            if let Err(why) = restore {
                let backup = swap.keep();
                return Err(format!(
                    "{error} Couldn't restore {} ({why}). Installer files are in {}.",
                    dest.display(),
                    backup.display()
                ));
            }
            self.discard_pending(state.host.as_ref())?;
            return Err(error);
        }
        Ok(())
    }

    fn provision_from(
        &self,
        dir: &Path,
        profile: &str,
        upgrade: bool,
        download: impl Fn(&str) -> Result<Vec<u8>, String>,
        commit: impl FnOnce(&mut State) -> Result<(), String>,
    ) -> Result<(), String> {
        let _lock = self.lock()?;
        let mut state = self.active()?;
        if upgrade {
            if state.profile() != profile {
                return Err("the extension profile changed during the download. Nothing changed. Run `leaf upgrade` again.".into());
            }
        } else if state.profile.as_deref() != Some(profile) {
            if state.profile.is_none() && profile == "standard" {
                state.profile = Some(profile.into());
            } else {
                state.change_profile(profile)?;
            }
        }
        let mut packages = BTreeMap::new();
        let result = self.stage(dir, profile, &state, &mut packages, download);
        if let Err(why) = result {
            self.discard_unused(&packages, &state);
            return Err(why);
        }
        let previous = state.releases.insert(RELEASE_KEY.into(), packages);
        if let Some(old) = &previous {
            for (id, file) in old {
                if state.native(id).is_none_or(|p| p.sha256 != file.sha256) {
                    state.retired.insert(Retired::native(RELEASE_KEY, id, file));
                }
            }
        }
        if let Err(why) = commit(&mut state) {
            if self.pending().try_exists().unwrap_or(true) {
                return Err(why);
            }
            let staged = state.releases.remove(RELEASE_KEY).unwrap_or_default();
            if let Some(old) = previous {
                state.releases.insert(RELEASE_KEY.into(), old);
            }
            self.discard_unused(&staged, &state);
            return Err(why);
        }
        self.retry_cleanup(&mut state);
        Ok(())
    }

    fn discard_unused(&self, packages: &BTreeMap<String, Native>, state: &State) {
        for (id, old) in packages {
            if state.native(id).is_none_or(|p| p.sha256 != old.sha256)
                && let Err(why) = self.remove_native(&self.native_folder(id), &old.sha256)
            {
                eprintln!("leaf: {why}");
            }
        }
    }

    fn stage(
        &self,
        dir: &Path,
        profile: &str,
        state: &State,
        packages: &mut BTreeMap<String, Native>,
        download: impl Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
        for &f in builtin::ALL {
            let id = f.id();
            let bundled = profile == "standard" || (profile == "reader" && f == Feature::Reader);
            if f.provider() != f
                || !f.supported()
                || !builtin::ALL
                    .iter()
                    .any(|&s| s.provider() == f && state.requested(s))
            {
                continue;
            }
            let path = dir.join(format!("{id}{}", std::env::consts::EXE_SUFFIX));
            let data = if bundled {
                read(&path, MAX_NATIVE)?
            } else if let Some(native) = state.native(id)
                && self.verified_native(id, native).is_ok()
            {
                packages.insert(id.to_owned(), native.clone());
                continue;
            } else {
                download(id)?
            };
            packages.insert(id.into(), self.install_native(id, &data)?);
        }
        Ok(())
    }

    pub fn add_native(&self, feature: Feature) -> Result<(), String> {
        let id = feature.id();
        if !feature.supported() {
            return feature.require();
        }
        if feature.linked() {
            return Err(format!(
                "{id} is already linked. Run `leaf extension enable {id}`."
            ));
        }
        let provider = feature.provider().id();
        self.edit(|state| {
            state.check_host(id)?;
            if state
                .native(provider)
                .is_none_or(|native| self.verified_native(provider, native).is_err())
            {
                let data = download_native(provider)?;
                let old = state
                    .releases
                    .entry(RELEASE_KEY.into())
                    .or_default()
                    .insert(provider.into(), self.install_native(provider, &data)?);
                if let Some(file) = old {
                    state
                        .retired
                        .insert(Retired::native(RELEASE_KEY, provider, &file));
                }
            }
            state.added.insert(id.into());
            state.removed.remove(id);
            state.disabled.remove(id);
            Ok(())
        })
    }

    fn install_native(&self, id: &str, data: &[u8]) -> Result<Native, String> {
        if !(1..=MAX_NATIVE).contains(&(data.len() as u64)) {
            return Err(format!(
                "the {id} program must be between 1 and {MAX_NATIVE} bytes. Nothing changed."
            ));
        }
        let sha256 = digest(data);
        let file = self.install_program(&self.native_path(id, &sha256), data)?;
        let stamp = file.metadata().ok().and_then(|m| stamp(&m));
        Ok(Native { sha256, stamp })
    }

    fn install_program(&self, path: &Path, data: &[u8]) -> Result<File, String> {
        self.check_folder(path.parent().ok_or("invalid extension directory.")?)?;
        persist(path, data, true)
    }
}

#[cfg(unix)]
fn executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777 == 0o700
}

#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    true
}

fn download_native(provider: &str) -> Result<Vec<u8>, String> {
    let url = format!(
        "https://github.com/DeepanshuMishraa/leaf/releases/download/v{RELEASE}/leaf-extension-{provider}-{TARGET}{}",
        std::env::consts::EXE_SUFFIX
    );
    let sum = extcatalog::fetch(&format!("{url}.sha256"), 1024)?;
    let data = extcatalog::fetch(&url, MAX_NATIVE)?;
    let hash = digest(&data);
    if std::str::from_utf8(&sum)
        .ok()
        .and_then(|s| s.split_whitespace().next())
        != Some(&hash)
    {
        return Err(format!(
            "the download for {provider} failed verification. Nothing changed."
        ));
    }
    Ok(data)
}

pub fn launch(feature: Feature, args: &[String]) -> Result<ExitCode, String> {
    let store = Store::here()?;
    let id = feature.provider().id();
    let native = local()?
        .native(id)
        .ok_or_else(|| format!("run `leaf extension install {id}`."))?;
    let path = store.verified_native(id, native)?;
    let mut command = Command::new(path);
    if feature == Feature::Models {
        command.arg(
            std::path::absolute(args.last().ok_or("name a 3D model file.")?)
                .map_err(|e| e.to_string())?,
        );
    } else {
        command.args(args);
    }
    command.env("LEAF_HOST", crate::executable().map_err(|e| e.to_string())?);
    crate::resume::pass_to(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(format!(
            "couldn't start the {id} extension ({}).",
            command.exec()
        ))
    }
    #[cfg(not(unix))]
    {
        command
            .status()
            .map(|s| ExitCode::from(s.code().unwrap_or(1) as u8))
            .map_err(|e| format!("couldn't start the {id} extension ({e})."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(home: &Path) -> Store {
        Store {
            root: home.join("extensions"),
            catalog_key: None,
        }
    }

    #[test]
    fn an_upgrade_preserves_implicit_custom_and_stops_if_the_profile_changed() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        store
            .edit(|s| {
                s.added.insert("board".into());
                s.disabled.insert("reader".into());
                Ok(())
            })
            .unwrap();
        let before = fs::read(store.record()).unwrap();
        let upgrade = |profile: &str, bytes: &[u8]| {
            store.provision_from(
                home.path(),
                profile,
                true,
                |id| {
                    assert_eq!(id, "board");
                    Ok(bytes.to_vec())
                },
                |s| store.save(s),
            )
        };
        assert!(
            upgrade("reader", b"board")
                .unwrap_err()
                .contains("profile changed")
        );
        assert!(upgrade("custom", &[]).is_err());
        assert!(!store.native_folder("board").exists());
        assert_eq!(fs::read(store.record()).unwrap(), before);
        upgrade("custom", b"board").unwrap();
        let state = store.load().unwrap();
        assert!(state.profile.is_none());
        assert!(state.requested(Feature::Board));
        assert!(!state.disabled.contains("board"));
        assert!(state.disabled.contains("reader"));
        store
            .verified_native("board", state.native("board").unwrap())
            .unwrap();
    }

    #[test]
    fn same_release_recovery_only_activates_and_notifies_after_the_host_rename() {
        for (published, committed) in [(false, false), (true, false), (true, true)] {
            let home = tempfile::tempdir().unwrap();
            let store = store(home.path());
            let dest = home.path().join(PROGRAM);
            let dir = home.path().join(".leaf-swap-this");
            let other = home.path().join(".leaf-swap-other");
            fs::create_dir(&dir).unwrap();
            fs::create_dir(&other).unwrap();
            fs::write(other.join("previous"), b"unrelated").unwrap();
            let next = dir.join(PROGRAM);
            fs::write(&dest, b"same host").unwrap();
            fs::copy(&dest, &next).unwrap();
            fs::hard_link(&dest, dir.join("previous")).unwrap();
            let mut state = State::default();
            state.change_profile("standard").unwrap();
            store.save(&state).unwrap();
            state.change_profile("reader").unwrap();
            store.prepare_swap(&mut state, &next, &dest).unwrap();
            if published {
                fs::rename(&next, &dest).unwrap();
            }
            if committed {
                store.commit_swap().unwrap();
                assert!(store.refresh_marker().is_dir());
                assert!(!store.pending().exists());
            }
            let notified = std::cell::Cell::new(0);
            let recover = |retry: bool| {
                assert!(!retry);
                let lock = File::options()
                    .read(true)
                    .write(true)
                    .open(store.root.join("lock"))
                    .unwrap();
                lock.try_lock()
                    .expect("Rex must be able to read the selection during reload");
                drop(lock);
                assert!(store.refreshing().is_file());
                assert_eq!(store.load().unwrap().profile(), "reader");
                notified.set(notified.get() + 1);
                Ok(())
            };
            drop(store.lock_with(recover).unwrap());
            drop(store.lock_with(recover).unwrap());
            assert_eq!(notified.get(), usize::from(published));
            assert_eq!(
                store.load().unwrap().profile(),
                if published { "reader" } else { "standard" }
            );
            assert!(!store.pending().exists());
            assert!(!store.refresh_marker().exists());
            assert!(!store.refreshing().exists());
            assert!(!dir.exists());
            assert_eq!(fs::read(other.join("previous")).unwrap(), b"unrelated");
        }
    }

    #[test]
    fn an_interrupted_or_failed_notification_is_retried_after_unlock() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let lock = store.acquire().unwrap();
        fs::create_dir(store.refresh_marker()).unwrap();
        let (delivery, retry) = store.claim_refresh().unwrap().unwrap();
        assert!(!retry);
        drop(lock);
        drop(delivery);
        drop(
            store
                .lock_with(|retry| {
                    assert!(retry);
                    drop(store.lock_with(|_| panic!("recursive notification"))?);
                    Err("Rex offline".into())
                })
                .unwrap(),
        );
        assert!(store.refreshing().is_file());
        drop(
            store
                .lock_with(|retry| {
                    assert!(retry);
                    Ok(())
                })
                .unwrap(),
        );
        assert!(!store.refreshing().exists());
        drop(store.lock_with(|_| panic!("already delivered")).unwrap());
    }

    #[test]
    fn discarding_an_unpublished_swap_does_not_cancel_an_earlier_refresh() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let dir = home.path().join(".leaf-swap-cancelled");
        let dest = home.path().join(PROGRAM);
        let next = dir.join(PROGRAM);
        fs::create_dir(&dir).unwrap();
        fs::write(&next, b"staged").unwrap();
        let mut state = State::default();
        state.change_profile("standard").unwrap();
        store.save(&state).unwrap();
        fs::create_dir(store.refresh_marker()).unwrap();
        state.change_profile("reader").unwrap();
        store.prepare_swap(&mut state, &next, &dest).unwrap();
        let notified = std::cell::Cell::new(0);
        drop(
            store
                .lock_with(|_| {
                    assert_eq!(store.active()?.profile(), "standard");
                    notified.set(notified.get() + 1);
                    Ok(())
                })
                .unwrap(),
        );
        assert_eq!(notified.get(), 1);
        assert!(!store.pending().exists());
        assert!(!store.refresh_marker().exists());
    }

    #[test]
    fn recovery_accepts_an_empty_previous_host_but_not_an_empty_published_host() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let dest = home.path().join(PROGRAM);
        let dir = home.path().join(".leaf-swap-empty");
        let next = dir.join(PROGRAM);
        let mut state = State::default();
        state.change_profile("reader").unwrap();
        fs::write(&dest, b"").unwrap();
        for published in [false, true] {
            fs::create_dir(&dir).unwrap();
            fs::hard_link(&dest, dir.join("previous")).unwrap();
            fs::write(&next, b"new").unwrap();
            store.prepare_swap(&mut state, &next, &dest).unwrap();
            if published {
                fs::rename(&next, &dest).unwrap();
                fs::write(&dest, b"").unwrap();
            }
            let result = store.lock_with(|_| panic!("not activated"));
            assert_eq!(result.is_err(), published);
            assert_eq!(store.pending().exists(), published);
            assert_eq!(dir.join("previous").exists(), published);
            assert!(!store.record().exists());
        }
    }

    #[test]
    fn recovery_recognizes_a_completed_rollback_but_not_an_unrelated_replacement() {
        for existed in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let store = store(home.path());
            let dest = home.path().join(PROGRAM);
            let dir = home.path().join(".leaf-swap-rollback");
            let backup = dir.join("previous");
            let next = dir.join(PROGRAM);
            let mut state = State::default();
            state.change_profile("standard").unwrap();
            store.save(&state).unwrap();
            state.change_profile("reader").unwrap();
            fs::create_dir(&dir).unwrap();
            if existed {
                fs::write(&dest, b"old").unwrap();
                fs::copy(&dest, &backup).unwrap();
            }
            fs::write(&next, b"new").unwrap();
            store.prepare_swap(&mut state, &next, &dest).unwrap();
            fs::rename(&next, &dest).unwrap();
            fs::create_dir(store.refresh_marker()).unwrap();
            fs::rename(&dest, home.path().join("unverified")).unwrap();
            fs::write(&dest, b"old").unwrap();
            assert!(store.lock_with(|_| panic!("unknown host")).is_err());
            assert!(store.pending().is_file());
            if existed {
                assert_eq!(fs::read(&backup).unwrap(), b"old");
                fs::rename(&backup, &dest).unwrap();
            } else {
                fs::remove_file(&dest).unwrap();
            }
            drop(store.lock_with(|_| panic!("rolled back")).unwrap());
            assert_eq!(store.load().unwrap().profile(), "standard");
            assert_eq!(dest.exists(), existed);
            assert!(!store.pending().exists());
            assert!(!store.refresh_marker().exists());
            assert!(!dir.exists());
        }
    }

    #[test]
    fn an_unverified_or_uncommitted_host_keeps_its_backup_and_pending_record() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let dir = home.path().join(".leaf-swap-test");
        let next = dir.join(PROGRAM);
        let dest = home.path().join(PROGRAM);
        let backup = dir.join("previous");
        fs::create_dir(&dir).unwrap();
        fs::write(&backup, b"saved").unwrap();
        fs::write(&next, b"valid").unwrap();
        let mut state = State::default();
        state.change_profile("reader").unwrap();
        store.prepare_swap(&mut state, &next, &dest).unwrap();
        fs::rename(&next, &dest).unwrap();
        fs::write(&dest, b"wrong").unwrap();
        assert!(store.lock_with(|_| panic!("not published")).is_err());
        assert_eq!(fs::read(&backup).unwrap(), b"saved");
        assert!(store.pending().is_file());
        fs::write(&dest, b"valid").unwrap();
        fs::create_dir(store.record()).unwrap();
        assert!(store.lock_with(|_| panic!("not committed")).is_err());
        assert_eq!(fs::read(&backup).unwrap(), b"saved");
        assert!(store.pending().is_file());
        fs::remove_dir(store.record()).unwrap();
        store.resume_install().unwrap();
        assert_eq!(store.load().unwrap().profile(), "reader");
        assert!(!dir.exists());
    }

    #[test]
    fn recovery_never_cleans_a_replacement_directory_or_follows_a_redirect() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let dir = home.path().join(".leaf-swap-test");
        let next = dir.join(PROGRAM);
        let dest = home.path().join(PROGRAM);
        fs::create_dir(&dir).unwrap();
        fs::write(&next, b"host").unwrap();
        let mut state = State::default();
        store.prepare_swap(&mut state, &next, &dest).unwrap();
        fs::rename(&next, &dest).unwrap();
        fs::rename(&dir, home.path().join("original")).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("previous"), b"not a backup").unwrap();
        store.resume_install().unwrap();
        assert_eq!(fs::read(dir.join("previous")).unwrap(), b"not a backup");
        assert!(!Swap::valid_name(".leaf-swap-test/../../elsewhere"));
    }

    #[test]
    fn an_interrupted_install_selects_the_record_for_the_host_that_was_published() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let dest = home.path().join(PROGRAM);
        let staged = home.path().join("staged");
        fs::write(&dest, b"old host").unwrap();
        fs::write(&staged, b"new host").unwrap();
        let mut state = State::default();
        state.change_profile("custom").unwrap();
        store.save(&state).unwrap();
        state.change_profile("reader").unwrap();
        let reader = store.install_native("reader", b"new reader").unwrap();
        state
            .releases
            .entry(RELEASE_KEY.into())
            .or_default()
            .insert("reader".into(), reader);
        store.prepare_swap(&mut state, &staged, &dest).unwrap();
        assert_eq!(store.load().unwrap().profile(), "custom");
        assert!(!store.pending().exists());
        store.prepare_swap(&mut state, &staged, &dest).unwrap();
        fs::rename(&staged, &dest).unwrap();
        let restarted = Store {
            root: store.root.clone(),
            catalog_key: None,
        };
        restarted.resume_install().unwrap();
        assert!(!store.pending().exists());
        let active = restarted.load().unwrap();
        assert_eq!(active.profile(), "reader");
        restarted
            .verified_native("reader", active.native("reader").unwrap())
            .unwrap();
        assert!(active.check_host("board").is_ok());
        restarted.edit(|s| s.toggle("reader", false)).unwrap();
        assert!(store.load().unwrap().disabled.contains("reader"));
    }

    #[test]
    fn a_replaced_host_cannot_install_a_provider_for_its_old_release() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let dest = home.path().join(PROGRAM);
        fs::write(&dest, b"replacement").unwrap();
        let mut state = State::default();
        state.change_profile("reader").unwrap();
        store.prepare_swap(&mut state, &dest, &dest).unwrap();
        state.host.as_mut().unwrap().release = format!("9.9.9/{TARGET}");
        store
            .prepare_record(&state)
            .unwrap()
            .persist(store.pending())
            .unwrap();
        let error = store
            .edit(|s| {
                s.check_host("board")?;
                s.added.insert("board".into());
                Ok(())
            })
            .unwrap_err();
        assert!(error.contains("leaf extension install board"));
        assert!(!store.load().unwrap().added.contains("board"));
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_symlink_preserves_its_target_and_restores_the_link_on_failure() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let staged = home.path().join("staged");
        let dest = home.path().join(PROGRAM);
        let target = home.path().join("standalone");
        fs::write(&staged, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        std::os::unix::fs::symlink("standalone", &dest).unwrap();
        let mut state = State::default();
        state.change_profile("reader").unwrap();
        fs::create_dir_all(store.record()).unwrap();
        assert!(store.replace_host(&mut state, &staged, &dest).is_err());
        assert_eq!(fs::read_link(&dest).unwrap(), Path::new("standalone"));
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert!(!store.pending().exists());
        fs::remove_dir(store.record()).unwrap();
        store.replace_host(&mut state, &staged, &dest).unwrap();
        assert!(!dest.is_symlink());
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert_eq!(fs::read(target).unwrap(), b"old");
    }

    #[test]
    fn a_failed_host_or_record_replacement_preserves_the_old_installation() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let staged = home.path().join("staged");
        let dest = home.path().join(PROGRAM);
        fs::write(&staged, b"new").unwrap();
        let mut state = State::default();
        state.change_profile("standard").unwrap();
        store.save(&state).unwrap();
        state.change_profile("reader").unwrap();
        fs::create_dir(&dest).unwrap();
        assert!(store.replace_host(&mut state, &staged, &dest).is_err());
        assert_eq!(store.load().unwrap().profile(), "standard");
        fs::remove_dir(&dest).unwrap();
        fs::write(&dest, b"old").unwrap();
        fs::remove_file(store.record()).unwrap();
        fs::create_dir(store.record()).unwrap();
        assert!(store.replace_host(&mut state, &staged, &dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        fs::remove_dir(store.record()).unwrap();
        store.replace_host(&mut state, &staged, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert_eq!(store.load().unwrap().profile(), "reader");
    }

    #[test]
    fn cleanup_distinguishes_case_variants_on_the_actual_filesystem() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let mut package = Installed {
            manifest: Manifest::parse(
                "id='watch'\nversion='1.0.0'\napi=1\ndescription='Watch'\nauthor='A'\nexecutable='watch'"
            ).unwrap(),
            sha256: digest(b"watch"),
            source: None,
        };
        store.install(package.clone(), b"watch", None).unwrap();
        let lower = store.path(&package);
        let upper = lower.with_file_name("WATCH");
        let aliases = upper.exists();
        package.manifest.executable = "WATCH".into();
        for version in ["2.0.0", "3.0.0"] {
            package.manifest.version = version.into();
            store.install(package.clone(), b"watch", None).unwrap();
        }
        assert_eq!(lower.exists(), aliases);
        assert_eq!(store.verified(&package).unwrap(), upper);
        let state = store.load().unwrap();
        store.verified(&state.previous["watch"]).unwrap();
        assert!(state.retired.is_empty());
    }

    #[test]
    fn cleanup_retries_only_obsolete_programs_after_an_install_or_removal_commits() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let install = |n: u8| {
            let package = Installed {
                manifest: Manifest::parse(&format!(
                    "id='watch'\nversion='{n}.0.0'\napi=1\ndescription='Watch'\nauthor='A'\nexecutable='watch'"
                )).unwrap(),
                sha256: digest(&[n]),
                source: None,
            };
            store.install(package.clone(), &[n], None).unwrap();
            package
        };
        let block = |path: &Path| {
            fs::remove_file(path).unwrap();
            fs::create_dir(path).unwrap();
        };
        let one = install(1);
        let old = store.path(&one);
        let other = old.with_file_name("not-managed");
        fs::write(&other, b"untouched").unwrap();
        let two = install(2);
        block(&old);
        let three = install(3);
        let state = store.load().unwrap();
        assert_eq!(state.packages["watch"], three);
        assert_eq!(state.previous["watch"], two);
        assert_eq!(state.retired.len(), 1);
        assert!(store.cleanup().is_err());
        fs::remove_dir(&old).unwrap();
        fs::write(&old, [1]).unwrap();
        assert!(store.up_to_date(&three, &three).unwrap());
        assert!(!old.exists());
        assert!(store.load().unwrap().retired.is_empty());
        store.verified(&two).unwrap();
        let current = store.verified(&three).unwrap();
        block(&current);
        store.remove("watch").unwrap();
        assert!(!store.load().unwrap().packages.contains_key("watch"));
        assert!(!store.path(&two).exists());
        assert_eq!(store.load().unwrap().retired.len(), 1);
        fs::remove_dir(&current).unwrap();
        install(3);
        store.cleanup().unwrap();
        store.verified(&three).unwrap();
        assert!(store.load().unwrap().retired.is_empty());
        assert_eq!(fs::read(other).unwrap(), b"untouched");
    }

    #[test]
    fn native_cleanup_retains_failed_deletions_and_skips_reselected_providers() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let old = store.install_native("reader", b"old").unwrap();
        let path = store.native_path("reader", &old.sha256);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        store
            .edit(|s| {
                s.retired
                    .insert(Retired::native(RELEASE_KEY, "reader", &old));
                Ok(())
            })
            .unwrap();
        assert!(store.cleanup().is_err());
        assert_eq!(store.load().unwrap().retired.len(), 1);
        fs::remove_dir(path).unwrap();
        store
            .edit(|s| {
                s.releases
                    .entry(RELEASE_KEY.into())
                    .or_default()
                    .insert("reader".into(), store.install_native("reader", b"old")?);
                Ok(())
            })
            .unwrap();
        store.cleanup().unwrap();
        store.verified_native("reader", &old).unwrap();
        assert!(store.load().unwrap().retired.is_empty());
    }

    #[test]
    fn an_upgrade_stages_only_the_requested_providers_and_keeps_the_old_host_working() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let bundle = home.path().join("package");
        fs::create_dir(&bundle).unwrap();
        let reader = bundle.join(format!("reader{}", std::env::consts::EXE_SUFFIX));
        fs::write(reader, b"new reader").unwrap();
        let old_key = format!("0.0.1/{TARGET}");
        let old = Native {
            sha256: digest(b"old board"),
            stamp: None,
        };
        store
            .edit(|s| {
                s.change_profile("reader")?;
                s.disabled.insert("reader".into());
                s.added.extend(["board".into(), "git".into()]);
                s.removed.insert("git".into());
                s.releases.insert(
                    old_key.clone(),
                    BTreeMap::from([("board".into(), old.clone())]),
                );
                Ok(())
            })
            .unwrap();
        let before = fs::read(store.record()).unwrap();
        let fail = store.provision_from(
            &bundle,
            "reader",
            true,
            |id| {
                assert_eq!(id, "board");
                Err("interrupted".into())
            },
            |s| store.save(s),
        );
        assert_eq!(fail.unwrap_err(), "interrupted");
        assert_eq!(fs::read(store.record()).unwrap(), before);
        assert!(!store.native_folder("reader").exists());
        store
            .provision_from(
                &bundle,
                "reader",
                true,
                |id| {
                    assert_eq!(id, "board");
                    Ok(b"new board".to_vec())
                },
                |s| store.save(s),
            )
            .unwrap();
        let state = store.load().unwrap();
        assert_eq!(state.releases[&old_key]["board"].sha256, old.sha256);
        assert_eq!(state.native("board").unwrap().sha256, digest(b"new board"));
        assert_eq!(
            state.native("reader").unwrap().sha256,
            digest(b"new reader")
        );
        assert!(state.native("git").is_none());
        assert!(state.disabled.contains("reader"));
        assert!(state.removed.contains("git"));
        store
            .provision_from(
                &bundle,
                "reader",
                true,
                |_| panic!("the added provider is already installed"),
                |s| store.save(s),
            )
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn metadata_changes_force_native_verification_even_when_length_and_mtime_match() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let native = store.install_native("board", b"original").unwrap();
        let path = store.verified_native("board", &native).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.verified_native("board", &native).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        store.verified_native("board", &native).unwrap();
        let changed = path.with_file_name("other");
        fs::write(&changed, b"replaced").unwrap();
        fs::set_permissions(&changed, fs::Permissions::from_mode(0o700)).unwrap();
        File::open(&changed)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        fs::rename(changed, &path).unwrap();
        assert!(store.verified_native("board", &native).is_err());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/bin/sh", &path).unwrap();
        assert!(store.verified_native("board", &native).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_cannot_redirect_installation_or_cleanup_to_another_folder() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let outside = home.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&store.root).unwrap();
        symlink(&outside, store.root.join("builtin")).unwrap();
        assert!(store.install_native("board", b"hello").is_err());
        assert!(
            store
                .remove_native(&store.native_folder("board"), &digest(b"hello"))
                .is_err()
        );
        assert_eq!(outside.read_dir().unwrap().count(), 0);
        let file = outside.join("personal.txt");
        fs::write(&file, "not leaf's").unwrap();
        symlink(&file, store.root.join("lock")).unwrap();
        assert!(store.lock().is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "not leaf's");
    }

    fn local_package(id: &str, version: &str, data: &[u8]) -> Installed {
        Installed {
            manifest: Manifest::parse(&format!(
                "id='{id}'\nversion='{version}'\napi=1\nauthor='Sam'\ndescription='Time'\nexecutable='show'"
            ))
            .unwrap(),
            sha256: digest(data),
            source: None,
        }
    }

    /// Installs an unrelated `clock`, plus two versions of `id` as an older
    /// leaf that didn't reserve that name would have.
    fn with_later_reserved(home: &Path, id: &str) -> Store {
        let store = store(home);
        for (name, version) in [
            ("clock", "1.0.0"),
            ("tea-time", "1.0.0"),
            ("tea-time", "1.1.0"),
        ] {
            let data = version.as_bytes();
            store
                .install(local_package(name, version, data), data, None)
                .unwrap();
        }
        let record = fs::read_to_string(store.record()).unwrap();
        fs::write(store.record(), record.replace("tea-time", id)).unwrap();
        let community = store.root.join("community");
        fs::rename(community.join("tea-time"), community.join(id)).unwrap();
        store
    }

    #[test]
    fn a_name_reserved_after_installation_leaves_other_extensions_working() {
        for id in ["board", "whiteboard", "open"] {
            let home = tempfile::tempdir().unwrap();
            let store = with_later_reserved(home.path(), id);
            let state = store.load().unwrap_or_else(|why| panic!("{id}: {why}"));
            store.verified(&state.packages["clock"]).unwrap();
            state.packages["clock"].allowed(None).unwrap();
            store.edit(|state| state.toggle("clock", false)).unwrap();
            assert!(store.load().unwrap().packages.contains_key(id));
        }
    }

    #[test]
    fn an_extension_whose_name_was_reserved_later_is_blocked_and_names_the_fix() {
        for id in ["board", "whiteboard", "open"] {
            let home = tempfile::tempdir().unwrap();
            let store = with_later_reserved(home.path(), id);
            let state = store.load().unwrap();
            for why in [
                state.packages[id].allowed(None).unwrap_err(),
                store.rollback(id).unwrap_err(),
            ] {
                assert!(
                    why.contains(&format!("leaf extension remove {id}")),
                    "{why}"
                );
            }
            assert_eq!(store.load().unwrap().packages[id].manifest.version, "1.1.0");
        }
    }

    #[test]
    fn a_reserved_name_is_reported_even_if_the_cached_catalog_is_damaged() {
        let home = tempfile::tempdir().unwrap();
        let mut store = store(home.path());
        store.catalog_key = Some("A".repeat(43) + "=");
        let catalog = store.root.join(format!("index-{}.json", digest(&[0; 32])));
        fs::create_dir_all(&store.root).unwrap();
        fs::write(catalog, "damaged").unwrap();
        let mut package = local_package("board", "1.0.0", b"old");
        package.source = Some("https://example.org/board".into());
        let why = store.check_allowed(&package).unwrap_err();
        assert!(why.contains("leaf extension remove board"), "{why}");
        package.manifest.id = "clock".into();
        let why = store.check_allowed(&package).unwrap_err();
        assert!(why.contains("--repair"), "{why}");
    }

    #[test]
    fn an_extension_whose_name_was_reserved_later_can_be_removed() {
        for id in ["board", "whiteboard", "open"] {
            let home = tempfile::tempdir().unwrap();
            let store = with_later_reserved(home.path(), id);
            store
                .edit(|state| {
                    state.disabled.insert(id.into());
                    Ok(())
                })
                .unwrap();
            store.remove(id).unwrap_or_else(|why| panic!("{id}: {why}"));
            let state = store.load().unwrap();
            assert!(!state.packages.contains_key(id) && !state.previous.contains_key(id));
            assert!(!state.removed.contains(id));
            // A built-in feature shares the flag, so it stays as the person set it.
            assert_eq!(state.disabled.contains(id), id == "board", "{id}");
            assert!(state.packages.contains_key("clock"));
            assert!(!store.root.join("community").join(id).exists());
        }
    }

    #[test]
    fn a_reserved_name_cannot_be_newly_installed() {
        for id in ["board", "whiteboard", "open"] {
            let home = tempfile::tempdir().unwrap();
            let store = store(home.path());
            let why = store
                .install(local_package(id, "1.0.0", b"new"), b"new", None)
                .unwrap_err();
            assert!(why.contains("reserved by Leaf"), "{why}");
            assert!(store.load().unwrap().packages.is_empty());
        }
    }
}
