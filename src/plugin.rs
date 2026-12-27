//! Installs leaf as a Rex plugin: a Lua file beside Rex's config, and a marked
//! block in init.lua that loads it. The actions then show up in the command palette.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::spinner;
use crate::upgrade::Version;

const BEGIN: &str = "-- >>> leaf >>>";
const END: &str = "-- <<< leaf <<<";
const SOURCE: &str = include_str!("../lua/leaf/init.lua");
const LUA_HOME: &str = "os.getenv(\"HOME\") .. ";

pub fn install(plugin_only: bool) -> Result<String, String> {
    let config = config_path();
    let plugin_path = config
        .parent()
        .unwrap_or(Path::new("."))
        .join("plugins")
        .join("leaf")
        .join("init.lua");
    if plugin_only {
        write_if_changed(&plugin_path, SOURCE)?;
        return Ok(format!(
            "Updated {} without changing Rex's config. Restart Rex if the palette still shows the old actions.",
            plugin_path.display()
        ));
    }
    let bin =
        std::env::current_exe().map_err(|e| format!("could not find this leaf binary: {e}"))?;
    let bin = mise_binary(&bin, None).unwrap_or(bin);
    let previous = fs::read_to_string(&config).unwrap_or_default();
    let resume = Installed::read(&previous).is_none_or(|installed| installed.resume);
    let next = with_block(&previous, Some(&loader(&plugin_path, &bin, resume)));
    spinner::step("Writing the plugin into Rex's config", |_| {
        write_if_changed(&plugin_path, SOURCE)?;
        write_if_changed(&config, &next)
    })?;
    let checked = spinner::step("Checking Rex's config", |_| {
        rex(&["config", "check", &config.display().to_string()])
    });
    if let Err(error) = checked {
        let _ = fs::write(&config, previous);
        return Err(error);
    }
    let reloaded = spinner::step("Reloading Rex", |_| rex(&["config", "reload"])).is_ok();
    let palette_key = if cfg!(windows) {
        "ctrl+shift+p"
    } else {
        "cmd+shift+p"
    };
    Ok(format!(
        "Leaf is in Rex's command palette{}. Press {palette_key} and type Leaf.\nUse Leaf: Manage Extensions… to see what is installed and Leaf: Run Extension… to choose a community command. In remote sessions both use the host's installation.",
        if reloaded {
            ""
        } else {
            " (rex config reload did not run; reload Rex's config)"
        }
    ))
}

fn mise_release(bin: &Path) -> Option<(&Path, Version)> {
    let dir = bin.parent()?;
    let version = Version::parse(dir.file_name()?.to_str()?)?;
    let tool = dir.parent()?;
    let name = if cfg!(windows) { "leaf.exe" } else { "leaf" };
    (bin.file_name()? == name
        && (tool.parent()?.ends_with("mise/installs") || tool.join(".mise.backend.toml").is_file()))
    .then_some((tool, version))
}

fn mise_binary(this: &Path, installed: Option<&Path>) -> Option<PathBuf> {
    let (tool, current) = mise_release(this)?;
    if let Some(installed) = installed {
        let selection = installed.parent()?;
        let replace = match selection.file_name()?.to_str()? {
            "global" | "latest" => !installed.try_exists().ok()?,
            version => Version::parse(version)? <= current,
        };
        if !replace
            || installed.file_name() != this.file_name()
            || !same_file::is_same_file(tool, selection.parent()?).unwrap_or(false)
        {
            return None;
        }
    }
    if let Ok(running) = fs::canonicalize(this) {
        for link in ["global", "latest"] {
            let candidate = tool.join(link).join(this.file_name()?);
            if fs::canonicalize(&candidate).is_ok_and(|path| path == running) {
                return Some(candidate);
            }
        }
        if let Some(installed) = installed
            && fs::canonicalize(installed).is_ok_and(|path| path == running)
        {
            return Some(installed.to_owned());
        }
    }
    Some(this.to_owned())
}

/// Updates an installed plugin on startup, including when Rex runs `leaf rex state`.
/// Only the binary the plugin names or an upgrade of the same mise tool can
/// refresh it. A development build run by hand leaves the plugin alone.
pub fn refresh() -> Result<bool, String> {
    let config = config_path();
    let Ok(content) = fs::read_to_string(&config) else {
        return Ok(false);
    };
    let Some(installed) = Installed::read(&content) else {
        return Ok(false);
    };
    let this = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("could not find this leaf binary: {e}"))?;
    let bin = if let Some(bin) = mise_binary(&this, Some(&installed.bin)) {
        bin
    } else if fs::canonicalize(&installed.bin).is_ok_and(|path| path == this) {
        installed.bin.clone()
    } else {
        return Ok(false);
    };
    let current = fs::read_to_string(&installed.plugin).ok();
    let version = format!("{PLUGIN}{:016x}", fnv1a(SOURCE));
    if bin == installed.bin && current.as_deref() == Some(SOURCE) && content.contains(&version) {
        return Ok(false);
    }
    let next = with_open(
        &with_block(
            &content,
            Some(&loader(&installed.plugin, &bin, installed.resume)),
        ),
        &installed.open,
    );
    write_if_changed(&installed.plugin, SOURCE)?;
    write_if_changed(&config, &next)?;
    if let Err(error) = rex(&["config", "check", &config.display().to_string()]) {
        let _ = fs::write(&config, &content);
        if let Some(previous) = current {
            let _ = fs::write(&installed.plugin, previous);
        }
        return Err(error);
    }
    // Not waited for: Rex may be loading its config right now, waiting on this leaf.
    if let Ok(bin) = crate::agent::rex_program() {
        let _ = Command::new(bin)
            .args(["config", "reload"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    Ok(true)
}

/// What the managed block in init.lua names: the plugin file, the leaf it
/// runs, and what's open.
#[derive(Debug, PartialEq, Eq)]
struct Installed {
    plugin: PathBuf,
    bin: PathBuf,
    open: String,
    /// False when someone added `resume = false` to the block's `setup` call,
    /// which an update keeps.
    resume: bool,
}

impl Installed {
    fn read(content: &str) -> Option<Self> {
        let start = content.find(BEGIN)?;
        let end = start + content[start..].find(END)?;
        let block = &content[start..end];
        // The path and what follows its closing quote.
        let quoted = |after: &str| -> Option<(PathBuf, &str)> {
            let rest = &block[block.find(after)? + after.len()..];
            let (rest, mut out) = match rest.strip_prefix(LUA_HOME) {
                Some(rest) => (rest, std::env::var("HOME").ok()?),
                None => (rest, String::new()),
            };
            let rest = rest.strip_prefix('"')?;
            let mut chars = rest.char_indices();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => return Some((PathBuf::from(out), &rest[i + 1..])),
                    '\\' => out.push(chars.next()?.1),
                    c => out.push(c),
                }
            }
            None
        };
        let (bin, options) = quoted("bin = { ")?;
        let options = options.lines().next().unwrap_or_default();
        Some(Installed {
            plugin: quoted("dofile(")?.0,
            bin,
            open: block
                .lines()
                .find_map(|line| line.strip_prefix(OPEN))
                .unwrap_or("idle")
                .trim()
                .to_owned(),
            resume: !options.contains("resume = false"),
        })
    }
}

pub fn uninstall() -> Result<String, String> {
    let config = config_path();
    let plugin_path = config
        .parent()
        .unwrap_or(Path::new("."))
        .join("plugins")
        .join("leaf")
        .join("init.lua");
    let previous = fs::read_to_string(&config).unwrap_or_default();
    let next = with_block(&previous, None);
    let changed = next != previous;
    if changed {
        write_if_changed(&config, &next)?;
        if let Err(error) = rex(&["config", "check", &config.display().to_string()]) {
            let _ = fs::write(&config, previous);
            return Err(error);
        }
        let _ = rex(&["config", "reload"]);
    }
    if plugin_path.is_file() {
        fs::remove_file(&plugin_path).map_err(|e| e.to_string())?;
    }
    // Its folder too, unless something else was put there.
    if let Some(folder) = plugin_path.parent() {
        let _ = fs::remove_dir(folder);
    }
    Ok("Removed Leaf from the command palette.".into())
}

/// Rex's init.lua, where `rex config` says it reads it: REX_CONFIG, else
/// `%AppData%\rex` on Windows and `$XDG_CONFIG_HOME/rex` or `~/.config/rex` elsewhere.
fn config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("REX_CONFIG").filter(|path| !path.is_empty()) {
        return PathBuf::from(path);
    }
    #[cfg(windows)]
    if let Some(app_data) = std::env::var_os("APPDATA").filter(|path| !path.is_empty()) {
        return PathBuf::from(app_data).join("rex").join("init.lua");
    }
    if let Some(home) = std::env::var_os("XDG_CONFIG_HOME").filter(|path| !path.is_empty()) {
        return PathBuf::from(home).join("rex").join("init.lua");
    }
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home)
        .join(".config")
        .join("rex")
        .join("init.lua")
}

/// The managed block. It names the plugin's version by a hash of its source:
/// the Rex app fetches its actions again only when init.lua itself changed,
/// so a new plugin with the same loader line would keep the old palette.
fn loader(plugin_path: &Path, bin: &Path, resume: bool) -> String {
    format!(
        "{BEGIN}\n-- Managed by `leaf rex install`; `leaf rex uninstall` removes it.\n{PLUGIN}{:016x}\ndofile({}).setup({{ bin = {{ {} }}{} }})\n{OPEN}idle\n{END}\n",
        fnv1a(SOURCE),
        lua_path(plugin_path),
        lua_path(bin),
        if resume { "" } else { ", resume = false" },
    )
}

/// FNV-1a, 64 bits: stable across builds, unlike std's hasher.
pub(crate) fn fnv1a(text: &str) -> u64 {
    fnv1a_bytes(text.as_bytes())
}

/// FNV-1a over bytes: stable across builds and Rust releases, unlike
/// `DefaultHasher`, so it's safe for values that are saved.
pub(crate) fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    fnv1a_continue(0xcbf2_9ce4_8422_2325, bytes)
}

/// FNV-1a carried on from `hash` over more bytes.
pub(crate) fn fnv1a_continue(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The line in the managed block that names what leaf shows, such as `document diff`.
const OPEN: &str = "-- open: ";
/// The opt-in comment for configs that load Leaf through Amber.
const PALETTE_STATE: &str = "-- leaf palette state: ";
/// The line in the managed block naming the plugin's version.
const PLUGIN: &str = "-- plugin: ";

/// Updates the managed block's open line or the opt-in palette state comment.
pub fn with_open(content: &str, open: &str) -> String {
    palette_update(content, open).unwrap_or_else(|| content.to_owned())
}

fn palette_update(content: &str, open: &str) -> Option<String> {
    let Some(start) = content.find(BEGIN) else {
        return with_palette_state(content, open);
    };
    let end = start + content[start..].find(END)?;
    let block: Vec<&str> = content[start..end]
        .lines()
        .filter(|line| !line.starts_with(OPEN))
        .collect();
    Some(format!(
        "{}{}\n{OPEN}{open}\n{}",
        &content[..start],
        block.join("\n"),
        &content[end..]
    ))
}

fn with_palette_state(content: &str, open: &str) -> Option<String> {
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if let Some(value) = line.strip_prefix(PALETTE_STATE) {
            let start = offset + PALETTE_STATE.len();
            let end = start + value.trim_end_matches(['\r', '\n']).len();
            let mut updated = content.to_owned();
            updated.replace_range(start..end, open);
            return Some(updated);
        }
        offset += line.len();
    }
    None
}

/// Tells Rex's apps what leaf shows, so the palette offers the right actions.
///
/// The Rex app refetches its actions after a config reload only when
/// init.lua changed. Rewriting the state comment and reloading updates the
/// palette without a reload notice.
pub fn note_open(open: &str) -> Result<(), String> {
    note_open_at(&config_path(), open, || rex(&["config", "reload"]))
}

fn note_open_at(
    config: &Path,
    open: &str,
    reload: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    update_palette(config, open, false, reload)
}

pub(crate) fn notify_install(retry: bool) -> Result<(), String> {
    update_palette(&config_path(), &crate::remote::state(), retry, || {
        rex(&["config", "reload"])
    })
}

fn update_palette(
    config: &Path,
    open: &str,
    force_reload: bool,
    reload: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let previous = match fs::read_to_string(config) {
        Ok(content) => content,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("couldn't read {}: {e}", config.display())),
    };
    let Some(next) = palette_update(&previous, open) else {
        return Ok(());
    };
    let changed = next != previous;
    if changed {
        crate::config::atomic_write(config, &next)
            .map_err(|e| format!("couldn't write {}: {e}", config.display()))?;
    }
    // An empty directory records a failed reload without reverting concurrent
    // config edits. Claim it before calling Rex so a later retry survives.
    let pending = config.with_added_extension("leaf-reload");
    let retry = match fs::remove_dir(&pending) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(format!("couldn't clear {}: {e}", pending.display())),
    };
    if !changed && !retry && !force_reload {
        return Ok(());
    }
    if let Err(error) = reload() {
        if let Err(e) = fs::create_dir(&pending)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(format!(
                "{error}. Couldn't save a retry at {}: {e}",
                pending.display()
            ));
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn notify_extensions_changed() {
    if let Err(error) = note_open(&crate::remote::state()) {
        eprintln!(
            "leaf: the extension changes are saved, but Rex's palette didn't update ({error}). Run `rex config reload` or restart Rex."
        );
    }
}

fn lua_path(path: &Path) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    if !cfg!(windows)
        && let Ok(home) = std::env::var("HOME").map(PathBuf::from)
        && home.is_absolute()
        && let Some(relative) = path
            .strip_prefix(&home)
            .ok()
            .or_else(|| path.strip_prefix(home.canonicalize().ok()?).ok())
    {
        return format!("{LUA_HOME}{}", quote(&format!("/{}", relative.display())));
    }
    quote(&path.display().to_string())
}

/// Puts `block` where the managed block was, or at the end. `None` removes it.
pub fn with_block(content: &str, block: Option<&str>) -> String {
    let replacement = block.unwrap_or("");
    if let Some(start) = content.find(BEGIN)
        && let Some(end_at) = content[start..].find(END)
    {
        let end = start + end_at + END.len();
        let mut after = &content[end..];
        if let Some(stripped) = after.strip_prefix('\n') {
            after = stripped;
        }
        return format!("{}{replacement}{after}", &content[..start]);
    }
    if replacement.is_empty() {
        return content.to_owned();
    }
    if content.trim().is_empty() {
        replacement.to_owned()
    } else {
        format!("{}\n\n{replacement}", content.trim_end_matches('\n'))
    }
}

fn write_if_changed(path: &Path, contents: &str) -> Result<(), String> {
    if path.is_file() && fs::read_to_string(path).ok().as_deref() == Some(contents) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    fs::write(path, contents).map_err(|e| format!("could not write {}: {e}", path.display()))
}

fn rex(args: &[&str]) -> Result<(), String> {
    let bin = crate::agent::rex_program()?;
    let output = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("could not run rex: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if text.is_empty() {
        text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    }
    Err(format!("rex {} failed: {text}", args.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_a_newer_release_of_the_same_mise_tool_can_replace_a_pruned_binary() {
        let dir = tempfile::tempdir().unwrap();
        let installs = dir.path().canonicalize().unwrap().join("mise/installs");
        let tool = installs.join("github-deepanshu-mishraa-leaf");
        let old = tool.join("0.9.0/leaf");
        let new = tool.join("0.10.0/leaf");
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::write(&new, "").unwrap();
        assert_eq!(mise_binary(&new, Some(&old)), Some(new.clone()));
        assert_eq!(mise_binary(&old, Some(&new)), None);
        let other = installs.join("other/0.9.0/leaf");
        assert_eq!(mise_binary(&new, Some(&other)), None);
        assert_eq!(mise_binary(&new, Some(Path::new("/bin/leaf"))), None);

        std::os::unix::fs::symlink("0.10.0", tool.join("latest")).unwrap();
        assert_eq!(
            mise_binary(&new, Some(&old)),
            Some(tool.join("latest/leaf"))
        );
        assert_eq!(mise_binary(&old, None), Some(old));
    }

    #[cfg(unix)]
    #[test]
    fn mise_links_and_pruned_releases_work_through_a_symlinked_home() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        symlink(root.join("real"), &home).unwrap();
        let tool = home.join("mise/installs/leaf");
        fs::create_dir_all(root.join("real")).unwrap();
        fs::create_dir_all(tool.join("0.22.2")).unwrap();
        let bin = tool.join("0.22.2/leaf");
        fs::write(&bin, "").unwrap();
        symlink("0.22.2", tool.join("global")).unwrap();
        let link = tool.join("global/leaf");
        assert_eq!(mise_binary(&bin, None), Some(link));
        let old = tool.join("0.22.1/leaf");
        assert_eq!(
            mise_binary(&bin.canonicalize().unwrap(), Some(&old)),
            Some(tool.canonicalize().unwrap().join("global/leaf"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_mise_link_can_be_replaced_but_a_live_selection_is_left_alone() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let installs = dir.path().canonicalize().unwrap().join("mise/installs");
        let tool = installs.join("leaf");
        for version in ["0.22.1", "0.22.2"] {
            fs::create_dir_all(tool.join(version)).unwrap();
            fs::write(tool.join(version).join("leaf"), "").unwrap();
        }
        let bin = tool.join("0.22.2/leaf");
        let global = tool.join("global/leaf");
        let latest = tool.join("latest/leaf");
        symlink("0.22.1", tool.join("global")).unwrap();
        symlink("0.22.2", tool.join("latest")).unwrap();
        assert_eq!(mise_binary(&bin, Some(&global)), None);
        fs::remove_file(tool.join("global")).unwrap();
        assert_eq!(mise_binary(&bin, Some(&global)), Some(latest.clone()));
        fs::remove_dir_all(tool.join("0.22.1")).unwrap();
        symlink("0.22.1", tool.join("global")).unwrap();
        fs::remove_file(tool.join("latest")).unwrap();
        assert_eq!(mise_binary(&bin, Some(&global)), Some(bin.clone()));
        assert_eq!(mise_binary(&bin, Some(&latest)), Some(bin.clone()));
        fs::create_dir(installs.join("other")).unwrap();
        assert_eq!(
            mise_binary(&bin, Some(&installs.join("other/global/leaf"))),
            None
        );
    }

    #[test]
    fn the_open_line_is_rewritten_inside_the_block_only() {
        let block = loader(Path::new("/p/init.lua"), Path::new("/bin/leaf"), true);
        let config = format!("rex.bind(\"cmd+b\", \"x\")\n\n{block}-- after\n");
        assert!(config.contains("-- open: idle\n-- <<< leaf <<<"));
        let open = with_open(&config, "document diff");
        assert!(open.contains("-- open: document diff\n-- <<< leaf <<<"));
        assert!(!open.contains("-- open: idle"));
        assert!(open.starts_with("rex.bind") && open.ends_with("-- after\n"));
        assert_eq!(with_open(&open, "idle"), config);
        assert_eq!(with_open("no block here\n", "diff"), "no block here\n");
    }

    #[test]
    fn the_palette_state_comment_can_opt_in_without_a_managed_block() {
        let config = "local amber = load_amber()\r\n-- leaf palette state: idle\r\namber.setup({})";
        let open = with_open(config, "document classic");
        assert_eq!(
            open,
            "local amber = load_amber()\r\n-- leaf palette state: document classic\r\namber.setup({})"
        );
        assert_eq!(with_open(&open, "document classic"), open);
        assert_eq!(with_open(&open, "idle"), config);
        assert_eq!(
            with_open("-- leaf palette state: idle", "diff"),
            "-- leaf palette state: diff"
        );
    }

    #[test]
    fn similar_text_cannot_opt_in_to_palette_updates() {
        let config = "local example = '-- leaf palette state: idle'\n-- open: idle\n";
        assert_eq!(with_open(config, "document"), config);
    }

    #[test]
    fn the_managed_block_takes_precedence_over_the_palette_state_comment() {
        let comment = "-- leaf palette state: idle\n";
        let block = loader(Path::new("/p/init.lua"), Path::new("/bin/leaf"), true);
        let config = format!("{comment}{block}");
        assert_eq!(
            with_open(&config, "diff"),
            format!("{comment}{}", with_open(&block, "diff"))
        );
    }

    #[test]
    fn missing_or_unmanaged_rex_configs_need_no_reload() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("init.lua");
        note_open_at(&config, "document", || panic!("no config")).unwrap();
        assert!(!config.exists());
        fs::write(&config, "-- no palette\n").unwrap();
        note_open_at(&config, "document", || panic!("not opted in")).unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), "-- no palette\n");
        fs::write(&config, [0xff]).unwrap();
        assert!(note_open_at(&config, "document", || panic!("unreadable")).is_err());
    }

    #[test]
    fn the_same_state_retries_a_failed_reload_without_undoing_rex_config_edits() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("init.lua");
        let original = loader(Path::new("/p/init.lua"), Path::new("/bin/leaf"), true);
        fs::write(&config, &original).unwrap();
        let state = "idle classic extensions:abc";
        let next = with_open(&original, state);
        let edited = format!("{next}-- another edit\n");
        let result = note_open_at(&config, state, || {
            assert_eq!(fs::read_to_string(&config).unwrap(), next);
            fs::write(&config, &edited).unwrap();
            Err("Rex is offline".into())
        });
        assert_eq!(result.unwrap_err(), "Rex is offline");
        assert_eq!(fs::read_to_string(&config).unwrap(), edited);
        let mut retried = false;
        note_open_at(&config, state, || {
            retried = true;
            Ok(())
        })
        .unwrap();
        assert!(retried);
        note_open_at(&config, state, || panic!("already reloaded")).unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), edited);
    }

    #[test]
    fn retrying_an_interrupted_install_reloads_even_if_the_palette_was_already_written() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("init.lua");
        fs::write(&config, "-- leaf palette state: reader\n").unwrap();
        let mut reloaded = false;
        update_palette(&config, "reader", true, || {
            reloaded = true;
            Ok(())
        })
        .unwrap();
        assert!(reloaded);
        note_open_at(&config, "reader", || panic!("already reloaded")).unwrap();
    }

    #[test]
    fn a_successful_reload_does_not_clear_a_newer_failed_notification() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("init.lua");
        fs::write(&config, "-- leaf palette state: idle\n").unwrap();
        note_open_at(&config, "diff", || {
            note_open_at(&config, "document", || Err("offline".into())).unwrap_err();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            "-- leaf palette state: document\n"
        );
        let result = note_open_at(&config, "document", || Err("retried".into()));
        assert_eq!(result.unwrap_err(), "retried");
    }

    #[test]
    fn the_block_changes_when_the_plugin_does() {
        let block = loader(Path::new("/p/init.lua"), Path::new("/bin/leaf"), true);
        assert!(block.contains(&format!("-- plugin: {:016x}\n", fnv1a(SOURCE))));
        assert_ne!(fnv1a("rex.action{a}"), fnv1a("rex.action{b}"));
        assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
        // Rewriting the open line keeps the version.
        assert!(with_open(&block, "diff").contains("-- plugin: "));
    }

    #[test]
    fn the_installed_block_names_the_plugin_the_leaf_and_what_is_open() {
        let block = loader(
            Path::new("/p/leaf/init.lua"),
            Path::new("/bin/le\"af"),
            true,
        );
        let config = format!("x = 1\n{}", with_open(&block, "document diff"));
        assert_eq!(
            Installed::read(&config),
            Some(Installed {
                plugin: PathBuf::from("/p/leaf/init.lua"),
                bin: PathBuf::from("/bin/le\"af"),
                open: "document diff".to_owned(),
                resume: true,
            })
        );
        assert_eq!(Installed::read("no leaf here"), None);
        // Rebuilding the block for a new plugin keeps what's open.
        let installed = Installed::read(&config).unwrap();
        let next = with_open(
            &with_block(
                &config,
                Some(&loader(&installed.plugin, &installed.bin, installed.resume)),
            ),
            &installed.open,
        );
        assert_eq!(next, config);
    }

    #[test]
    fn an_update_keeps_resume_false_in_the_setup_call() {
        let block = loader(Path::new("/p/init.lua"), Path::new("/bin/leaf"), true);
        let edited = block.replace("/bin/leaf\" }", "/bin/leaf\" }, resume = false");
        assert!(edited.contains(".setup({ bin = { \"/bin/leaf\" }, resume = false })"));
        let installed = Installed::read(&edited).unwrap();
        assert!(!installed.resume);
        assert_eq!(
            loader(&installed.plugin, &installed.bin, installed.resume),
            edited
        );
        assert!(Installed::read(&block).unwrap().resume);
        let odd = loader(
            Path::new("/opt/resume = false/init.lua"),
            Path::new("/opt/resume = false/leaf"),
            true,
        );
        assert!(Installed::read(&odd).unwrap().resume);
    }

    #[test]
    fn a_block_is_appended_and_replaced_and_removed() {
        let first = with_block(
            "rex.bind(\"cmd+b\", \"client.sidebar.toggle\")\n",
            Some("BLOCK\n"),
        );
        assert!(first.contains("cmd+b"));
        assert!(first.trim_end().ends_with("BLOCK"));
        let marked = with_block("keep\n", Some(&format!("{BEGIN}\nold\n{END}\n")));
        let replaced = with_block(&marked, Some(&format!("{BEGIN}\nnew\n{END}\n")));
        assert!(replaced.contains("new"));
        assert!(!replaced.contains("old"));
        assert!(replaced.starts_with("keep"));
        let removed = with_block(&replaced, None);
        assert!(removed.starts_with("keep"));
        assert!(!removed.contains("leaf"));
    }
}
