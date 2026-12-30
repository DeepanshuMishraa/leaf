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
    /// Draw a flat 2D screen instead of a 3D device model (`--2d` / `--flat`).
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
    /// Rows kept above and below the cursor when scrolling, like Vim's `scrolloff`.
    /// At most half the screen is used.
    pub scrolloff: usize,
    /// Join the two sides of each change in split diffs with curved ribbons,
    /// in terminals that draw Kitty graphics.
    pub ribbons: bool,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            layout: None,
            wrap: false,
            auto_refresh: true,
            scrolloff: 0,
            ribbons: false,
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
    /// What `leaf <file>` opens a PDF in.
    pub pdf: Viewer,
    /// What `leaf <file>` opens an HTML file in.
    pub html: Viewer,
}

/// Where a PDF or HTML file opens: the reader, which reflows it to fit the
/// terminal, or `leaf browser`, which keeps the page layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Viewer {
    #[default]
    Reader,
    Browser,
}

/// The files `[reader] pdf` and `[reader] html` send to a viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Pdf,
    Html,
}

impl Page {
    /// The kind of page `path` is, by its extension in any case.
    pub fn of(path: &Path) -> Option<Page> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "pdf" => Some(Page::Pdf),
            "html" | "htm" | "xhtml" | "xht" => Some(Page::Html),
            _ => None,
        }
    }
}

impl ReaderConfig {
    /// The viewer `[reader] pdf` or `[reader] html` picks for `page`.
    pub fn viewer(&self, page: Page) -> Viewer {
        match page {
            Page::Pdf => self.pdf,
            Page::Html => self.html,
        }
    }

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
            pdf: Viewer::Reader,
            html: Viewer::Reader,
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

/// Enables the simulator in leaf's config, keeping the rest of the file as it was.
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
    enable_simulator_at(path)
}

fn enable_simulator_at(path: PathBuf) -> Result<PathBuf, (PathBuf, io::Error)> {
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
    check_simulator_enabled(&updated).map_err(|why| {
        (
            path.clone(),
            io::Error::other(format!(
                "{why}\nThe file is unchanged. Fix the settings, then run `leaf config check`."
            )),
        )
    })?;
    if updated != text {
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|error| (path.clone(), error))?;
        }
        // Written beside and renamed over, so a failed write (a full disk)
        // leaves the old file whole.
        let partial = target.with_extension(format!("toml.{}.tmp", std::process::id()));
        let written = std::fs::File::create(&partial)
            .and_then(|mut file| {
                // Set before the text, which can hold an API key, is written.
                if let Ok(meta) = std::fs::metadata(&target) {
                    file.set_permissions(meta.permissions())?;
                }
                io::Write::write_all(&mut file, updated.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| std::fs::rename(&partial, &target));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&partial);
            return Err((path, error));
        }
    }
    Ok(path)
}

fn check_simulator_enabled(text: &str) -> Result<(), String> {
    if !parse(text, |id| id == "sim")?.simulator.enabled {
        return Err(
            "leaf can't edit an inline simulator table. Set `enabled = true` yourself.".into(),
        );
    }
    Ok(())
}

/// TOML spans identify the real table and value without rewriting keys, comments or strings.
fn with_simulator_enabled(text: &str) -> String {
    let mut out = text.to_owned();
    let Ok(root) = toml::de::DeTable::parse(text) else {
        return out;
    };
    let root = root.into_inner();
    let legacy = root.get("simulator");
    let extensions = root.get("extensions");
    let sim = extensions.and_then(|v| v.get_ref().get("sim"));
    let table = if sim.is_some() && legacy.is_none_or(|v| v.get_ref().get("enabled").is_none()) {
        if extensions.is_some_and(|v| text[v.span()].starts_with('{')) {
            return out;
        }
        sim
    } else {
        legacy
    };
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let Some(table) = table else {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(newline);
        }
        if !out.is_empty() {
            out.push_str(newline);
        }
        out.push_str(&format!("[simulator]{newline}enabled = true{newline}"));
        return out;
    };
    let span = table.span();
    let source = &text[span.clone()];
    if !table.get_ref().is_table() || source.starts_with('{') {
        return out;
    }
    if let Some(enabled) = table.get_ref().get("enabled") {
        if enabled.get_ref().as_bool() == Some(false) {
            out.replace_range(enabled.span(), "true");
        }
    } else if source.starts_with('[') {
        let end = text[span.end..]
            .find(['\r', '\n'])
            .map_or(text.len(), |offset| span.end + offset);
        out.insert_str(end, &format!("{newline}enabled = true"));
    } else {
        let prefix = text[..span.end].rsplit('\n').next().unwrap_or_default();
        let prefix = prefix.trim_start_matches('\u{feff}');
        out.insert_str(
            span.end - prefix.len(),
            &format!("{prefix}.enabled = true{newline}"),
        );
    }
    out
}

pub fn load() -> Result<Config, ConfigFailed> {
    read(|_| false)
}

pub fn load_for(feature: crate::Feature) -> Result<Config, ConfigFailed> {
    let state = crate::extstore::local().map_err(|cause| ConfigFailed {
        path: default_path().unwrap_or_else(|| "~/.config/leaf/config.toml".into()),
        cause,
    })?;
    let include = settings_for(feature, |owner| state.installed(owner));
    // Until the old extension is removed, the table holds its settings.
    read(|id| !state.replaced(id) && include(id))
}

fn settings_for(
    feature: crate::Feature,
    installed: impl Fn(crate::Feature) -> bool,
) -> impl Fn(&str) -> bool {
    use crate::Feature::{Diff, Git, Reader, Translate};
    move |id| {
        (id == feature.id() && installed(feature))
            || (feature == Git && id == Diff.id() && installed(Diff))
            || (feature == Reader && id == Translate.id() && Translate.enabled())
    }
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
    parse(&text, include).map_err(failed)
}

fn parse(text: &str, include: impl Fn(&str) -> bool) -> Result<Config, String> {
    let config = parse_settings(text, include).map_err(|why| hide_source(text, why))?;
    config.reader.check()?;
    config.simulator.check()?;
    config.translate_engine()?;
    if !(outline::SIDEBAR_MIN..=outline::SIDEBAR_MAX).contains(&config.outline.width) {
        return Err(format!(
            "outline.width must be from {} through {} columns; it is {}",
            outline::SIDEBAR_MIN,
            outline::SIDEBAR_MAX,
            config.outline.width
        ));
    }
    config.keys.check_overlaps()?;
    check_agents(&config.agents)?;
    config.git.check()?;
    Ok(config)
}

/// A TOML error quotes the line it is about, which in a file with translation
/// settings can be the API key. Keeps where and why, and drops the quote.
fn hide_source(text: &str, why: String) -> String {
    if !text.contains("translate") {
        return why;
    }
    match toml::from_str::<Config>(text) {
        Err(error) => {
            let line = error
                .span()
                .map(|span| text[..span.start].matches('\n').count() + 1);
            match line {
                Some(line) => format!("line {line}: {}", error.message()),
                None => error.message().to_owned(),
            }
        }
        Ok(_) => why,
    }
}

fn native_table(id: &str) -> Option<&str> {
    match id {
        "sim" => Some("simulator"),
        "reader" | "board" | "diff" | "plan" | "git" | "translate" => Some(id),
        _ => None,
    }
}

fn parse_settings(text: &str, include: impl Fn(&str) -> bool) -> Result<Config, String> {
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
    let config = read(|id| {
        !state.replaced(id) && crate::builtin::find(id).is_some_and(|f| state.installed(f))
    })
    .map_err(|e| e.to_string())?;
    if let Some(engine) = config.translate_engine()?
        && let Some(name) = engine.missing_key(|name| std::env::var(name).ok())
    {
        // Someone may have put the key itself where the name goes, so only
        // what looks like a variable's name is printed.
        let name = if name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            name
        } else {
            "the variable named in `translate.key_env`"
        };
        eprintln!(
            "leaf: {name} isn't set, so translation has no API key. Set it, then run `leaf config check`."
        );
    }
    for package in state.packages.values() {
        if let Err(why) = package.check_name() {
            eprintln!("leaf: {why}");
        }
    }
    for (id, value) in &config.extensions {
        if !crate::extmanifest::valid_id(id) || !value.is_table() {
            return Err(format!(
                "use an extension table such as [extensions.clock], not `extensions.{}`.",
                id.escape_debug()
            ));
        }
        if state.replaced(id) {
            continue;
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
    use super::{
        Config, Page, Viewer, check_simulator_enabled, parse, settings_for, with_simulator_enabled,
    };
    use std::path::Path;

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
    fn shared_views_ignore_uninstalled_settings_but_check_disabled_ones() {
        use crate::Feature::{Diff, Reader};

        let text = "[reader]\nmax_width=92\n[diff]\nwrap=true\n\
                    [extensions.reader]\nmax_image_rows=0\n[extensions.diff]\nlayout='sideways'\n";
        let mut state = crate::extstore::State::default();
        for feature in [Reader, Diff] {
            let config = super::parse(text, settings_for(feature, |f| f != feature)).unwrap();
            assert_eq!(config.reader.max_width, 92);
            assert_eq!(config.reader.max_image_rows, super::DEFAULT_MAX_IMAGE_ROWS);
            assert!(config.diff.wrap);
            assert_eq!(config.diff.layout, None);
            assert!(config.extensions.contains_key(feature.id()));

            state.disabled.insert(feature.id().into());
            assert!(!state.enabled(feature));
            assert!(super::parse(text, settings_for(feature, |f| state.installed(f))).is_err());
        }
    }

    #[test]
    fn git_uses_installed_diff_settings_and_rejects_duplicate_legacy_keys() {
        use crate::Feature::{Diff, Git};

        let text = "[[extensions.git.commands]]\nname='lint'\nrun='make lint'\n\
                    [extensions.diff]\nlayout='inline'\nwrap=true\nauto_refresh=false\n";
        let mut state = crate::extstore::State::default();
        state.disabled.insert(Diff.id().into());
        let installed = |f| state.installed(f);
        let config = super::parse(text, settings_for(Git, installed)).unwrap();
        assert_eq!(config.git.commands[0].name, "lint");
        assert_eq!(config.diff.layout, Some(crate::diffview::Layout::Inline));
        assert!(config.diff.wrap);
        assert!(!config.diff.auto_refresh);

        let duplicate = format!("[diff]\nwrap=false\n{text}");
        let error = super::parse(&duplicate, settings_for(Git, installed)).unwrap_err();
        assert!(error.contains("extensions.diff.wrap"), "{error}");
        let config = super::parse(&duplicate, settings_for(Git, |f| f != Diff)).unwrap();
        assert_eq!(config.git.commands[0].name, "lint");
        assert_eq!(config.diff.layout, None);
        assert!(!config.diff.wrap);
        assert!(config.diff.auto_refresh);
    }

    #[test]
    fn simulator_setup_does_not_edit_table_names_inside_strings() {
        let note = "[extensions.clock]\nnote = '''\n[extensions.sim]\nenabled = false\n'''\n";
        let after =
            with_simulator_enabled(&format!("{note}[extensions.sim]\nenabled=false # false"));
        assert_eq!(
            after,
            format!("{note}[extensions.sim]\nenabled=true # false")
        );
        check_simulator_enabled(&after).unwrap();
    }

    #[test]
    fn simulator_setup_respects_its_extension_namespace() {
        for before in [
            "[extensions.sim]\nenabled = false\nflat = true\n",
            "extensions.sim.enabled = false\n",
            "[extensions . sim] # pane\r\n  'enabled'  = false # keep\r\n",
            "[ 'extensions' . \"sim\" ]\n\"enabled\"=false",
            "\"extensions\" . 'sim' . enabled=false  # pane\n",
            "[extensions]\n  sim.\"enabled\" = false\n",
            "[simulator]\nenabled=false\n[extensions.sim]\nflat=true\n",
        ] {
            let after = with_simulator_enabled(before);
            assert_eq!(after, before.replace("false", "true"));
            check_simulator_enabled(&after).unwrap();
            assert_eq!(with_simulator_enabled(&after), after);
        }
    }

    #[test]
    fn simulator_setup_adds_a_missing_key_without_redefining_a_table() {
        for (before, after) in [
            (
                "[extensions . 'sim'] # pane\r\nflat=true\r\n",
                "[extensions . 'sim'] # pane\r\nenabled = true\r\nflat=true\r\n",
            ),
            (
                "extensions.\"sim\".flat=true\n",
                "extensions.\"sim\".enabled = true\nextensions.\"sim\".flat=true\n",
            ),
            (
                "[extensions]\nsim.flat=true",
                "[extensions]\nsim.enabled = true\nsim.flat=true",
            ),
        ] {
            assert_eq!(with_simulator_enabled(before), after);
            check_simulator_enabled(after).unwrap();
        }
    }

    #[test]
    fn simulator_setup_checks_the_merged_settings_even_when_already_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for section in ["simulator", "extensions.sim"] {
            for enabled in [false, true] {
                for (setting, cause) in [
                    ("screen_off_timeout=2147484", "screen_off_timeout"),
                    ("scrcpy_args=['control=false']", "leaf manages"),
                ] {
                    let before = format!("[{section}]\nenabled = {enabled}\n{setting}\n");
                    std::fs::write(&path, &before).unwrap();
                    let (_, error) = super::enable_simulator_at(path.clone()).unwrap_err();
                    assert!(error.to_string().contains(cause), "{error}");
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
                }
            }
        }
        let mixed = "[simulator]\nenabled = true\n[extensions.sim]\nscreen_off_timeout=2147484\n";
        std::fs::write(&path, mixed).unwrap();
        let (_, error) = super::enable_simulator_at(path.clone()).unwrap_err();
        assert!(error.to_string().contains("screen_off_timeout"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), mixed);

        let valid =
            "[simulator]\nscreen_off_timeout=2147483\n[extensions.sim]\nenabled=false # pane\n";
        std::fs::write(&path, valid).unwrap();
        super::enable_simulator_at(path.clone()).unwrap();
        super::enable_simulator_at(path.clone()).unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            valid.replace("false", "true")
        );
    }

    #[cfg(unix)]
    #[test]
    fn simulator_setup_keeps_who_may_read_the_settings() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[simulator]\nenabled = false\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        super::enable_simulator_at(path.clone()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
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
        for header in [
            "[simulator]",
            "  [ simulator ]  # the pane",
            "['simulator']",
        ] {
            let after = with_simulator_enabled(&format!("{header}\n"));
            assert_eq!(after, format!("{header}\nenabled = true\n"));
            check_simulator_enabled(&after).unwrap();
        }
        assert_eq!(
            with_simulator_enabled("[keys.reader]\n"),
            "[keys.reader]\n\n[simulator]\nenabled = true\n"
        );
        for invalid in ["[[simulator]]", "enabled = true"] {
            assert!(check_simulator_enabled(&with_simulator_enabled(invalid)).is_err());
        }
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
            assert_eq!(updated, format!("[simulator]\n{key} = true\n"), "{key}");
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
        check_simulator_enabled(&updated).unwrap();
        for inline in [
            "simulator = { enabled = false }\n",
            "extensions.sim = { enabled = false }\n",
            "[extensions]\nsim = { flat = true }\n",
            "extensions = { sim.enabled = false }\n",
        ] {
            assert_eq!(with_simulator_enabled(inline), inline);
            assert!(check_simulator_enabled(inline).is_err());
        }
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
    fn diff_ribbons_are_off_until_asked_for_and_leave_the_layout_alone() {
        assert!(!Config::default().diff.ribbons);
        let config: Config = toml::from_str("[diff]\nribbons = true").unwrap();
        assert!(config.diff.ribbons);
        assert!(config.diff.layout.is_none());
        assert!(toml::from_str::<Config>("[diff]\nribbons = 1").is_err());
    }

    #[test]
    fn minor_settings_read() {
        let config: Config =
            toml::from_str("[diff]\nlayout = \"inline\"\nwrap = true\n\n[outline]\nwidth = 40")
                .unwrap();
        assert_eq!(config.diff.layout, Some(crate::diffview::Layout::Inline));
        assert!(config.diff.wrap);
        assert_eq!(config.diff.scrolloff, 0);
        let with_scrolloff: Config = toml::from_str("[diff]\nscrolloff = 5").unwrap();
        assert_eq!(with_scrolloff.diff.scrolloff, 5);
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
    fn a_broken_file_with_translation_settings_does_not_quote_the_key() {
        for text in [
            "[translate]\nto = \"French\"\nkey = \"FAKE-KEY",
            "[translate]\nto = \"French\"\nkeey = \"FAKE-KEY\"",
        ] {
            let why = super::parse(text, |_| false).unwrap_err();
            assert!(why.contains("line 3") && !why.contains("FAKE-KEY"), "{why}");
        }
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

    #[test]
    fn pdf_and_html_open_in_the_reader_unless_set_to_the_browser() {
        let default: Config = toml::from_str("").unwrap();
        assert_eq!(default.reader.viewer(Page::Pdf), Viewer::Reader);
        assert_eq!(default.reader.viewer(Page::Html), Viewer::Reader);
        let config: Config = toml::from_str("[reader]\npdf = \"browser\"").unwrap();
        assert_eq!(config.reader.viewer(Page::Pdf), Viewer::Browser);
        assert_eq!(config.reader.viewer(Page::Html), Viewer::Reader);
        let config = parse("[extensions.reader]\nhtml = \"browser\"", |id| {
            id == "reader"
        })
        .unwrap();
        assert_eq!(config.reader.viewer(Page::Html), Viewer::Browser);
    }

    #[test]
    fn a_viewer_other_than_reader_or_browser_is_reported() {
        let why = parse("[reader]\npdf = \"chrome\"", |_| false).unwrap_err();
        assert!(why.contains("reader") && why.contains("browser"), "{why}");
    }

    #[test]
    fn pages_are_told_apart_by_extension_in_any_case() {
        for (name, page) in [
            ("a.pdf", Some(Page::Pdf)),
            ("A.PDF", Some(Page::Pdf)),
            ("a.html", Some(Page::Html)),
            ("a.HTM", Some(Page::Html)),
            ("a.xhtml", Some(Page::Html)),
            ("a.xht", Some(Page::Html)),
            ("a.md", None),
            ("pdf", None),
            ("a.pdf.txt", None),
        ] {
            assert_eq!(Page::of(Path::new(name)), page, "{name}");
        }
    }
}
