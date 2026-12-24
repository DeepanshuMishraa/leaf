//! Signed community listings. Only an explicit catalog request contacts the network.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(unix, test))]
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::extmanifest::Manifest;
use crate::{builtin, extstore, upgrade::Version};

pub const TARGET: &str = leaf_assets::TARGET;
pub const MAX_PROGRAM: u64 = 64 * 1024 * 1024;
const MAX_INDEX: u64 = 4 * 1024 * 1024;
const INDEX: &str =
    "https://raw.githubusercontent.com/DeepanshuMishraa/leaf/extension-catalog/index.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    payload: String,
    signature: String,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    schema: u32,
    revision: u64,
    published: u64,
    pub extensions: Vec<Listing>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    pub manifest: Manifest,
    pub source: String,
    pub support: String,
    pub license: String,
    pub artifacts: BTreeMap<String, Artifact>,
    pub withdrawn: Vec<String>,
    pub deprecated: bool,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

pub fn digest(data: &[u8]) -> String {
    crate::upgrade::hex(&Sha256::digest(data))
}

pub fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn https(address: &str) -> bool {
    !address.contains(char::is_control)
        && url::Url::parse(address).is_ok_and(|u| {
            u.scheme() == "https"
                && u.domain().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.fragment().is_none()
                && u.query().is_none()
        })
}

pub fn fetch(address: &str, limit: u64) -> Result<Vec<u8>, String> {
    if !https(address) {
        return Err("extension downloads need an HTTPS address without credentials.".into());
    }
    let mut result = Vec::new();
    let timeout = if limit <= MAX_INDEX { 12 } else { 180 };
    ureq::get(address)
        .config()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(timeout)))
        .build()
        .header("User-Agent", concat!("leaf/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| format!("couldn't download the extension file ({e})."))?
        .into_body()
        .into_with_config()
        .limit(limit + 1)
        .reader()
        .read_to_end(&mut result)
        .map_err(|e| format!("couldn't read the extension file ({e})."))?;
    if result.len() as u64 > limit {
        return Err("the extension file is larger than its published size.".into());
    }
    Ok(result)
}

impl Listing {
    fn follows(&self, old: &Self) -> bool {
        if self.source != old.source
            || self.manifest.author != old.manifest.author
            || !old.withdrawn.iter().all(|v| self.withdrawn.contains(v))
        {
            return false;
        }
        if self.manifest.version != old.manifest.version {
            return Version::parse(&self.manifest.version) > Version::parse(&old.manifest.version);
        }
        self.manifest == old.manifest
            && self.license == old.license
            && self.artifacts.len() == old.artifacts.len()
            && self.artifacts.iter().all(|(target, a)| {
                old.artifacts
                    .get(target)
                    .is_some_and(|b| a.bytes == b.bytes && a.sha256 == b.sha256)
            })
    }

    fn validate(&self) -> Result<(), String> {
        let manifest = &self.manifest;
        manifest.check()?;
        if !https(&self.source)
            || !https(&self.support)
            || self.license.is_empty()
            || self.license.contains(char::is_control)
            || self.artifacts.is_empty()
            || self.artifacts.iter().any(|(target, a)| {
                !matches!(
                    target.as_str(),
                    "x86_64-unknown-linux-gnu"
                        | "aarch64-unknown-linux-gnu"
                        | "x86_64-apple-darwin"
                        | "aarch64-apple-darwin"
                        | "x86_64-pc-windows-msvc"
                ) || !https(&a.url)
                    || !valid_digest(&a.sha256)
                    || !(1..=MAX_PROGRAM).contains(&a.bytes)
            })
            || self
                .withdrawn
                .iter()
                .any(|v| Version::parse(v).is_none_or(|n| n.to_string() != *v))
        {
            return Err(format!("invalid listing for `{}`.", manifest.id));
        }
        Ok(())
    }

    pub fn artifact(&self) -> Result<&Artifact, String> {
        let id = &self.manifest.id;
        builtin::check_name(id)?;
        if self.withdrawn.contains(&self.manifest.version) {
            return Err(format!(
                "the publisher withdrew {id} {}. Run `leaf extension info {id}`.",
                self.manifest.version
            ));
        }
        self.artifacts.get(TARGET).ok_or_else(|| {
            format!("{id} has no release for {TARGET}. Run `leaf extension info {id}`.")
        })
    }
}

impl Catalog {
    fn signed_payload(bytes: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
        let invalid = || "the extension catalog signature is missing or invalid.".to_string();
        let signed: Signed = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let payload = STANDARD.decode(signed.payload).map_err(|_| invalid())?;
        let signature = STANDARD.decode(signed.signature).map_err(|_| invalid())?;
        UnparsedPublicKey::new(&ED25519, key)
            .verify(&payload, &signature)
            .map_err(|_| invalid())?;
        Ok(payload)
    }

    fn verify(bytes: &[u8], key: &[u8]) -> Result<Self, String> {
        Self::parse(&Self::signed_payload(bytes, key)?)
    }

    fn parse(payload: &[u8]) -> Result<Self, String> {
        let index: Self = serde_json::from_slice(payload)
            .map_err(|_| "the signed extension catalog is malformed.")?;
        if index.schema != 1
            || index.revision == 0
            || index.published == 0
            || index.published > now() + 300
        {
            return Err("unrecognized catalog version or timestamp. Check the clock and run `leaf extension list` again.".into());
        }
        let mut ids = BTreeSet::new();
        for item in &index.extensions {
            item.validate()?;
            if !ids.insert(&item.manifest.id) {
                return Err(format!("the catalog lists `{}` twice.", item.manifest.id));
            }
        }
        Ok(index)
    }

    pub fn find(&self, id: &str) -> Option<&Listing> {
        self.extensions.iter().find(|e| e.manifest.id == id)
    }

    pub fn fetch(store: &extstore::Store, repair: bool) -> Result<Self, String> {
        let key = trust(store)?;
        let bytes = fetch(INDEX, MAX_INDEX)?;
        let index = Self::save(store, &bytes, &key, repair)?;
        crate::plugin::notify_extensions_changed();
        Ok(index)
    }

    fn save(
        store: &extstore::Store,
        bytes: &[u8],
        key: &[u8],
        repair: bool,
    ) -> Result<Self, String> {
        let new = Self::verify(bytes, key)?;
        let _lock = store.lock()?;
        if let Some(last) = Self::load(store, key, repair)? {
            if last == new {
                return Ok(last);
            }
            new.check_update(&last)?;
        }
        extstore::write(&cache_path(store, key), bytes)?;
        Ok(new)
    }

    fn check_update(&self, last: &Self) -> Result<(), String> {
        if self.revision <= last.revision || self.published < last.published {
            return Err("refusing an older extension catalog. The local copy is unchanged.".into());
        }
        for old in &last.extensions {
            let id = &old.manifest.id;
            if !self.find(id).is_some_and(|new| new.follows(old)) {
                return Err(format!(
                    "the listing for {id} lost its publisher, release or withdrawals. The local copy is unchanged."
                ));
            }
        }
        Ok(())
    }

    pub fn cached(store: &extstore::Store) -> Result<Option<Self>, String> {
        let Ok(key) = trust(store) else {
            return Ok(None);
        };
        Self::load(store, &key, false)
    }

    fn load(store: &extstore::Store, key: &[u8], repair: bool) -> Result<Option<Self>, String> {
        let path = cache_path(store, key);
        let info = match path.symlink_metadata() {
            Ok(info) if info.is_file() => info,
            Ok(_) => return Err(format!("{} isn't a regular catalog file.", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("couldn't inspect {} ({e}).", path.display())),
        };
        let payload = if (1..=MAX_INDEX).contains(&info.len()) {
            Self::signed_payload(&extstore::read(&path, MAX_INDEX)?, key)
        } else {
            Err("the cached catalog has an invalid size.".into())
        };
        match payload {
            Ok(bytes) => Self::parse(&bytes).map(Some),
            Err(_) if repair => Ok(None),
            Err(why) => Err(format!(
                "{why} Run `leaf extension list --repair` to replace the damaged cache with a verified download."
            )),
        }
    }

    pub fn cached_age(&self) -> String {
        let days = now().saturating_sub(self.published) / 86400;
        format!(
            "catalog revision {}, published {days} day(s) ago",
            self.revision
        )
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn cache_path(store: &extstore::Store, key: &[u8]) -> PathBuf {
    store.root.join(format!("index-{}.json", digest(key)))
}

fn trust(store: &extstore::Store) -> Result<Vec<u8>, String> {
    let key = store.catalog_key.as_deref().filter(|s| !s.is_empty())
        .ok_or("this build has no catalog verification key. Use `leaf extension install ./folder` for local extensions.")?;
    STANDARD
        .decode(key)
        .ok()
        .filter(|k| k.len() == 32)
        .ok_or_else(|| "invalid catalog verification key in this build.".into())
}

pub fn read_local(folder: &Path) -> Result<(Manifest, Vec<u8>), String> {
    let data = extstore::read(&folder.join("extension.toml"), 64 * 1024)?;
    let manifest =
        Manifest::parse(std::str::from_utf8(&data).map_err(|_| "extension.toml must be UTF-8.")?)?;
    builtin::check_name(&manifest.id)?;
    let path = folder.join(&manifest.executable);
    let bytes = extstore::read(&path, MAX_PROGRAM)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(&path)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o111
            == 0
        {
            return Err(format!(
                "{} isn't executable. Make it executable before installing.",
                path.display()
            ));
        }
    }
    Ok((manifest, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;

    #[test]
    fn repair_requires_a_verified_download_and_never_discards_signed_history() {
        let home = tempfile::tempdir().unwrap();
        let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(secret.as_ref()).unwrap();
        let public = key.public_key().as_ref();
        let store = extstore::Store {
            root: home.path().into(),
            catalog_key: Some(STANDARD.encode(public)),
        };
        let path = cache_path(&store, public);
        let sign = |revision: u64, published: u64| {
            let payload = serde_json::to_vec(&json!({
                "schema": 1, "revision": revision, "published": published, "extensions": []
            }))
            .unwrap();
            serde_json::to_vec(&json!({
                "payload": STANDARD.encode(&payload),
                "signature": STANDARD.encode(key.sign(&payload).as_ref()),
            }))
            .unwrap()
        };
        let valid = sign(4, 10);
        for broken in [b"".as_slice(), b"not signed"] {
            fs::write(&path, broken).unwrap();
            assert!(
                Catalog::save(&store, &valid, public, false)
                    .unwrap_err()
                    .contains("list --repair")
            );
            assert!(Catalog::save(&store, b"unsigned", public, true).is_err());
            assert_eq!(fs::read(&path).unwrap(), broken);
            Catalog::save(&store, &valid, public, true).unwrap();
            assert_eq!(Catalog::cached(&store).unwrap().unwrap().revision, 4);
        }
        for older in [sign(3, 11), sign(5, 9)] {
            assert!(Catalog::save(&store, &older, public, true).is_err());
            assert_eq!(fs::read(&path).unwrap(), valid);
        }
        let future = sign(5, now() + 3600);
        fs::write(&path, &future).unwrap();
        assert!(Catalog::save(&store, &valid, public, true).is_err());
        assert_eq!(fs::read(&path).unwrap(), future);
    }

    #[test]
    fn the_last_signed_index_and_installed_release_survive_failed_updates() {
        let home = tempfile::tempdir().unwrap();
        let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(secret.as_ref()).unwrap();
        let public = key.public_key().as_ref();
        let store = extstore::Store {
            root: home.path().join("extensions"),
            catalog_key: Some(STANDARD.encode(public)),
        };
        let publish = |rev, version: &str, data: &[u8], withdrawn: &[&str], target: &str| {
            let payload = serde_json::to_vec(&json!({
                "schema":1, "revision":rev, "published":1, "extensions":[{
                    "manifest":{"id":"watch","version":version,"api":1,"author":"Author",
                        "description":"A watch","executable":"watch"},
                    "license":"MIT","source":"https://example.org/watch","support":"https://example.org/help",
                    "deprecated":false,"withdrawn":withdrawn,"artifacts":{(target):{
                        "url":format!("https://example.org/{rev}/watch"),
                        "bytes":data.len(),"sha256":digest(data)
                    }}
                }]
            })).unwrap();
            let signed = serde_json::to_vec(&json!({
                "payload":STANDARD.encode(&payload),
                "signature":STANDARD.encode(key.sign(&payload).as_ref())
            }))
            .unwrap();
            Catalog::save(&store, &signed, public, false)
        };
        let installed = |index: &Catalog| {
            let listing = index.find("watch").unwrap();
            extstore::Installed {
                manifest: listing.manifest.clone(),
                source: Some(listing.source.clone()),
                sha256: listing.artifact().unwrap().sha256.clone(),
            }
        };
        assert!(Catalog::cached(&store).unwrap().is_none());
        let index = publish(1, "1.0.0", b"one", &[], TARGET).unwrap();
        let one = installed(&index);
        store.install(one.clone(), b"one", None).unwrap();
        assert!(one.allowed(None).is_err());
        assert!(Catalog::save(&store, b"unsigned", public, false).is_err());
        assert!(publish(2, "1.0.0", b"replaced", &[], TARGET).is_err());
        assert_eq!(Catalog::cached(&store).unwrap().unwrap(), index);
        let mut changed = one.clone();
        changed.sha256 = digest(b"bad");
        assert!(store.install(changed, b"bad", None).is_err());
        publish(2, "1.0.0", b"one", &[], TARGET).unwrap();
        let new = publish(3, "1.1.0", b"two", &[], TARGET).unwrap();
        let two = installed(&new);
        assert!(two.allowed(Some(&index)).is_err());
        assert!(store.install(two.clone(), b"tw", Some(&one)).is_err());
        assert!(store.install(two.clone(), b"bad", Some(&one)).is_err());
        assert_eq!(store.load().unwrap().packages["watch"].sha256, one.sha256);
        store.verified(&one).unwrap();
        store.install(two.clone(), b"two", Some(&one)).unwrap();
        assert!(store.up_to_date(&two, &two).unwrap());
        store.rollback("watch").unwrap();
        assert_eq!(store.load().unwrap().packages["watch"].sha256, one.sha256);
        assert!(store.up_to_date(&two, &two).is_err());
        assert!(store.install(two.clone(), b"two", Some(&two)).is_err());
        assert!(!store.up_to_date(&one, &two).unwrap());
        store.rollback("watch").unwrap();
        let blocked = publish(4, "1.1.0", b"two", &["1.0.0"], TARGET).unwrap();
        assert!(one.allowed(Some(&blocked)).is_err());
        assert!(store.rollback("watch").is_err());
        assert!(publish(3, "1.1.0", b"two", &[], TARGET).is_err());
        assert_eq!(store.load().unwrap().packages["watch"].sha256, two.sha256);
        assert_eq!(Catalog::cached(&store).unwrap().unwrap(), blocked);
        let other = if TARGET.ends_with("darwin") {
            "x86_64-unknown-linux-gnu"
        } else {
            "aarch64-apple-darwin"
        };
        let unsupported = publish(5, "1.2.0", b"three", &["1.0.0"], other).unwrap();
        assert!(unsupported.find("watch").unwrap().artifact().is_err());
        two.allowed(Some(&unsupported)).unwrap();
        store.remove("watch").unwrap();
        assert!(
            store
                .up_to_date(&two, &two)
                .unwrap_err()
                .contains("isn't installed")
        );
        assert!(
            store
                .install(two.clone(), b"two", Some(&two))
                .unwrap_err()
                .contains("isn't installed")
        );
        assert!(!store.load().unwrap().packages.contains_key("watch"));
        store.install(two, b"two", None).unwrap();
    }

    #[test]
    fn only_the_signed_bytes_can_set_a_release_or_withdraw_it() {
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let public = key.public_key().as_ref();
        let mut list = json!({"schema":1,"published":1,"revision":4,"extensions":[{
            "manifest":{"id":"clock","version":"1.0.0","author":"Maker","description":"Clock","api":1,"executable":"clock"},
            "license":"MIT","source":"https://example.org/clock","support":"https://example.org/issues",
            "deprecated":false,"withdrawn":["1.0.0"],"artifacts":{(TARGET):{"url":"https://example.org/v1/clock","bytes":2,"sha256":digest(b"ok")}}
        }]});
        let sign = |v: &serde_json::Value| {
            let payload = serde_json::to_vec(v).unwrap();
            json!({"payload":STANDARD.encode(&payload),"signature": STANDARD.encode(key.sign(&payload).as_ref())})
        };
        let decode =
            |v: &serde_json::Value| Catalog::verify(&serde_json::to_vec(v).unwrap(), public);
        let mut envelope = sign(&list);
        let old = decode(&envelope).unwrap();
        assert!(old.find("clock").unwrap().artifact().is_err());
        let home = tempfile::tempdir().unwrap();
        let store = extstore::Store {
            root: home.path().into(),
            catalog_key: Some(STANDARD.encode(public)),
        };
        Catalog::save(
            &store,
            &serde_json::to_vec(&envelope).unwrap(),
            public,
            false,
        )
        .unwrap();
        list["revision"] = json!(5);
        list["extensions"][0]["withdrawn"] = json!([]);
        envelope["payload"] = sign(&list)["payload"].clone();
        assert!(decode(&envelope).is_err());
        let unblocked = decode(&sign(&list)).unwrap();
        assert!(unblocked.check_update(&old).is_err());
        assert!(
            Catalog::save(
                &store,
                &serde_json::to_vec(&sign(&list)).unwrap(),
                public,
                true
            )
            .is_err()
        );
        assert_eq!(Catalog::cached(&store).unwrap().unwrap(), old);
        list["revision"] = json!(3);
        assert!(
            decode(&sign(&list))
                .unwrap()
                .check_update(&unblocked)
                .is_err()
        );
        list["extensions"][0]["manifest"]["id"] = json!("git");
        let reserved = decode(&sign(&list)).unwrap();
        assert!(reserved.find("git").unwrap().artifact().is_err());
        assert!(decode(&list).is_err());
    }

    #[test]
    fn a_listing_whose_name_was_reserved_later_leaves_the_others_available() {
        let listing = |id: &str| {
            json!({
                "manifest":{"id":id,"version":"1.0.0","author":"Maker","description":"Clock","api":1,"executable":"clock"},
                "license":"MIT","source":"https://example.org/clock","support":"https://example.org/issues",
                "deprecated":false,"withdrawn":[],"artifacts":{(TARGET):{"url":"https://example.org/v1/clock","bytes":2,"sha256":digest(b"ok")}}
            })
        };
        for id in ["board", "whiteboard", "open"] {
            let list = json!({"schema":1,"published":1,"revision":4,"extensions":[listing("clock"), listing(id)]});
            let index = Catalog::parse(&serde_json::to_vec(&list).unwrap())
                .unwrap_or_else(|why| panic!("{id}: {why}"));
            index.find("clock").unwrap().artifact().unwrap();
            let why = index.find(id).unwrap().artifact().unwrap_err();
            assert!(why.contains("reserved by Leaf"), "{why}");
        }
    }
}
