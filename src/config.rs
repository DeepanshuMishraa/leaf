use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::Deserialize;

use crate::audiokeys::{AudioAction, AudioLibraryAction};
use crate::boardkeys::BoardAction;
use crate::browserkeys::BrowserAction;
use crate::dbkeys::{DbAction, DbInputAction};
use crate::diffkeys::{CommentsAction, ConfirmAction, DiffAction, OverviewAction, VerdictAction};
use crate::diffview::Layout;
use crate::gitkeys::GitAction;
use crate::keymap::{self, Keymap};
use crate::mono::Rgb;
use crate::outline::{self, OutlineAction};
use crate::plankeys::{PlanAction, PlanNotesAction, PlanQuitAction};
use crate::planview::Jump;
use crate::prkeys::{PrAction, PrListAction};
use crate::readerkeys::{BookmarksAction, InkAction, ReaderAction};
use crate::sheetkeys::SheetAction;

/// Replaces `path` through a temporary file, so a failed write leaves the old
/// text whole. A symlinked config is written at its target, keeping the link,
/// and a read-only one is refused as a plain write would be.
pub(crate) fn atomic_write(path: &Path, text: &str) -> std::io::Result<()> {
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let path = target.as_path();
    if fs::metadata(path).is_ok_and(|meta| meta.permissions().readonly()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the file is read-only",
        ));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "leaf".to_owned());
    let temp = path.with_file_name(format!(".{name}.leaf-{}.tmp", std::process::id()));
    fs::write(&temp, text)?;
    if let Ok(meta) = fs::metadata(path) {
        let _ = fs::set_permissions(&temp, meta.permissions());
    }
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

pub const DEFAULT_MAX_WIDTH: u16 = 76;
pub const DEFAULT_MAX_IMAGE_ROWS: u16 = 28;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub extensions: std::collections::BTreeMap<String, toml::Value>,
    pub reader: ReaderConfig,
    pub diff: DiffConfig,
    pub outline: OutlineConfig,
    pub plan: PlanConfig,
    pub board: BoardConfig,
    #[serde(deserialize_with = "keys_with_layout")]
    pub keys: KeysConfig,
    pub simulator: SimulatorConfig,
    pub links: LinksConfig,
    pub agents: Vec<AgentConfig>,
    pub git: GitConfig,
    /// What translates a page; left out, nothing does.
    pub translate: Option<crate::translate::Settings>,
}

impl Config {
    /// What translates a page, or `None` when `[translate]` isn't set.
    pub fn translate_engine(&self) -> Result<Option<crate::translate::Engine>, String> {
        self.translate
            .as_ref()
            .map(crate::translate::Settings::engine)
            .transpose()
    }
}

/// `[git]`: settings for `leaf git`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitConfig {
    /// Your own commands, listed under `:` and on their keys.
    pub commands: Vec<GitCommand>,
}

/// A `[[git.commands]]` entry. `run` goes to `sh` in the worktree, with
/// `{oid}`, `{branch}`, `{path}` and `{root}` replaced for the selection.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitCommand {
    pub name: String,
    pub run: String,
    #[serde(default)]
    pub key: Option<String>,
    /// Hand it the terminal instead of showing what it prints.
    #[serde(default)]
    pub terminal: bool,
}

impl GitCommand {
    pub fn chord(&self) -> Option<keymap::Chord> {
        self.key
            .as_deref()
            .and_then(|k| keymap::Chord::parse(k).ok())
    }
}

impl GitConfig {
    fn check(&self) -> Result<(), String> {
        for (index, command) in self.commands.iter().enumerate() {
            let at = index + 1;
            if command.name.trim().is_empty() || command.run.trim().is_empty() {
                return Err(format!(
                    "git.commands entry {at} needs a name and a command to run"
                ));
            }
            if let Some(key) = &command.key {
                keymap::Chord::parse(key)
                    .map_err(|why| format!("git.commands \"{}\": {why}", command.name))?;
            }
        }
        Ok(())
    }
}

/// An agent CLI added or customized with `[[agents]]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    pub name: String,
    pub start: Option<Vec<String>>,
}

fn check_agents(agents: &[AgentConfig]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for (index, agent) in agents.iter().enumerate() {
        let name = &agent.name;
        if Path::new(name).file_name() != Some(name.as_ref())
            || name.chars().any(|c| c.is_whitespace() || c.is_control())
            || name.eq_ignore_ascii_case(crate::palette::ANY_AGENT)
        {
            return Err(format!(
                "agents[{}].name must be an executable name such as fx. The name any is reserved.",
                index + 1
            ));
        }
        if !names.insert(crate::agent::agent_id(name).to_ascii_lowercase()) {
            return Err(format!("Agent {name:?} is configured more than once."));
        }
        if let Some(start) = &agent.start {
            let valid = start.split_first().is_some_and(|(program, args)| {
                !program.trim().is_empty()
                    && !program.contains("{prompt}")
                    && args.iter().any(|arg| arg.contains("{prompt}"))
                    && start.iter().all(|arg| !arg.contains('\0'))
            });
            if !valid {
                return Err(format!(
                    "Agent {name:?} needs a start array with an executable followed by arguments containing {{prompt}}."
                ));
            }
        }
    }
    Ok(())
}

/// `[simulator]`: the iOS/Android simulator pane, on macOS. `leaf sim install`
/// downloads its models and turns it on; Rex's palette offers it only then.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SimulatorConfig {
    pub enabled: bool,
    /// Draw a flat 2D screen instead of a 3D phone model (`--2d` / `--flat`).
    pub flat: bool,
    /// Keep Android devices awake while plugged in (scrcpy `stay_awake=true`).
    pub stay_awake: bool,
    /// Turn the physical Android screen off while mirroring (scrcpy `-S`).
    pub turn_screen_off: bool,
    /// Override Android screen-off timeout in seconds while connected, restored on exit.
    pub screen_off_timeout: Option<u64>,
    /// Turn the Android device screen off when closing the pane (`power_off_on_close=true`).
    pub power_off_on_close: bool,
    /// Extra `key=value` options passed to `com.genymobile.scrcpy.Server`.
    pub scrcpy_args: Vec<String>,
}

impl SimulatorConfig {
    // scrcpy parses the timeout in milliseconds as a Java int.
    pub(crate) const MAX_SCREEN_OFF_SECONDS: u64 = i32::MAX as u64 / 1000;

    pub(crate) fn check_scrcpy_arg(arg: &str) -> Result<(), String> {
        let (key, value) = arg.split_once('=').unwrap_or_default();
        if key.is_empty()
            || value.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:,-".contains(&b))
        {
            return Err(format!(
                "invalid scrcpy argument `{arg}`. Use key=value with ASCII letters, digits or punctuation supported by leaf."
            ));
        }
        if matches!(
            key,
            "scid"
                | "tunnel_forward"
                | "video"
                | "audio"
                | "control"
                | "clipboard_autosync"
                | "video_codec"
                | "send_device_meta"
                | "send_dummy_byte"
                | "send_frame_meta"
                | "send_codec_meta"
                | "send_stream_meta"
                | "raw_stream"
                | "cleanup"
                | "stay_awake"
                | "power_off_on_close"
                | "screen_off_timeout"
        ) {
            return Err(format!(
                "leaf manages the scrcpy option `{key}`. Remove it from the extra arguments."
            ));
        }
        Ok(())
    }

    fn check(&self) -> Result<(), String> {
        if self
            .screen_off_timeout
            .is_some_and(|seconds| seconds > Self::MAX_SCREEN_OFF_SECONDS)
        {
            return Err(format!(
                "simulator.screen_off_timeout must be at most {} seconds",
                Self::MAX_SCREEN_OFF_SECONDS
            ));
        }
        self.scrcpy_args
            .iter()
            .try_for_each(|arg| Self::check_scrcpy_arg(arg))
    }
}

/// `[links]`: where `leaf rex links` opens a Markdown path `cmd`-clicked in Rex.
#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinksConfig {
    pub placement: crate::links::Placement,
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlanConfig {
    /// Where `]`, `[` and the other block jumps leave the block they land on.
    pub jump: Jump,
    /// Rows kept below the cursor as it moves down, like Vim's `scrolloff`
    /// but only at the bottom edge. At most half the screen is used.
    pub scrolloff: usize,
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BoardConfig {
    #[serde(deserialize_with = "board_color")]
    pub background: Option<Rgb>,
    #[serde(deserialize_with = "board_color")]
    pub foreground: Option<Rgb>,
}

fn board_color<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Rgb>, D::Error> {
    let text = String::deserialize(deserializer)?;
    if let Some(digits) = text.strip_prefix('#')
        && matches!(digits.len(), 3 | 6)
        && digits.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Ok(crate::boardsvg::parse_color(&text));
    }
    Err(serde::de::Error::custom(
        "Use a hex color such as #fff or #1e1e1e.",
    ))
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    /// The layout a diff opens in. Left out, it opens in the one last used;
    /// `--inline` on the command line wins over either.
    pub layout: Option<Layout>,
    /// Wrap long code lines when a diff opens.
    pub wrap: bool,
    /// Check for changes while a diff is open.
    pub auto_refresh: bool,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            layout: None,
            wrap: false,
            auto_refresh: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutlineConfig {
    /// The sidebar's width when it first opens, in columns.
    pub width: u16,
}

impl Default for OutlineConfig {
    fn default() -> Self {
        Self {
            width: outline::SIDEBAR_COLUMNS,
        }
    }
}

/// Declares `KeysConfig`: one `[keys.<view>]` table for each view's actions.
macro_rules! keys_config {
    ($($field:ident: $action:ty),+ $(,)?) => {
        /// `[keys.<view>]`: each names an action and the key, or list of keys,
        /// that does it. Actions left out keep their default keys.
        #[derive(Debug, Default, Clone, PartialEq, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct KeysConfig {
            $(pub $field: Keymap<$action>,)+
            /// `[keys.layout]`: another keyboard layout, for every view.
            pub layout: keymap::Layout,
        }

        impl KeysConfig {
            /// Hands `[keys.layout]` to every view's keys.
            fn share_layout(mut self) -> Self {
                $(self.$field.set_layout(&self.layout);)+
                self
            }

            /// Every table with every action at its default keys: `leaf keys`.
            pub fn defaults_toml() -> String {
                [$(keymap::defaults_toml::<$action>()),+].join("\n")
            }

            /// The `[keys.<view>]` names, each with the field it fills.
            #[cfg(test)]
            fn views() -> Vec<(&'static str, &'static str)> {
                vec![$((stringify!($field), <$action as keymap::Action>::VIEW)),+]
            }

            #[cfg(test)]
            fn check_tables() {
                $(keymap::check::<$action>();)+
            }
        }
    };
}

keys_config! {
    reader: ReaderAction,
    ink: InkAction,
    bookmarks: BookmarksAction,
    outline: OutlineAction,
    diff: DiffAction,
    git: GitAction,
    diff_comments: CommentsAction,
    diff_overview: OverviewAction,
    confirm_post: ConfirmAction,
    verdict: VerdictAction,
    plan: PlanAction,
    plan_notes: PlanNotesAction,
    plan_quit: PlanQuitAction,
    board: BoardAction,
    browser: BrowserAction,
    pr_list: PrListAction,
    pr: PrAction,
    sheet: SheetAction,
    db: DbAction,
    db_input: DbInputAction,
    audio: AudioAction,
    audio_library: AudioLibraryAction,
}

fn keys_with_layout<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<KeysConfig, D::Error> {
    KeysConfig::deserialize(deserializer).map(KeysConfig::share_layout)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReaderConfig {
    pub max_width: u16,
    /// Tallest an inline figure or equation gets, in rows.
    pub max_image_rows: u16,
    pub colorful_markdown: bool,
    pub hide_link_urls: bool,
}

impl ReaderConfig {
    fn check(&self) -> Result<(), String> {
        if self.max_width == 0 {
            return Err("reader.max_width must be an integer from 1 through 65535".into());
        }
        if self.max_image_rows == 0 {
            return Err("reader.max_image_rows must be an integer from 1 through 65535".into());
        }
        Ok(())
    }
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            max_width: DEFAULT_MAX_WIDTH,
            max_image_rows: DEFAULT_MAX_IMAGE_ROWS,
            colorful_markdown: false,
            hide_link_urls: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Could not load settings in {path}:\n{cause}", path = .path.display())]
pub struct ConfigFailed {
    pub path: PathBuf,
    pub cause: String,
}

/// Where `config.toml` is read from: `$XDG_CONFIG_HOME/leaf`, else `~/.config/leaf`.
pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .map(|home| home.join("leaf").join("config.toml"))
}

/// Sets `enabled = true` under `[simulator]` in leaf's config, keeping the
/// rest of the file as it was. Returns the file's path.
pub fn enable_simulator() -> Result<PathBuf, (PathBuf, io::Error)> {
    let path = default_path().ok_or_else(|| {
        (
            PathBuf::from("~/.config/leaf/config.toml"),
            io::Error::new(
                io::ErrorKind::NotFound,
                "neither XDG_CONFIG_HOME nor HOME is set",
            ),
        )
    })?;
    // A symlink (a managed dotfile) keeps pointing at the file it names:
    // that file is read and replaced. It's resolved once, so both use the
    // same file even if the link is repointed meanwhile.
    let target = match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(&path).map_err(|error| (path.clone(), error))?
        }
        _ => path.clone(),
    };
    let text = match std::fs::read_to_string(&target) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err((path, error)),
    };
    let updated = with_simulator_enabled(&text);
    if updated != text {
        // The edit works line by line; a file it can't read the same way
        // as leaf does (an inline `simulator = { … }`, or a file that was
        // already broken) is left alone rather than broken.
        if !simulator_enabled_in(&updated) {
            return Err((
                path,
                io::Error::other(
                    "leaf couldn't set it in this file without breaking it (it defines simulator in a form leaf doesn't edit, or doesn't parse). Set `enabled = true` under [simulator] yourself, then run `leaf config check`",
                ),
            ));
        }
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|error| (path.clone(), error))?;
        }
        // Written beside and renamed over, so a failed write (a full disk)
        // leaves the old file whole.
        let partial = target.with_extension(format!("toml.{}.tmp", std::process::id()));
        let written = std::fs::write(&partial, updated)
            .and_then(|()| std::fs::File::open(&partial)?.sync_all())
            .and_then(|()| std::fs::rename(&partial, &target));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&partial);
            return Err((path, error));
        }
    }
    Ok(path)
}

/// Whether `text` parses as TOML with `simulator.enabled` true.
fn simulator_enabled_in(text: &str) -> bool {
    parse(text, |id| id == "sim").is_ok_and(|config| config.simulator.enabled)
}

/// `text` with `enabled = true` in its `[simulator]` table: an `enabled`
/// line there is replaced, else a top-level `simulator.enabled` line, else
/// one is added to the table, else the table is appended.
fn with_simulator_enabled(text: &str) -> String {
    let section = if text.parse::<toml::Table>().ok().is_some_and(|root| {
        root.get("extensions").and_then(|v| v.get("sim")).is_some()
            && root
                .get("simulator")
                .and_then(|v| v.get("enabled"))
                .is_none()
    }) {
        "extensions.sim"
    } else {
        "simulator"
    };
    let lines: Vec<&str> = text.lines().collect();
    let header = |line: &str| line.trim().starts_with('[');
    // `simulator.enabled = …` before any table: a [simulator] table added
    // after it would define simulator twice.
    let top = lines
        .iter()
        .position(|line| header(line))
        .unwrap_or(lines.len());
    let dotted = |line: &str| {
        line.split('=').next().is_some_and(|key| {
            let parts: Vec<&str> = key.split('.').map(|part| unquoted(part.trim())).collect();
            parts.join(".") == format!("{section}.enabled")
        })
    };
    if let Some(index) = (0..top).find(|&index| dotted(lines[index])) {
        let mut out: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        out[index] = format!("{section}.enabled = true");
        let mut joined = out.join("\n");
        joined.push('\n');
        return joined;
    }
    let Some(start) = lines
        .iter()
        .position(|line| table_name(line).as_deref() == Some(section))
    else {
        let mut out = text.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("[{section}]\nenabled = true\n"));
        return out;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| header(line))
        .map_or(lines.len(), |offset| start + 1 + offset);
    let mut out: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    // The key however it's written: `enabled`, `"enabled"` or `'enabled'`.
    let key =
        |line: &str| line.split('=').next().map(|key| unquoted(key.trim())) == Some("enabled");
    match (start + 1..end).find(|&index| key(lines[index])) {
        Some(index) => out[index] = "enabled = true".into(),
        None => out.insert(start + 1, "enabled = true".into()),
    }
    let mut joined = out.join("\n");
    joined.push('\n');
    joined
}

/// The table a `[name]` header line opens, however it's spaced, quoted or
/// commented (`[ simulator ]  # the pane`); None for any other line,
/// including `[[array]]` headers.
fn table_name(line: &str) -> Option<String> {
    let line = line.split('#').next()?.trim();
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    if inner.starts_with('[') {
        return None;
    }
    Some(unquoted(inner.trim()).to_owned())
}

/// A TOML key or table name without its quotes, if it has them.
fn unquoted(name: &str) -> &str {
    name.strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
        .or_else(|| {
            name.strip_prefix('\'')
                .and_then(|name| name.strip_suffix('\''))
        })
        .unwrap_or(name)
}

pub fn load() -> Result<Config, ConfigFailed> {
    read(|_| false)
}

pub fn load_for(feature: crate::Feature) -> Result<Config, ConfigFailed> {
    read(|id| {
        id == feature.id()
            || (feature == crate::Feature::Reader
                && id == "translate"
                && crate::Feature::Translate.enabled())
    })
}

fn read(include: impl Fn(&str) -> bool) -> Result<Config, ConfigFailed> {
    let Some(path) = default_path() else {
        return Ok(Config::default());
    };
    let failed = |cause: String| ConfigFailed {
        path: path.clone(),
        cause: cause.trim_end().to_owned(),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(failed(error.to_string())),
    };
    let config = parse(&text, include).map_err(failed)?;
    config.reader.check().map_err(failed)?;
    config.simulator.check().map_err(failed)?;
    config.translate_engine().map_err(failed)?;
    if !(outline::SIDEBAR_MIN..=outline::SIDEBAR_MAX).contains(&config.outline.width) {
        return Err(failed(format!(
            "outline.width must be from {} through {} columns; it is {}",
            outline::SIDEBAR_MIN,
            outline::SIDEBAR_MAX,
            config.outline.width
        )));
    }
    config.keys.check_overlaps().map_err(failed)?;
    check_agents(&config.agents).map_err(failed)?;
    config.git.check().map_err(failed)?;
    Ok(config)
}

fn native_table(id: &str) -> Option<&str> {
    match id {
        "sim" => Some("simulator"),
        "reader" | "board" | "diff" | "plan" | "git" | "translate" => Some(id),
        _ => None,
    }
}

fn parse(text: &str, include: impl Fn(&str) -> bool) -> Result<Config, String> {
    let config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    if !config
        .extensions
        .keys()
        .any(|id| include(id) && native_table(id).is_some())
    {
        return Ok(config);
    }
    let mut root = text.parse::<toml::Table>().map_err(|e| e.to_string())?;
    for (id, value) in &config.extensions {
        if !include(id) {
            continue;
        }
        let Some(table) = native_table(id) else {
            continue;
        };
        let settings = value
            .as_table()
            .ok_or_else(|| format!("extensions.{id} must be a table"))?;
        let legacy = root
            .entry(table)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| format!("{table} must be a table"))?;
        for (key, value) in settings {
            if legacy.insert(key.clone(), value.clone()).is_some() {
                return Err(format!(
                    "both {table}.{key} and extensions.{id}.{key} are set. Keep one definition."
                ));
            }
        }
    }
    root.try_into().map_err(|e: toml::de::Error| e.to_string())
}

pub fn check() -> Result<(), String> {
    let state = crate::extstore::local()?;
    let config = read(|id| crate::builtin::find(id).is_some_and(|f| state.installed(f)))
        .map_err(|e| e.to_string())?;
    for (id, value) in &config.extensions {
        if !crate::extmanifest::valid_id(id) || !value.is_table() {
            return Err(format!(
                "use an extension table such as [extensions.clock], not `extensions.{}`.",
                id.escape_debug()
            ));
        }
        if let Some(package) = state.packages.get(id) {
            package.manifest.resolve(Some(value))?;
        } else if let Some(feature) = crate::builtin::find(id)
            && state.installed(feature)
        {
            if native_table(id).is_none() && value.as_table().is_some_and(|t| !t.is_empty()) {
                return Err(format!(
                    "extensions.{id} has no settings. Run `leaf extension info {id}`."
                ));
            }
        } else {
            eprintln!(
                "leaf: {id} isn't installed. Settings under [extensions.{id}] are kept but not in use."
            );
        }
    }
    Ok(())
}

impl KeysConfig {
    /// Refuses keys two tables would both want at once. With a stroke picked,
    /// `[keys.ink]` hears a key before the reader, so a color sharing an ink
    /// key could never be picked there.
    pub fn check_overlaps(&self) -> Result<(), String> {
        use keymap::Action;
        let colors = ReaderAction::TABLE
            .iter()
            .filter(|(_, action, _)| action.hue().is_some());
        for ((ink_name, ink, _), what) in InkAction::TABLE.iter().zip(InkAction::ABOUT) {
            for (color_name, color, _) in colors.clone() {
                let shared = self
                    .reader
                    .effective_chords(*color)
                    .find(|&chord| self.ink.hears(chord, *ink));
                if let Some(chord) = shared {
                    return Err(format!(
                        "keys.ink.{ink_name} and keys.reader.{color_name} both use `{}`, so with a stroke picked that key would only {what}. Give one of them another key.",
                        chord.label(),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, simulator_enabled_in, table_name, with_simulator_enabled};

    #[test]
    fn extension_settings_use_the_original_types_and_do_not_replace_legacy_values() {
        let text = "[reader]\nmax_width=83\n[extensions.reader]\nmax_image_rows=19\n[extensions.diff]\nwrap=true\n[extensions.clock]\nformat='12h'\n";
        let config = super::parse(text, |_| true).unwrap();
        assert_eq!(config.reader.max_width, 83);
        assert_eq!(config.reader.max_image_rows, 19);
        assert!(config.diff.wrap);
        assert_eq!(config.extensions["clock"]["format"].as_str(), Some("12h"));
        assert!(
            super::parse(&text.replace("max_image_rows", "max_width"), |_| true)
                .unwrap_err()
                .contains("extensions.reader.max_width")
        );
        let bad = "[extensions.board]\nforeground=7";
        assert!(super::parse(bad, |_| true).is_err());
        assert!(super::parse(bad, |id| id == "reader").is_ok());
    }

    #[test]
    fn simulator_setup_respects_its_extension_namespace() {
        for before in [
            "[extensions.sim]\nenabled = false\nflat = true\n",
            "extensions.sim.enabled = false\n",
        ] {
            let after = with_simulator_enabled(before);
            assert_eq!(after, before.replace("false", "true"));
            assert!(simulator_enabled_in(&after));
        }
    }

    #[test]
    fn git_commands_need_a_name_a_command_and_a_real_key() {
        let good: Config =
            toml::from_str("[[git.commands]]\nname = 'lint'\nrun = 'make lint'\nkey = 'ctrl+l'\n")
                .unwrap();
        assert!(good.git.check().is_ok());
        assert!(good.git.commands[0].chord().is_some());
        let bad: Config =
            toml::from_str("[[git.commands]]\nname = 'lint'\nrun = 'make'\nkey = 'hyper+l'\n")
                .unwrap();
        assert!(bad.git.check().unwrap_err().contains("lint"));
    }

    #[test]
    fn simulator_rejects_timeouts_beyond_scrcpy_range_and_protocol_overrides() {
        use super::SimulatorConfig;

        let mut simulator = SimulatorConfig {
            screen_off_timeout: Some(SimulatorConfig::MAX_SCREEN_OFF_SECONDS),
            scrcpy_args: vec!["max_fps=30".into()],
            ..SimulatorConfig::default()
        };
        assert!(simulator.check().is_ok());
        simulator.screen_off_timeout = Some(SimulatorConfig::MAX_SCREEN_OFF_SECONDS + 1);
        assert!(
            simulator
                .check()
                .unwrap_err()
                .contains("screen_off_timeout")
        );
        simulator.screen_off_timeout = None;
        simulator.scrcpy_args.push("control=false".into());
        assert!(simulator.check().unwrap_err().contains("leaf manages"));
    }

    #[test]
    fn custom_agents_validate_executable_names_and_prompt_arguments() {
        let config: Config = toml::from_str(
            r#"
            [[agents]]
            name = "fx"
            start = ["fx", "{prompt}"]

            [[agents]]
            name = "other-agent"
        "#,
        )
        .unwrap();
        assert!(super::check_agents(&config.agents).is_ok());

        for invalid in [
            r#"{ name = "/opt/bin/fx" }"#,
            r#"{ name = "any" }"#,
            r#"{ name = "fx" }, { name = "FX" }"#,
            r#"{ name = "agy" }, { name = "antigravity" }"#,
            r#"{ name = "fx", start = [] }"#,
            r#"{ name = "fx", start = ["fx", "--interactive"] }"#,
            r#"{ name = "fx", start = ["{prompt}", "{prompt}"] }"#,
        ] {
            let parsed: Config = toml::from_str(&format!("agents = [{invalid}]")).unwrap();
            assert!(super::check_agents(&parsed.agents).is_err(), "{invalid}");
        }
    }

    #[test]
    fn table_headers_are_read_however_written() {
        assert_eq!(table_name("[simulator]").as_deref(), Some("simulator"));
        assert_eq!(
            table_name("  [ simulator ]  # the pane").as_deref(),
            Some("simulator")
        );
        assert_eq!(table_name("['simulator']").as_deref(), Some("simulator"));
        assert_eq!(table_name("[keys.reader]").as_deref(), Some("keys.reader"));
        assert_eq!(table_name("[[simulator]]"), None);
        assert_eq!(table_name("enabled = true"), None);
    }

    #[test]
    fn enabling_the_simulator_edits_only_its_table() {
        assert_eq!(with_simulator_enabled(""), "[simulator]\nenabled = true\n");
        assert_eq!(
            with_simulator_enabled("[reader]\nmax_width = 90"),
            "[reader]\nmax_width = 90\n\n[simulator]\nenabled = true\n"
        );
        assert_eq!(
            with_simulator_enabled("[simulator]\nenabled = false\n[diff]\nlayout = \"inline\"\n"),
            "[simulator]\nenabled = true\n[diff]\nlayout = \"inline\"\n"
        );
        assert_eq!(
            with_simulator_enabled("[simulator]\n[keys.reader]\n"),
            "[simulator]\nenabled = true\n[keys.reader]\n"
        );
        // However the key is written, it's replaced, not duplicated.
        for key in ["\"enabled\"", "'enabled'", "enabled"] {
            let updated = with_simulator_enabled(&format!("[simulator]\n{key} = false\n"));
            assert_eq!(updated, "[simulator]\nenabled = true\n", "{key}");
        }
        // However the header is written, the one table is edited.
        for header in [
            "[ simulator ]",
            "[simulator]  # the pane",
            "[\"simulator\"]",
        ] {
            let text = format!("{header}\nenabled = false\n");
            let updated = with_simulator_enabled(&text);
            assert_eq!(updated, format!("{header}\nenabled = true\n"), "{header}");
            let parsed: Config = toml::from_str(&updated).expect("parses");
            assert!(parsed.simulator.enabled, "{header}");
        }
        let enabled: Config =
            toml::from_str(&with_simulator_enabled("[reader]\nmax_width = 90\n")).expect("parses");
        assert!(enabled.simulator.enabled);
        assert_eq!(enabled.reader.max_width, 90);
    }

    #[test]
    fn a_dotted_simulator_key_is_edited_and_an_inline_table_refused() {
        let updated =
            with_simulator_enabled("simulator.enabled = false\n[reader]\nmax_width = 90\n");
        assert_eq!(
            updated,
            "simulator.enabled = true\n[reader]\nmax_width = 90\n"
        );
        assert!(simulator_enabled_in(&updated));
        // Line edits can't reach into an inline table: the result doesn't
        // parse, so enable_simulator leaves the file alone.
        let inline = with_simulator_enabled("simulator = { enabled = false }\n");
        assert!(!simulator_enabled_in(&inline));
    }
    use crate::diffkeys::DiffAction;
    use crate::readerkeys::ReaderAction;

    #[test]
    fn every_keys_table_is_named_for_its_field_and_sound() {
        super::KeysConfig::check_tables();
        for (field, view) in super::KeysConfig::views() {
            assert_eq!(field, view);
        }
    }

    #[test]
    fn the_printed_defaults_read_back_as_the_defaults() {
        let printed = super::KeysConfig::defaults_toml();
        let config: Config = toml::from_str(&printed).unwrap();
        assert_eq!(config.keys, super::KeysConfig::default());
        assert!(config.keys.check_overlaps().is_ok());
    }

    #[test]
    fn a_color_on_an_ink_key_is_refused() {
        let config: Config = toml::from_str("[keys.reader]\ncolor_1 = \"h\"").unwrap();
        let error = config.keys.check_overlaps().unwrap_err();
        assert!(
            error.contains("keys.ink.left") && error.contains("keys.reader.color_1"),
            "{error}"
        );
        let moved: Config =
            toml::from_str("[keys.reader]\ncolor_1 = \"h\"\n\n[keys.ink]\nleft = \"left\"")
                .unwrap();
        assert!(moved.keys.check_overlaps().is_ok());
    }

    #[test]
    fn diff_auto_refresh_defaults_to_on_and_accepts_a_boolean_override() {
        let config: Config = toml::from_str("[diff]\nwrap = true").unwrap();
        assert!(config.diff.auto_refresh);
        let config: Config = toml::from_str("[diff]\nauto_refresh = false").unwrap();
        assert!(!config.diff.auto_refresh);
        assert!(toml::from_str::<Config>("[diff]\nauto_refresh = 1").is_err());
    }

    #[test]
    fn minor_settings_read() {
        let config: Config =
            toml::from_str("[diff]\nlayout = \"inline\"\nwrap = true\n\n[outline]\nwidth = 40")
                .unwrap();
        assert_eq!(config.diff.layout, Some(crate::diffview::Layout::Inline));
        assert!(config.diff.wrap);
        assert_eq!(config.outline.width, 40);
        assert!(toml::from_str::<Config>("[diff]\nlayout = \"sideways\"").is_err());
        let config: Config = toml::from_str("[plan]\njump = \"top\"").unwrap();
        assert_eq!(config.plan.jump, crate::planview::Jump::Top);
        assert_eq!(config.plan.scrolloff, 0);
        let config: Config = toml::from_str("[plan]\nscrolloff = 3").unwrap();
        assert_eq!(config.plan.scrolloff, 3);
        assert_eq!(Config::default().plan.jump, crate::planview::Jump::Nearest);
        assert!(toml::from_str::<Config>("[plan]\njump = \"middle\"").is_err());
    }

    #[test]
    fn clicked_links_open_beside_unless_set_to_float() {
        use crate::links::Placement;
        assert_eq!(Config::default().links.placement, Placement::Beside);
        let config: Config = toml::from_str("[links]\nplacement = \"floating\"").unwrap();
        assert_eq!(config.links.placement, Placement::Floating);
        assert!(toml::from_str::<Config>("[links]\nplacement = \"float\"").is_err());
    }

    #[test]
    fn keys_rebind_per_view() {
        let config: Config = toml::from_str(
            "[keys.reader]\nquit = [\"x\", \"ctrl+q\"]\n\n[keys.diff]\nnext_file = \"tab\"",
        )
        .unwrap();
        assert_eq!(config.keys.reader.label(ReaderAction::Quit), "x/^q");
        assert_eq!(config.keys.reader.label(ReaderAction::ScrollDown), "j/↓");
        assert_eq!(config.keys.diff.label(DiffAction::NextFile), "tab");
    }

    #[test]
    fn the_layout_reaches_every_view() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let config: Config = toml::from_str("[keys.layout]\n\"йо\" = \"qj\"").unwrap();
        let typed = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert_eq!(
            config.keys.reader.actions(&typed('й')),
            config.keys.reader.actions(&typed('q'))
        );
        assert_eq!(
            config.keys.diff.actions(&typed('о')),
            config.keys.diff.actions(&typed('j'))
        );
        assert!(!config.keys.diff.actions(&typed('о')).is_empty());
    }

    #[test]
    fn a_color_the_layout_places_on_an_ink_key_is_refused() {
        for binding in ["р", "alt+р"] {
            let config: Config = toml::from_str(&format!(
                "[keys.reader]\ncolor_1 = \"{binding}\"\n[keys.layout]\n\"р\" = \"h\""
            ))
            .unwrap();
            let error = config.keys.check_overlaps().unwrap_err();
            assert!(
                error.contains("keys.ink.left") && error.contains("keys.reader.color_1"),
                "{error}"
            );
        }
    }

    #[test]
    fn an_ink_key_cannot_take_a_color_alias() {
        let layout_and_ink = "[keys.layout]\n\"р\" = \"1\"\n[keys.ink]\nleft = \"р\"";
        let config: Config = toml::from_str(layout_and_ink).unwrap();
        let error = config.keys.check_overlaps().unwrap_err();
        assert!(
            error.contains("keys.ink.left") && error.contains("keys.reader.color_1"),
            "{error}"
        );
        let shadowed: Config =
            toml::from_str(&format!("{layout_and_ink}\n[keys.reader]\nquit = \"р\"")).unwrap();
        assert!(shadowed.keys.check_overlaps().is_ok());

        let shifted: Config =
            toml::from_str("[keys.layout]\n\"%\" = \"1\"\n[keys.ink]\nleft = \"shift+%\"").unwrap();
        let error = shifted.keys.check_overlaps().unwrap_err();
        assert!(
            error.contains("keys.ink.left") && error.contains("`⇧%`"),
            "{error}"
        );
    }

    #[test]
    fn a_bad_binding_names_where_it_is() {
        let error = toml::from_str::<Config>("[keys.reader]\nquit = \"ctl+q\"")
            .unwrap_err()
            .to_string();
        assert!(error.contains("keys.reader.quit"), "{error}");
        let error = toml::from_str::<Config>("[keys.nowhere]\nquit = \"q\"")
            .unwrap_err()
            .to_string();
        assert!(error.contains("nowhere"), "{error}");
    }

    #[test]
    fn colorful_markdown_is_opt_in() {
        for (text, expected) in [
            ("", false),
            ("[reader]\nmax_width = 92", false),
            ("[reader]\ncolorful_markdown = false", false),
            ("[reader]\ncolorful_markdown = true", true),
        ] {
            let config: Config = toml::from_str(text).unwrap();
            assert_eq!(config.reader.colorful_markdown, expected, "{text:?}");
        }
    }

    #[test]
    fn hiding_link_urls_is_opt_in() {
        let default: Config = toml::from_str("[reader]\nmax_width = 92").unwrap();
        let hidden: Config =
            toml::from_str("[reader]\ncolorful_markdown = true\nhide_link_urls = true").unwrap();
        assert!(!default.reader.hide_link_urls);
        assert!(hidden.reader.hide_link_urls);
        assert!(hidden.reader.colorful_markdown);
    }

    #[test]
    fn max_image_rows_defaults_to_28_and_takes_a_custom_value() {
        assert_eq!(Config::default().reader.max_image_rows, 28);
        assert_eq!(
            Config::default().reader.max_image_rows,
            super::DEFAULT_MAX_IMAGE_ROWS
        );
        let config: Config = toml::from_str("[reader]\nmax_image_rows = 40").unwrap();
        assert_eq!(config.reader.max_image_rows, 40);
    }

    #[test]
    fn translate_is_off_until_its_table_is_set_and_a_bad_one_is_refused() {
        let none: Config = toml::from_str("").unwrap();
        assert_eq!(none.translate_engine(), Ok(None));
        let set: Config = toml::from_str("[translate]\ncommand = [\"trans\"]").unwrap();
        assert!(matches!(
            set.translate_engine(),
            Ok(Some(crate::translate::Engine::Command(_)))
        ));
        let bad: Config = toml::from_str("[translate]\nengine = \"openai-compatible\"").unwrap();
        assert!(bad.translate_engine().is_err());
    }

    #[test]
    fn a_zero_max_image_rows_is_refused() {
        let config: Config = toml::from_str("[reader]\nmax_image_rows = 0").unwrap();
        let error = config.reader.check().unwrap_err();
        assert!(error.contains("reader.max_image_rows"), "{error}");
    }
}
