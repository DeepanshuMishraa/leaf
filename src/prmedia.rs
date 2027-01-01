//! Pictures in a pull request's description, drawn the way the reader draws
//! figures: straight onto the screen with the Kitty graphics protocol. Images
//! show as they are; a video shows its first frame (taken with ffmpeg when
//! it's installed) under a play button, and a click opens it. A terminal
//! without Kitty graphics keeps a one-line placeholder for each.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use image::{GenericImageView, Rgba, RgbaImage};
use ratatui::layout::Rect;
use ratatui_image::picker::{Picker, ProtocolType};
use regex::{Captures, Regex};
use resvg::{tiny_skia, usvg};

use crate::forgenet::SYSTEM_TLS;
use crate::github::Forge;
use crate::gitlab::Uploads;
use crate::kitty::{self, Kitty};
use crate::mermaid::{Diagram, Diagrams};
use crate::render::Figure;
use crate::video::{self, PlayFailed, Playback};

const USER_AGENT: &str = "Mozilla/5.0 (leaf reader)";
/// An image larger than this is left as a placeholder rather than held in memory.
pub(crate) const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// How long a picture may take to arrive, so a server that stalls gives a
/// failed picture and not one that loads forever.
pub(crate) const FILE_TIMEOUT: Duration = Duration::from_secs(60);
const UNPLAYABLE: &str = "The video couldn't be played: it didn't load, or ffmpeg can't read it. Click it to try again, or press o to open the pull request in the browser.";
/// Frames kept of one GIF; the rest are left out of the loop.
const MAX_GIF_FRAMES: usize = 600;
/// Bytes of decoded frames kept of one GIF.
const MAX_GIF_BYTES: usize = 192 * 1024 * 1024;
/// Bytes of decoded GIF frames one gallery holds at once, across all its GIFs.
const GALLERY_GIF_BYTES: usize = 512 * 1024 * 1024;
/// How often the screen is drawn while a video starts or plays.
const VIDEO_REDRAW: Duration = Duration::from_millis(30);
/// How long the signed upload links in a rendered body are trusted; GitHub's
/// last about five minutes.
pub const SIGNED_LINKS_LAST: Duration = Duration::from_secs(4 * 60);
/// A GIF frame asking for less than this shows for `GIF_DEFAULT_DELAY`, as browsers do.
const GIF_MIN_DELAY: Duration = Duration::from_millis(20);
const GIF_DEFAULT_DELAY: Duration = Duration::from_millis(100);
/// How long the loading ring takes per step, of `RING_STEPS` a turn.
const RING_STEP: Duration = Duration::from_millis(80);
const RING_STEPS: u64 = 12;
/// An SVG's longer side is drawn at most this many pixels.
pub(crate) const MAX_SVG_SIDE: f32 = 4096.0;
/// The card a video gets when no frame of it can be taken.
const CARD: (u32, u32) = (640, 360);

static IMG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<img\b[^>]*>").expect("pattern is valid"));
static VIDEO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<video\b[^>]*>(?:.*?</video>)?").expect("pattern is valid"));
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(src|alt|width|height)\s*=\s*["']([^"']*)["']"#).expect("pattern is valid")
});
/// A link on a line of its own to an upload or a video file: GitHub shows these as players.
/// An upload's id: the UUID in both its github.com link and its signed link.
static UPLOAD_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("pattern is valid")
});
/// A signed link to an upload in a private repository, as the rendered body has it.
static SIGNED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https://private-user-images\.githubusercontent\.com/[^"'\s<>()]+"#)
        .expect("pattern is valid")
});
static BARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^[ \t]*(https://github\.com/user-attachments/assets/[A-Za-z0-9-]+|https?://\S+\.(?:mp4|mov|webm))[ \t]*$",
    )
    .expect("pattern is valid")
});

/// A description ready for layout: every image and video is a markdown image.
pub struct Prepared {
    pub markdown: String,
    /// Sizes the HTML gave (`width`, `height`), so space is held before the pixels arrive.
    pub hints: HashMap<String, (u32, u32)>,
    pub videos: HashSet<String>,
}

fn attrs(tag: &str) -> HashMap<String, String> {
    ATTR.captures_iter(tag)
        .map(|c| (c[1].to_ascii_lowercase(), c[2].to_owned()))
        .collect()
}

fn figure(alt: &str, src: &str) -> String {
    let alt: String = alt.chars().filter(|c| !matches!(c, '[' | ']')).collect();
    format!("\n\n![{alt}]({})\n\n", src.replace(' ', "%20"))
}

/// A signed upload link, as a quoted reply copies it, expires within minutes;
/// the upload's own github.com link signs a fresh one each time it's fetched.
fn lasting(signed: &str) -> String {
    match UPLOAD_ID.find(signed) {
        Some(id) => format!("https://github.com/user-attachments/assets/{}", id.as_str()),
        None => signed.to_owned(),
    }
}

fn has_media(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<img") || lower.contains("<video") || text.contains("![")
}

fn table_cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    row.split('|').map(|cell| cell.trim().to_owned()).collect()
}

fn is_table_rule(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('|')
        && line.contains('-')
        && line.chars().all(|c| matches!(c, '|' | ':' | '-' | ' '))
}

/// Pictures can't sit in a table's cells, so rows that hold them come out of
/// the table: each picture stacks under its column's heading ("Before",
/// "After"). Rows of plain text stay a table.
fn untable(body: &str) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let is_row = |line: &str| line.trim_start().starts_with('|');
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if !(is_row(lines[at]) && lines.get(at + 1).is_some_and(|l| is_table_rule(l))) {
            out.push(lines[at].to_owned());
            at += 1;
            continue;
        }
        let mut end = at + 2;
        while end < lines.len() && is_row(lines[end]) {
            end += 1;
        }
        let (media, text): (Vec<&str>, Vec<&str>) =
            lines[at + 2..end].iter().partition(|row| has_media(row));
        if media.is_empty() {
            out.extend(lines[at..end].iter().map(|l| (*l).to_owned()));
        } else {
            if !text.is_empty() {
                out.push(lines[at].to_owned());
                out.push(lines[at + 1].to_owned());
                out.extend(text.iter().map(|l| (*l).to_owned()));
            }
            let headings = table_cells(lines[at]);
            for row in media {
                for (column, cell) in table_cells(row).into_iter().enumerate() {
                    if cell.is_empty() {
                        continue;
                    }
                    if let Some(heading) = headings.get(column).filter(|h| !h.is_empty()) {
                        out.push(format!("\n**{heading}**\n"));
                    }
                    out.push(format!("\n{cell}\n"));
                }
            }
        }
        at = end;
    }
    out.join("\n")
}

pub fn prepare(body: &str) -> Prepared {
    let mut hints = HashMap::new();
    let mut videos = HashSet::new();
    let body = untable(body);
    // In tags, Markdown images and plain links alike.
    let body = SIGNED.replace_all(&body, |c: &Captures| lasting(&c[0]));
    let text = VIDEO.replace_all(&body, |c: &Captures| {
        let found = attrs(&c[0]);
        match found.get("src").cloned() {
            Some(src) => {
                videos.insert(src.clone());
                figure("video", &src)
            }
            None => String::new(),
        }
    });
    let text = IMG.replace_all(&text, |c: &Captures| {
        let found = attrs(&c[0]);
        let Some(src) = found.get("src").cloned() else {
            return String::new();
        };
        let size = |key: &str| found.get(key).and_then(|v| v.trim().parse::<u32>().ok());
        if let (Some(w), Some(h)) = (size("width"), size("height"))
            && w > 0
            && h > 0
        {
            hints.insert(src.clone(), (w, h));
        }
        figure(found.get("alt").map_or("image", String::as_str), &src)
    });
    let text = BARE.replace_all(&text, |c: &Captures| figure("attachment", &c[1]));
    Prepared {
        markdown: text.into_owned(),
        hints,
        videos,
    }
}

/// What a link turned out to be, ready to draw.
enum Slot {
    Loading,
    Image(RgbaImage),
    /// A GIF with more than one frame, which plays on its own and loops.
    Animation(Animation),
    /// A frame of the video under a play button, or a card with one.
    Video(RgbaImage),
    Failed,
}

/// A video started in place: its link being signed, then playing.
enum Play {
    Signing {
        rx: Receiver<String>,
        size: (u32, u32),
    },
    Running(Playback),
}

/// An animated GIF's frames and how long each shows.
struct Animation {
    frames: Vec<(RgbaImage, Duration)>,
    length: Duration,
    /// The frames' bytes, taken from the gallery's GIF budget until dropped.
    _held: Held,
}

/// Bytes taken from a shared budget, given back when dropped.
struct Held {
    bytes: usize,
    budget: Arc<AtomicUsize>,
}

impl Held {
    fn none(budget: &Arc<AtomicUsize>) -> Self {
        Held {
            bytes: 0,
            budget: budget.clone(),
        }
    }

    /// Takes `bytes` more when the budget has them.
    fn take(&mut self, bytes: usize) -> bool {
        let taken = self
            .budget
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                left.checked_sub(bytes)
            })
            .is_ok();
        if taken {
            self.bytes += bytes;
        }
        taken
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.budget.fetch_add(self.bytes, Ordering::AcqRel);
    }
}

impl Animation {
    /// `None` unless there are at least two frames to play.
    fn new(frames: Vec<(RgbaImage, Duration)>, held: Held) -> Option<Self> {
        if frames.len() < 2 {
            return None;
        }
        let length = frames.iter().map(|(_, delay)| *delay).sum();
        Some(Animation {
            frames,
            length,
            _held: held,
        })
    }

    /// The frame showing `elapsed` into the loop, its index, and how long it shows on.
    fn at(&self, elapsed: Duration) -> (usize, &RgbaImage, Duration) {
        let mut into = elapsed.as_millis() % self.length.as_millis().max(1);
        for (index, (frame, delay)) in self.frames.iter().enumerate() {
            if into < delay.as_millis() {
                let left = Duration::from_millis((delay.as_millis() - into) as u64);
                return (index, frame, left);
            }
            into -= delay.as_millis();
        }
        (0, &self.frames[0].0, self.frames[0].1)
    }

    fn first(&self) -> &RgbaImage {
        &self.frames[0].0
    }
}

/// What's known of one figure, for what to show in its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Loading,
    Image,
    Video,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Upload {
    href: String,
    cols: u16,
    from: u16,
    to: u16,
    /// What is drawn: 0 for a still picture, else a video frame, a GIF frame
    /// or a step of the loading ring.
    frame: Frame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Frame {
    Still,
    Video(u64),
    Gif(usize),
    /// The poster under a loading ring, at this step of its turn.
    Buffering(u64),
}

/// Whether a page's pictures may be kept in leaf's cache on disk, and read
/// back from it. GitLab's stay in memory, as nothing from GitLab is written
/// to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cache {
    Disk,
    Memory,
}

impl Cache {
    pub fn of(forge: Forge) -> Self {
        match forge {
            Forge::GitLab => Cache::Memory,
            Forge::GitHub | Forge::Forgejo => Cache::Disk,
        }
    }
}

/// Where a file of the cache is, by name.
type Place = Arc<dyn Fn(&str) -> Option<std::path::PathBuf> + Send + Sync>;

/// Reads one of a GitLab project's uploads, signed in.
type ReadUpload = Arc<dyn Fn(&Uploads, &str) -> Option<Vec<u8>> + Send + Sync>;

/// The description's media, and what of it the terminal holds.
pub struct Gallery {
    /// Mermaid diagrams drawn for the page's bodies, on a thread of their own.
    diagrams: Diagrams,
    /// What a fetch started now may keep on disk: set to the page drawn.
    cache: Cache,
    cache_path: Place,
    /// The GitLab project that holds the uploads of the page drawn.
    project: Option<Uploads>,
    read_upload: ReadUpload,
    /// `None` when the terminal can't show Kitty graphics, or runs in tmux.
    kitty: Option<Kitty>,
    /// A cell's size in pixels.
    cell: (u16, u16),
    slots: HashMap<String, Slot>,
    hints: HashMap<String, (u32, u32)>,
    videos: HashSet<String>,
    /// Signed links to uploads, by upload id, from the rendered body, and when
    /// they were taken: they expire after `SIGNED_LINKS_LAST`.
    signed: HashMap<String, (String, Instant)>,
    /// The fetch each figure is waiting on; a result from any other is stale.
    requests: HashMap<String, u64>,
    next_request: u64,
    /// Bytes of GIF frames the gallery may still decode, shared by its fetches.
    gif_budget: Arc<AtomicUsize>,
    tx: Sender<(String, u64, Slot)>,
    rx: Receiver<(String, u64, Slot)>,
    uploads: HashMap<Upload, kitty::Image>,
    used: HashSet<Upload>,
    placements: Vec<(kitty::Image, Rect)>,
    /// The video playing in place, and its link.
    playing: Option<(String, Play)>,
    /// When the gallery was made: GIFs and the loading ring run on this clock.
    epoch: Instant,
    /// When something placed last frame changes next (a GIF's frame, the
    /// loading ring's step), so the screen is redrawn then and not sooner.
    next_change: Option<Duration>,
    /// Bumped when media arrives or a video starts or stops, so layouts and labels are redone.
    pub generation: u64,
}

impl Gallery {
    fn new(kitty: bool, cell: (u16, u16)) -> Self {
        let (tx, rx) = mpsc::channel();
        Gallery {
            diagrams: Diagrams::new(crate::mermaid::render),
            cache: Cache::Disk,
            cache_path: Arc::new(crate::pr::cache_file),
            project: None,
            read_upload: Arc::new(Uploads::read),
            kitty: kitty.then(Kitty::default),
            cell,
            slots: HashMap::new(),
            hints: HashMap::new(),
            videos: HashSet::new(),
            signed: HashMap::new(),
            requests: HashMap::new(),
            next_request: 0,
            gif_budget: Arc::new(AtomicUsize::new(GALLERY_GIF_BYTES)),
            tx,
            rx,
            uploads: HashMap::new(),
            used: HashSet::new(),
            placements: Vec::new(),
            playing: None,
            epoch: Instant::now(),
            next_change: None,
            generation: 0,
        }
    }

    /// Sets where the pictures of the page about to be drawn may be kept, and
    /// which uploads are its own. A picture that another page couldn't load is
    /// fetched again when this page has a better way to it.
    pub(crate) fn draw_for(&mut self, forge: Forge, uploads: Option<&Uploads>) {
        self.cache = Cache::of(forge);
        if self.project.as_ref() == uploads {
            return;
        }
        let before = std::mem::replace(&mut self.project, uploads.cloned());
        let Some(uploads) = uploads else { return };
        let trusted = |href: &str| before.as_ref().is_some_and(|b| b.needs_system_tls(href));
        self.refetch(|href| {
            uploads.holds(href) || (uploads.needs_system_tls(href) && !trusted(href))
        });
    }

    /// Forgets the pictures that failed or are still loading, of those that
    /// `better` picks, so they are fetched again when they're next drawn. The
    /// result of a fetch under way is dropped when it lands.
    fn refetch(&mut self, better: impl Fn(&str) -> bool) {
        let requests = &mut self.requests;
        let before = self.slots.len();
        self.slots.retain(|href, slot| {
            let stale = matches!(slot, Slot::Failed | Slot::Loading) && better(href);
            if stale {
                requests.remove(href);
            }
            !stale
        });
        if self.slots.len() != before {
            self.generation += 1;
        }
    }

    #[cfg(test)]
    pub fn cache(&self) -> Cache {
        self.cache
    }

    #[cfg(test)]
    pub(crate) fn project(&self) -> Option<&Uploads> {
        self.project.as_ref()
    }

    /// Plays a video in its figure, `width` pixels across.
    /// The loading ring shows at once, while the link is signed and the
    /// first frame arrives; signing goes over the network, so it's done aside.
    pub fn play(&mut self, href: &str, width: u32) -> Result<(), PlayFailed> {
        let native = match self.slots.get(href) {
            Some(Slot::Video(poster)) => poster.dimensions(),
            _ => CARD,
        };
        self.stop();
        // Known now, so the caller can open the browser instead.
        if !video::has_ffmpeg() {
            return Err(PlayFailed::NoFfmpeg);
        }
        let size = video::decode_size(native, width);
        let play = match self.presigned(href) {
            Some(source) => Play::Running(Playback::start(&source, size)?),
            None => {
                let (tx, rx) = mpsc::channel();
                let href = href.to_owned();
                std::thread::spawn(move || {
                    let _ = tx.send(signed(&href));
                });
                Play::Signing { rx, size }
            }
        };
        self.playing = Some((href.to_owned(), play));
        self.generation += 1;
        Ok(())
    }

    /// Stops the video playing, leaving its poster.
    pub fn stop(&mut self) {
        if self.playing.take().is_some() {
            self.generation += 1;
        }
    }

    pub fn is_playing(&self, href: &str) -> bool {
        self.playing.as_ref().is_some_and(|(at, _)| at == href)
    }

    pub fn any_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// How soon the screen should be drawn again for what's moving on it: a
    /// playing video's next frame, a GIF's next frame, or the loading ring's
    /// next step. `None` when nothing on screen moves.
    pub fn next_redraw(&self) -> Option<Duration> {
        // A video starting or playing is polled often, for its link and its frames.
        let video = self.playing.is_some().then_some(VIDEO_REDRAW);
        match (video, self.next_change) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Whether the video at `href` was started and has no frame to show yet.
    pub fn is_buffering(&self, href: &str) -> bool {
        match &self.playing {
            Some((at, play)) if at == href => match play {
                Play::Signing { .. } => true,
                Play::Running(playback) => playback.current().is_none(),
            },
            _ => false,
        }
    }

    /// Takes the playing video's newest frame, and stops it when it has
    /// ended. Says why when it ended before showing anything.
    pub fn tick(&mut self) -> Option<String> {
        let Some((_, play)) = &mut self.playing else {
            return None;
        };
        if let Play::Signing { rx, size } = play {
            let source = match rx.try_recv() {
                Ok(source) => source,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.stop();
                    return Some(UNPLAYABLE.to_owned());
                }
            };
            match Playback::start(&source, *size) {
                Ok(playback) => *play = Play::Running(playback),
                Err(e) => {
                    self.stop();
                    return Some(e.to_string());
                }
            }
        }
        let Play::Running(playback) = play else {
            return None;
        };
        // The first frame turns the loading ring into the video, and its label too.
        if playback.poll() && playback.frame == 1 {
            self.generation += 1;
        }
        if !playback.ended() {
            return None;
        }
        let never_played = playback.frame == 0;
        self.stop();
        never_played.then(|| UNPLAYABLE.to_owned())
    }

    /// Asks the terminal what it can draw. Call it once the terminal is in raw mode.
    pub fn detect() -> Self {
        let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
        let kitty = picker.protocol_type() == ProtocolType::Kitty && !picker.tmux_detected();
        let font = picker.font_size();
        Gallery::new(kitty, (font.width.max(1), font.height.max(1)))
    }

    /// A gallery that draws nothing, for a terminal not asked yet.
    pub fn plain() -> Self {
        Gallery::new(false, (8, 16))
    }

    /// A gallery that draws, as a terminal with Kitty graphics has it.
    #[cfg(test)]
    pub fn drawing() -> Self {
        Gallery::new(true, (8, 16))
    }

    /// Whether images are drawn; without Kitty graphics they're placeholders.
    pub fn shows_media(&self) -> bool {
        self.kitty.is_some()
    }

    pub fn cell(&self) -> (u16, u16) {
        self.cell
    }

    /// Takes the cell size from the window's pixel size, which follows the
    /// pane: the size asked for at startup can be a placeholder a split
    /// answers before its window lays it out. `true` when the size changed,
    /// so figures are laid out and drawn again.
    pub fn observe(&mut self, window: &crossterm::terminal::WindowSize) -> bool {
        let cell = window
            .width
            .checked_div(window.columns)
            .zip(window.height.checked_div(window.rows))
            .filter(|(width, height)| *width > 0 && *height > 0);
        match cell {
            Some(cell) if cell != self.cell => {
                self.cell = cell;
                true
            }
            // A terminal that reports no pixel size keeps the size it answered.
            Some(_) | None => false,
        }
    }

    pub fn learn(&mut self, prepared: &Prepared) {
        self.hints
            .extend(prepared.hints.iter().map(|(k, v)| (k.clone(), *v)));
        self.videos.extend(prepared.videos.iter().cloned());
    }

    /// The size to hold for a figure: what the HTML asked for, else the pixels' own.
    pub fn size(&self, href: &str) -> Option<(u32, u32)> {
        if let Some(size) = self.hints.get(href) {
            return Some(*size);
        }
        match self.slots.get(href)? {
            Slot::Image(pixels) | Slot::Video(pixels) => Some(pixels.dimensions()),
            Slot::Animation(animation) => Some(animation.first().dimensions()),
            Slot::Loading | Slot::Failed => None,
        }
    }

    pub fn shown(&self, href: &str) -> Shown {
        match self.slots.get(href) {
            None | Some(Slot::Loading) => Shown::Loading,
            Some(Slot::Image(_) | Slot::Animation(_)) => Shown::Image,
            Some(Slot::Video(_)) => Shown::Video,
            Some(Slot::Failed) => Shown::Failed,
        }
    }

    pub fn is_video(&self, href: &str) -> bool {
        self.videos.contains(href) || self.shown(href) == Shown::Video
    }

    /// Takes the rendered body's signed links. An upload that failed, or is
    /// still loading on an older link, is fetched again with the new one (the
    /// older fetch's result is dropped), so a reload recovers expired links.
    pub fn sign(&mut self, links: &HashMap<String, String>) {
        let now = Instant::now();
        let mut changed = Vec::new();
        for (id, link) in links {
            if self.signed.get(id).is_some_and(|(known, _)| known == link) {
                continue;
            }
            self.signed.insert(id.clone(), (link.clone(), now));
            changed.push(id.clone());
        }
        if changed.is_empty() {
            return;
        }
        self.refetch(|href| changed.iter().any(|id| href.contains(id.as_str())));
        self.generation += 1;
    }

    /// The rendered body's signed link for a github.com upload, while it's fresh.
    fn presigned(&self, href: &str) -> Option<String> {
        if !href.starts_with("https://github.com/") {
            return None;
        }
        let id = UPLOAD_ID.find(href)?;
        self.signed
            .get(id.as_str())
            .filter(|(_, at)| at.elapsed() < SIGNED_LINKS_LAST)
            .map(|(link, _)| link.clone())
    }

    /// Asks for the Mermaid diagrams of `sources` not drawn yet, keeping those
    /// drawn for the rest of the page. A runtime takes a moment to start, so
    /// they arrive on the gallery's thread and raise its generation.
    pub fn ask_diagrams(&mut self, sources: &[String]) {
        if self.kitty.is_some() {
            self.diagrams.ask(sources);
        }
    }

    /// The drawing of `source`, once it's drawn and if it could be.
    pub fn diagram(&self, source: &str) -> Option<&Diagram> {
        self.diagrams.get(source)
    }

    /// Swaps in the worker that draws diagrams, as a test does in place of a
    /// JavaScript runtime.
    #[cfg(test)]
    pub(crate) fn sketch(&mut self, draw: crate::mermaid::Draw) {
        self.diagrams = Diagrams::new(draw);
    }

    /// Whether a diagram is being drawn now.
    #[cfg(test)]
    pub(crate) fn drawing_diagrams(&self) -> bool {
        self.diagrams.is_drawing()
    }

    /// Takes pixels drawn here rather than fetched, such as a diagram, to show
    /// as `href`. Whatever was shown as `href` before is dropped.
    pub fn hold(&mut self, href: &str, pixels: RgbaImage) {
        if self.kitty.is_none() {
            return;
        }
        self.release(href);
        self.slots.insert(href.to_owned(), Slot::Image(pixels));
    }

    /// Lets go of what `href` shows: its pixels, and its uploads to the terminal.
    pub fn release(&mut self, href: &str) {
        let Some(kitty) = &mut self.kitty else { return };
        self.uploads.retain(|key, image| {
            let stale = key.href == href;
            if stale {
                kitty.free(*image);
            }
            !stale
        });
        self.requests.remove(href);
        self.slots.remove(href);
    }

    /// Starts fetching a figure the first time it's asked for.
    pub fn want(&mut self, href: &str) {
        if self.kitty.is_none() || self.slots.contains_key(href) {
            return;
        }
        self.slots.insert(href.to_owned(), Slot::Loading);
        self.next_request += 1;
        let request = self.next_request;
        self.requests.insert(href.to_owned(), request);
        let (tx, url, video) = (self.tx.clone(), href.to_owned(), self.videos.contains(href));
        let (presigned, budget) = (self.presigned(href), self.gif_budget.clone());
        let (cache, place) = (self.cache, self.cache_path.clone());
        let (project, read_upload) = (self.project.clone(), self.read_upload.clone());
        std::thread::spawn(move || {
            let agent = agent_for(&url, project.as_ref());
            let mut slot = fetch(&agent, &url, presigned, video, &budget, cache, &*place);
            // Signed out, a private project's upload can't be told from a
            // missing one, so it's asked for again with the sign-in.
            if matches!(slot, Slot::Failed)
                && let Some(project) = project
                && let Some(bytes) = read_upload(&project, &url)
            {
                slot = picture(&bytes, &budget).unwrap_or(Slot::Failed);
            }
            let _ = tx.send((url, request, slot));
        });
    }

    /// Takes in media that arrived; `true` when any did. A result from a
    /// fetch that was since replaced is dropped.
    pub fn receive(&mut self) -> bool {
        let mut any = false;
        while let Ok((href, request, slot)) = self.rx.try_recv() {
            if self.requests.get(&href) != Some(&request) {
                continue;
            }
            self.requests.remove(&href);
            self.slots.insert(href, slot);
            any = true;
        }
        any |= self.diagrams.receive();
        if any {
            self.generation += 1;
        }
        any
    }

    /// Whether anything is on its way: a picture being fetched, or a diagram
    /// being drawn.
    pub fn loading(&self) -> bool {
        self.slots.values().any(|s| matches!(s, Slot::Loading)) || self.diagrams.is_drawing()
    }

    /// Starts a frame's placements.
    pub fn begin(&mut self) {
        self.placements.clear();
        self.used.clear();
        self.next_change = None;
    }

    /// Places the part of `figure` that's on screen. `area` is where the body
    /// is drawn, showing its rows from `scroll`.
    pub fn place(&mut self, figure: &Figure, area: Rect, scroll: usize) {
        let Some(kitty) = &mut self.kitty else { return };
        let elapsed = self.epoch.elapsed();
        // A playing video shows its newest frame over the poster, and its
        // poster under a loading ring until the first frame comes.
        let playing = self
            .playing
            .as_ref()
            .filter(|(at, _)| *at == figure.href)
            .map(|(_, play)| match play {
                Play::Running(playback) => {
                    playback.current().map(|pixels| (pixels, playback.frame))
                }
                Play::Signing { .. } => None,
            });
        // The pixels to show, and which frame they are; the loading ring is
        // drawn only when its step isn't uploaded already.
        let (source, frame) = match (playing, self.slots.get(&figure.href)) {
            (Some(Some((pixels, frame))), _) => (pixels, Frame::Video(frame)),
            (Some(None), Some(Slot::Video(poster))) => {
                let ticks = elapsed.as_millis() / RING_STEP.as_millis();
                let into_step = elapsed.as_millis() % RING_STEP.as_millis();
                sooner(
                    &mut self.next_change,
                    RING_STEP.saturating_sub(Duration::from_millis(into_step as u64)),
                );
                (poster, Frame::Buffering(ticks as u64 % RING_STEPS))
            }
            (_, Some(Slot::Animation(animation))) => {
                let (index, pixels, left) = animation.at(elapsed);
                sooner(&mut self.next_change, left);
                (pixels, Frame::Gif(index))
            }
            (_, Some(Slot::Image(pixels) | Slot::Video(pixels))) => (pixels, Frame::Still),
            _ => return,
        };
        let (top, bottom) = (figure.top, figure.top + figure.rows as usize);
        let (first, last) = (scroll, scroll + area.height as usize);
        if bottom <= first || top >= last {
            return;
        }
        let from = (top.max(first) - top) as u16;
        let to = (bottom.min(last) - top) as u16;
        let key = Upload {
            href: figure.href.clone(),
            cols: figure.cols,
            from,
            to,
            frame,
        };
        if !self.uploads.contains_key(&key) {
            let pixels = match frame {
                Frame::Buffering(step) => Cow::Owned(buffering(source, step)),
                Frame::Still | Frame::Video(_) | Frame::Gif(_) => Cow::Borrowed(source),
            };
            let pixels = pixels.as_ref();
            // Only the rows on screen are sent: a placement can't clip an image's top.
            let (w, h) = pixels.dimensions();
            let rows = u32::from(figure.rows.max(1));
            let y0 = h * u32::from(from) / rows;
            let y1 = (h * u32::from(to) / rows).max(y0 + 1).min(h);
            let slice = image::imageops::crop_imm(pixels, 0, y0, w, y1 - y0);
            // Placements never scale up, so the slice is sized to fill its cells first.
            let (cw, ch) = (f32::from(self.cell.0), f32::from(self.cell.1));
            let (box_w, box_h) = (f32::from(figure.cols) * cw, f32::from(to - from) * ch);
            let scale = (box_w / slice.width() as f32).min(box_h / slice.height() as f32);
            let fitted = (
                ((slice.width() as f32 * scale) as u32).max(1),
                ((slice.height() as f32 * scale) as u32).max(1),
            );
            let slice = crate::scale::resize(&slice, fitted);
            let cells = |px: u32, cell: u16, max: u16| {
                (px.div_ceil(u32::from(cell.max(1))) as u16).clamp(1, max)
            };
            let cols = cells(slice.width(), self.cell.0, figure.cols);
            let rows = cells(slice.height(), self.cell.1, to - from);
            let Some(uploaded) = kitty.upload(&slice, cols, rows, 0) else {
                return;
            };
            self.uploads.insert(key.clone(), uploaded);
        }
        let Some(image) = self.uploads.get(&key).copied() else {
            return;
        };
        let x = area.x + figure.x + figure.cols.saturating_sub(image.cols) / 2;
        let visible = to - from;
        let start = area.y + (top + from as usize - scroll) as u16;
        // A figure cut off at the top sits against the bottom of its visible rows.
        let y = if from > 0 {
            start + visible - image.rows.min(visible)
        } else {
            start
        };
        self.placements
            .push((image, Rect::new(x, y, image.cols, image.rows.min(visible))));
        self.used.insert(key);
    }

    /// Frees uploads this frame didn't use, then puts this frame's on screen.
    pub fn flush(&mut self) -> io::Result<()> {
        let Some(kitty) = &mut self.kitty else {
            return Ok(());
        };
        let used = &self.used;
        self.uploads.retain(|key, image| {
            let kept = used.contains(key);
            if !kept {
                kitty.free(*image);
            }
            kept
        });
        kitty.flush(&mut io::stdout(), &self.placements)
    }

    /// Leaves out this frame's images that `panel` would overlap.
    pub fn uncover(&mut self, panel: Rect) {
        self.placements.retain(|(_, rect)| !rect.intersects(panel));
    }

    /// Takes every image off the screen, as before handing the terminal over.
    pub fn clear(&mut self) -> io::Result<()> {
        self.placements.clear();
        self.used.clear();
        self.flush()
    }

    /// The screen was cleared: place everything again on the next flush.
    pub fn reset(&mut self) {
        if let Some(kitty) = &mut self.kitty {
            kitty.reset();
        }
        self.uploads.clear();
    }
}

fn is_video_file(url: &str) -> bool {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    [".mp4", ".mov", ".webm", ".m4v"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

/// FNV-1a, to name a link's file in the cache.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Where a link's picture is kept: an image's own bytes, or a video's poster as PNG.
fn kept(
    url: &str,
    video: bool,
    cache: Cache,
    place: &dyn Fn(&str) -> Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    if cache == Cache::Memory {
        return None;
    }
    let kind = if video { "video" } else { "image" };
    place(&format!("media-{:016x}.{kind}", hash(url)))
}

/// Saves bytes for next time; a cache that can't be written only means fetching again.
fn keep(path: Option<std::path::PathBuf>, bytes: &[u8]) {
    let Some(path) = path else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let partial = path.with_extension(format!("{}.part", std::process::id()));
    if std::fs::write(&partial, bytes).is_ok() && std::fs::rename(&partial, &path).is_err() {
        let _ = std::fs::remove_file(&partial);
    }
}

/// What fetches a link. On the page's own GitLab it trusts the system's
/// certificates, as leaf's other requests there do.
fn agent_for(url: &str, project: Option<&Uploads>) -> ureq::Agent {
    let config = ureq::Agent::config_builder().timeout_global(Some(FILE_TIMEOUT));
    if project.is_some_and(|project| project.needs_system_tls(url)) {
        config.tls_config(SYSTEM_TLS.clone()).build().into()
    } else {
        config.build().into()
    }
}

/// A link's picture: from the cache when it was fetched before, which links
/// to uploads allow, since an upload never changes. `presigned` is the
/// rendered body's signed link for it, when it had one.
fn fetch(
    agent: &ureq::Agent,
    url: &str,
    presigned: Option<String>,
    video: bool,
    budget: &Arc<AtomicUsize>,
    cache: Cache,
    place: &dyn Fn(&str) -> Option<std::path::PathBuf>,
) -> Slot {
    for (is_video, path) in [
        (true, kept(url, true, cache, place)),
        (false, kept(url, false, cache, place)),
    ] {
        let Some(bytes) = path.and_then(|p| std::fs::read(p).ok()) else {
            continue;
        };
        let slot = if is_video {
            decode(&bytes).map(Slot::Video)
        } else {
            picture(&bytes, budget)
        };
        if let Some(slot) = slot {
            return slot;
        }
    }
    if !video
        && !is_video_file(url)
        && let Some(bytes) = repo_file(url)
    {
        return match picture(&bytes, budget) {
            Some(slot) => {
                keep(kept(url, false, cache, place), &bytes);
                slot
            }
            None => Slot::Failed,
        };
    }
    let source = presigned.unwrap_or_else(|| signed(url));
    let slot = download(agent, url, &source, video, budget, cache, place);
    match &slot {
        Slot::Video(pixels) => {
            let mut png = Vec::new();
            if pixels
                .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
                .is_ok()
            {
                keep(kept(url, true, cache, place), &png);
            }
        }
        Slot::Image(_) | Slot::Animation(_) | Slot::Loading | Slot::Failed => {}
    }
    slot
}

/// The GitHub token, from GH_TOKEN, GITHUB_TOKEN or `gh auth token`.
static TOKEN: LazyLock<Option<String>> = LazyLock::new(|| {
    let from_env = ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok());
    let token = from_env.or_else(|| {
        let output = Command::new("gh")
            .args(["auth", "token"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        String::from_utf8(output.stdout).ok()
    })?;
    Some(token.trim().to_owned()).filter(|t| !t.is_empty())
});

/// Whether the GitHub token may go to this link: only to github.com, over
/// HTTPS. The token is not read for any other link.
fn sends_token(url: &str) -> bool {
    url.starts_with("https://github.com/")
}

/// The token for this link. `read` can start `gh`, so it runs only for a link
/// the token may go to.
fn token_for<'a>(url: &str, read: impl FnOnce() -> Option<&'a str>) -> Option<&'a str> {
    sends_token(url).then(read).flatten()
}

/// Uploads to a private repository answer 404 without sign-in. With the
/// GitHub token, github.com redirects to a signed link that works for a few
/// minutes, so that's what is fetched. The token goes only to github.com;
/// any other link, or one that doesn't redirect, is used as it is.
fn signed(url: &str) -> String {
    let Some(token) = token_for(url, || TOKEN.as_deref()) else {
        return url.to_owned();
    };
    let response = ureq::get(url)
        .config()
        .max_redirects(0)
        .timeout_global(Some(FILE_TIMEOUT))
        .build()
        .header("user-agent", USER_AGENT)
        .header("authorization", &format!("Bearer {token}"))
        .call();
    response
        .ok()
        .filter(|r| r.status().is_redirection())
        .and_then(|r| {
            r.headers()
                .get("location")?
                .to_str()
                .ok()
                .map(str::to_owned)
        })
        .filter(|location| location.starts_with("https://"))
        .unwrap_or_else(|| url.to_owned())
}

/// Most ways to split a file link's "ref/path" that are tried.
const MAX_REF_SPLITS: usize = 4;

/// The API requests that may fetch a file committed to a repository, from a
/// link to it (`github.com/o/r/blob|raw/ref/path` or
/// `raw.githubusercontent.com/o/r/ref/path`), shortest ref first: a ref can
/// hold slashes, so where it ends is only known by asking.
fn repo_file_requests(link: &str) -> Vec<String> {
    let Ok(parsed) = url::Url::parse(link) else {
        return Vec::new();
    };
    let Some(segments) = parsed.path_segments() else {
        return Vec::new();
    };
    let segments: Vec<&str> = segments.filter(|s| !s.is_empty()).collect();
    let rest = match (parsed.host_str(), segments.as_slice()) {
        (Some("github.com"), [_, _, "blob" | "raw", rest @ ..]) => rest,
        (Some("raw.githubusercontent.com"), [_, _, rest @ ..]) => rest,
        _ => return Vec::new(),
    };
    let (owner, repo) = (segments[0], segments[1]);
    (1..rest.len())
        .take(MAX_REF_SPLITS)
        .map(|split| {
            let (git_ref, path) = rest.split_at(split);
            format!(
                "https://api.github.com/repos/{owner}/{repo}/contents/{}?ref={}",
                path.join("/"),
                git_ref.join("/")
            )
        })
        .collect()
}

/// A file committed to a repository, read through the API with the GitHub
/// token. A private repository's file links answer 404 to a token on
/// github.com, so this is the only way to them; `None` when it isn't such a
/// link, there's no token, or no request found it.
fn repo_file(link: &str) -> Option<Vec<u8>> {
    let requests = repo_file_requests(link);
    if requests.is_empty() {
        return None;
    }
    let token = TOKEN.as_deref()?;
    requests.into_iter().find_map(|request| {
        ureq::get(&request)
            .config()
            .timeout_global(Some(FILE_TIMEOUT))
            .build()
            .header("user-agent", USER_AGENT)
            .header("accept", "application/vnd.github.raw")
            .header("authorization", &format!("Bearer {token}"))
            .call()
            .ok()?
            .into_body()
            .with_config()
            .limit(MAX_BYTES)
            .read_to_vec()
            .ok()
    })
}

/// The signed links in a pull request's rendered body (`body_html`), by
/// upload id. github.com signs uploads only for a browser session where SAML
/// SSO is enforced, but these links download without any token.
pub fn signed_links(html: &str) -> HashMap<String, String> {
    SIGNED
        .find_iter(html)
        .filter_map(|link| {
            let link = link.as_str().replace("&amp;", "&");
            let id = UPLOAD_ID.find(&link)?.as_str().to_owned();
            Some((id, link))
        })
        .collect()
}

/// Fetches `url` (the link itself, or a signed link to it), keeping an image
/// under `key`, the link as written: a signed link changes every time.
fn download(
    agent: &ureq::Agent,
    key: &str,
    url: &str,
    video: bool,
    budget: &Arc<AtomicUsize>,
    cache: Cache,
    place: &dyn Fn(&str) -> Option<std::path::PathBuf>,
) -> Slot {
    if video || is_video_file(url) {
        return Slot::Video(playable(poster(url)));
    }
    let Ok(response) = agent.get(url).header("user-agent", USER_AGENT).call() else {
        return Slot::Failed;
    };
    let kind = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if kind.starts_with("video/") {
        drop(response);
        return Slot::Video(playable(poster(url)));
    }
    let Ok(bytes) = response
        .into_body()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_vec()
    else {
        return Slot::Failed;
    };
    match picture(&bytes, budget) {
        Some(slot) => {
            keep(kept(key, false, cache, place), &bytes);
            slot
        }
        None => Slot::Failed,
    }
}

/// A picture ready to draw: a GIF with more than one frame plays, any other
/// picture is still.
fn picture(bytes: &[u8], budget: &Arc<AtomicUsize>) -> Option<Slot> {
    if bytes.starts_with(b"GIF8")
        && let Some(animation) = animation(bytes, budget)
    {
        return Some(Slot::Animation(animation));
    }
    decode(bytes).map(Slot::Image)
}

/// A GIF's frames, composed as they show; `None` for one frame, which is
/// drawn as a still picture. Frames come out of the gallery's shared budget
/// and stop at this GIF's own limit; a GIF that gets fewer than two plays
/// as its first frame.
fn animation(bytes: &[u8], budget: &Arc<AtomicUsize>) -> Option<Animation> {
    use image::AnimationDecoder;

    use image::ImageDecoder;

    let mut decoder = image::codecs::gif::GifDecoder::new(io::Cursor::new(bytes)).ok()?;
    // Caps what decoding itself allocates (the canvas a GIF declares can be
    // 65535 × 65535): nothing larger than one GIF's share could be kept anyway.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_GIF_BYTES as u64);
    decoder.set_limits(limits).ok()?;
    let mut frames = Vec::new();
    let mut held = Held::none(budget);
    for frame in decoder.into_frames().take(MAX_GIF_FRAMES) {
        let Ok(frame) = frame else { break };
        let delay = Duration::from(frame.delay());
        let delay = if delay < GIF_MIN_DELAY {
            GIF_DEFAULT_DELAY
        } else {
            delay
        };
        let pixels = frame.into_buffer();
        let size = pixels.as_raw().len();
        if held.bytes + size > MAX_GIF_BYTES || !held.take(size) {
            break;
        }
        frames.push((pixels, delay));
    }
    Animation::new(frames, held)
}

/// A picture's pixels: any format the image crate reads, or an SVG drawn at
/// its own size.
pub(crate) fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    if let Some(image) = oriented(bytes) {
        return Some(image.into_rgba8());
    }
    let tree = svg(bytes)?;
    let size = tree.size();
    draw_svg(&tree, size.width().min(MAX_SVG_SIDE).ceil() as u32)
}

/// An SVG's drawing, or `None` when `bytes` aren't one.
pub(crate) fn svg(bytes: &[u8]) -> Option<usvg::Tree> {
    usvg::Tree::from_data(bytes, &crate::mermaid::svg_options()).ok()
}

/// An SVG drawn `width` pixels wide, larger or smaller than its own size, so
/// it stays sharp at any size. Its longer side is held to `MAX_SVG_SIDE`.
pub(crate) fn draw_svg(tree: &usvg::Tree, width: u32) -> Option<RgbaImage> {
    let size = tree.size();
    let scale =
        (width.max(1) as f32 / size.width()).min(MAX_SVG_SIDE / size.width().max(size.height()));
    let width = (size.width() * scale).ceil() as u32;
    let height = (size.height() * scale).ceil() as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width.max(1), height.max(1))?;
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    RgbaImage::from_raw(pixmap.width(), pixmap.height(), pixmap.take_demultiplied())
}

/// A raster image turned upright: a photo's EXIF orientation is a separate
/// step the decoder leaves to the caller.
pub(crate) fn oriented(bytes: &[u8]) -> Option<image::DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let orientation = decoder.orientation().ok();
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some(image)
}

/// A frame from early in the video, taken with ffmpeg when it's installed.
fn poster(url: &str) -> Option<RgbaImage> {
    let source = video::web_input(url)?;
    ["0.5", "0"].iter().find_map(|at| {
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-ss", at])
            .args(source)
            .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        image::load_from_memory(&output.stdout)
            .ok()
            .map(image::DynamicImage::into_rgba8)
    })
}

/// The frame, or a dark card, with a play button in the middle.
fn playable(frame: Option<RgbaImage>) -> RgbaImage {
    let mut image =
        frame.unwrap_or_else(|| RgbaImage::from_pixel(CARD.0, CARD.1, Rgba([24, 24, 24, 255])));
    let (w, h) = (image.width() as f32, image.height() as f32);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let radius = (w.min(h) / 7.0).max(12.0);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        if dx * dx + dy * dy > radius * radius {
            continue;
        }
        // A triangle pointing right, inside the circle.
        let (tx, ty) = (dx / radius, dy / radius);
        let inside = (-0.3..=0.5).contains(&tx) && ty.abs() <= (0.5 - tx) * 0.72;
        let Rgba([r, g, b, _]) = *pixel;
        *pixel = if inside {
            Rgba([255, 255, 255, 255])
        } else {
            let dim = |c: u8| (u16::from(c) * 2 / 5) as u8;
            Rgba([dim(r), dim(g), dim(b), 255])
        };
    }
    image
}

/// Keeps the sooner of two deadlines.
fn sooner(known: &mut Option<Duration>, after: Duration) {
    *known = Some(known.map_or(after, |known| known.min(after)));
}

/// The poster with a loading ring where its play button was, the ring's
/// bright head at `step` of `RING_STEPS` round.
fn buffering(poster: &RgbaImage, step: u64) -> RgbaImage {
    let mut image = poster.clone();
    let (w, h) = (image.width() as f32, image.height() as f32);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let radius = (w.min(h) / 7.0).max(12.0);
    let head = step as f32 / RING_STEPS as f32 * std::f32::consts::TAU;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        let distance = (dx * dx + dy * dy).sqrt();
        if distance > radius {
            continue;
        }
        // Covers the play button, then draws a ring that fades behind its head.
        let mut shade = Rgba([24, 24, 24, 255]);
        if (0.5..=0.75).contains(&(distance / radius)) {
            let angle = dy.atan2(dx).rem_euclid(std::f32::consts::TAU);
            let behind = (head - angle).rem_euclid(std::f32::consts::TAU);
            let lit = (1.0 - behind / (std::f32::consts::TAU * 0.75)).max(0.0);
            let mix = |c: u8| (f32::from(c) + (255.0 - f32::from(c)) * lit) as u8;
            shade = Rgba([mix(shade[0]), mix(shade[1]), mix(shade[2]), 255]);
        }
        *pixel = shade;
    }
    image
}

/// Opens a link that a pull request's page named, if it's a web link. For a
/// path or another scheme the system could start an app instead.
pub fn open_web(url: &str) -> io::Result<()> {
    if !crate::is_url(url) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it isn't an `http` or `https` link",
        ));
    }
    open(url)
}

/// Opens a link in the browser or the system's player.
pub fn open(url: &str) -> io::Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_media_becomes_markdown_figures_with_their_sizes() {
        let body = "Before\n<img width=\"663\" height=\"200\" alt=\"shot\" src=\"https://x/a.png\" />\n\
            <video src=\"https://x/v.mp4\" controls></video>\n\
            https://github.com/user-attachments/assets/0ae4-be5e\n\
            ![md](https://x/b.png)";
        let prepared = prepare(body);
        assert!(prepared.markdown.contains("![shot](https://x/a.png)"));
        assert!(prepared.markdown.contains("![video](https://x/v.mp4)"));
        assert!(
            prepared
                .markdown
                .contains("![attachment](https://github.com/user-attachments/assets/0ae4-be5e)")
        );
        assert!(prepared.markdown.contains("![md](https://x/b.png)"));
        assert_eq!(prepared.hints.get("https://x/a.png"), Some(&(663, 200)));
        assert!(prepared.videos.contains("https://x/v.mp4"));
    }

    #[test]
    fn a_quoted_signed_upload_link_goes_back_to_the_lasting_one() {
        let id = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let body = format!(
            "> <img alt=\"shot\" width=\"638\" height=\"408\" src=\"https://private-user-images.githubusercontent.com/1/2-{id}.png?jwt=old\">"
        );
        let prepared = prepare(&body);
        let lasting = format!("https://github.com/user-attachments/assets/{id}");
        assert!(
            prepared.markdown.contains(&format!("![shot]({lasting})")),
            "{}",
            prepared.markdown
        );
        assert_eq!(prepared.hints.get(&lasting), Some(&(638, 408)));

        let markdown = format!(
            "> ![shot](https://private-user-images.githubusercontent.com/1/2-{id}.png?jwt=old)"
        );
        assert!(
            prepare(&markdown)
                .markdown
                .contains(&format!("![shot]({lasting})")),
            "{}",
            prepare(&markdown).markdown
        );
    }

    #[test]
    fn pictures_in_a_table_stack_under_their_headings() {
        let body = "| Before | After |\n| --- | --- |\n| <img src=\"https://x/a.png\"> | <img src=\"https://x/b.png\"> |\n| text | more |";
        let prepared = prepare(body);
        let md = &prepared.markdown;
        let (before, a, after, b) = (
            md.find("**Before**").unwrap(),
            md.find("(https://x/a.png)").unwrap(),
            md.find("**After**").unwrap(),
            md.find("(https://x/b.png)").unwrap(),
        );
        assert!(before < a && a < after && after < b, "{md}");
        assert!(
            md.contains("| text | more |"),
            "plain rows stay a table: {md}"
        );
        assert_eq!(
            untable("| a | b |\n|---|---|\n| 1 | 2 |"),
            "| a | b |\n|---|---|\n| 1 | 2 |"
        );
    }

    #[test]
    fn a_link_inside_a_sentence_stays_a_link() {
        let prepared = prepare("See https://github.com/user-attachments/assets/abc for it");
        assert!(!prepared.markdown.contains("!["));
    }

    #[test]
    fn videos_get_a_play_button_even_without_a_frame() {
        let card = playable(None);
        assert_eq!(card.dimensions(), CARD);
        assert_eq!(
            card.get_pixel(CARD.0 / 2, CARD.1 / 2),
            &Rgba([255, 255, 255, 255])
        );
        assert_eq!(card.get_pixel(2, 2), &Rgba([24, 24, 24, 255]));
        assert!(is_video_file("https://x/a.MP4?raw=1"));
        assert!(!is_video_file("https://x/a.png"));
    }

    #[test]
    fn only_github_links_are_signed() {
        assert_eq!(signed("https://x/a.png"), "https://x/a.png");
        assert_eq!(
            signed("http://github.com/user-attachments/assets/a"),
            "http://github.com/user-attachments/assets/a"
        );
    }

    #[test]
    fn repository_file_links_are_read_through_the_api() {
        assert_eq!(
            repo_file_requests("https://github.com/o/r/blob/feat/x/docs/a.gif?raw=true"),
            [
                "https://api.github.com/repos/o/r/contents/x/docs/a.gif?ref=feat",
                "https://api.github.com/repos/o/r/contents/docs/a.gif?ref=feat/x",
                "https://api.github.com/repos/o/r/contents/a.gif?ref=feat/x/docs",
            ]
        );
        assert_eq!(
            repo_file_requests("https://raw.githubusercontent.com/o/r/main/a.png"),
            ["https://api.github.com/repos/o/r/contents/a.png?ref=main"]
        );
        assert_eq!(
            repo_file_requests("https://github.com/o/r/raw/main/a.png"),
            ["https://api.github.com/repos/o/r/contents/a.png?ref=main"]
        );
        assert!(repo_file_requests("https://github.com/user-attachments/assets/abc").is_empty());
        assert!(repo_file_requests("https://example.com/o/r/blob/main/a.png").is_empty());
    }

    #[test]
    fn svgs_are_drawn_at_their_own_size() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#ff0000"/></svg>"##;
        let pixels = decode(svg).expect("an SVG decodes");
        assert_eq!(pixels.dimensions(), (40, 20));
        assert_eq!(pixels.get_pixel(20, 10), &Rgba([255, 0, 0, 255]));
        assert!(decode(b"not a picture").is_none());
    }

    #[test]
    fn a_photo_is_turned_upright_by_its_exif_orientation() {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::RgbImage::from_pixel(40, 20, image::Rgb([9, 9, 9])))
            .expect("a JPEG encodes");
        assert_eq!(decode(&jpeg).map(|p| p.dimensions()), Some((40, 20)));
        // An APP1 segment right after SOI: one IFD entry, Orientation = 6
        // (turned a quarter clockwise), so width and height swap.
        let exif: &[u8] = &[
            b'E', b'x', b'i', b'f', 0, 0, b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0,
            0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0,
        ];
        let length = u16::try_from(exif.len() + 2).expect("short segment");
        let mut rotated = jpeg[..2].to_vec();
        rotated.extend([0xFF, 0xE1]);
        rotated.extend(length.to_be_bytes());
        rotated.extend(exif);
        rotated.extend(&jpeg[2..]);
        assert_eq!(decode(&rotated).map(|p| p.dimensions()), Some((20, 40)));
    }

    #[test]
    fn gifs_with_frames_play_on_their_delays_and_loop() {
        let frame = |c: u8, ms: u32| {
            image::Frame::from_parts(
                RgbaImage::from_pixel(4, 2, Rgba([c, 0, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(ms, 1),
            )
        };
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder
                .encode_frames([frame(255, 100), frame(0, 300)])
                .expect("frames encode");
        }
        let budget = Arc::new(AtomicUsize::new(GALLERY_GIF_BYTES));
        let Some(Slot::Animation(animation)) = picture(&gif, &budget) else {
            panic!("a GIF with two frames animates");
        };
        assert_eq!(animation.length, Duration::from_millis(400));
        let at = |ms| {
            let (index, _, left) = animation.at(Duration::from_millis(ms));
            (index, left.as_millis())
        };
        assert_eq!(at(50), (0, 50));
        assert_eq!(at(150), (1, 250));
        assert_eq!(at(450), (0, 50));
        // Its frames (two of 4×2 RGBA) are held from the budget until it's dropped.
        assert_eq!(budget.load(Ordering::Acquire), GALLERY_GIF_BYTES - 64);
        drop(animation);
        assert_eq!(budget.load(Ordering::Acquire), GALLERY_GIF_BYTES);

        // With the budget spent, a GIF shows its first frame, still.
        let spent = Arc::new(AtomicUsize::new(40));
        assert!(matches!(picture(&gif, &spent), Some(Slot::Image(_))));
        assert_eq!(
            spent.load(Ordering::Acquire),
            40,
            "what it took is given back"
        );

        let mut still = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut still);
            encoder
                .encode_frames([frame(255, 100)])
                .expect("frame encodes");
        }
        assert!(matches!(picture(&still, &budget), Some(Slot::Image(_))));
    }

    #[test]
    fn a_loading_video_covers_its_play_button_with_a_ring() {
        let poster = playable(None);
        let ring = buffering(&poster, 0);
        let (cx, cy) = (CARD.0 / 2, CARD.1 / 2);
        assert_eq!(poster.get_pixel(cx, cy), &Rgba([255, 255, 255, 255]));
        assert_eq!(ring.get_pixel(cx, cy), &Rgba([24, 24, 24, 255]));
        assert_eq!(ring.get_pixel(2, 2), poster.get_pixel(2, 2));
        assert_ne!(buffering(&poster, 3), ring, "the ring turns");
    }

    const ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

    #[test]
    fn rendered_body_links_are_found_by_upload_id() {
        let html = format!(
            r#"<p><a href="https://private-user-images.githubusercontent.com/12/412345678-{ID}.png?jwt=a.b&amp;x=1"><img src="https://private-user-images.githubusercontent.com/12/412345678-{ID}.png?jwt=a.b&amp;x=1" alt="shot"></a> <img src="https://x/other.png"></p>"#
        );
        let links = signed_links(&html);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[ID],
            format!(
                "https://private-user-images.githubusercontent.com/12/412345678-{ID}.png?jwt=a.b&x=1"
            )
        );
    }

    #[test]
    fn uploads_use_the_rendered_body_link_and_failures_are_retried() {
        let upload = format!("https://github.com/user-attachments/assets/{ID}");
        let mut gallery = Gallery::plain();
        assert_eq!(gallery.presigned(&upload), None);
        gallery.slots.insert(upload.clone(), Slot::Failed);
        gallery.slots.insert("https://x/a.png".into(), Slot::Failed);

        let link = format!("https://private-user-images.githubusercontent.com/1/2-{ID}.png?jwt=t");
        gallery.sign(&HashMap::from([(ID.to_owned(), link.clone())]));
        assert_eq!(gallery.presigned(&upload), Some(link.clone()));
        assert_eq!(gallery.presigned(&format!("https://x/{ID}.png")), None);
        // The upload that failed is fetched again; other failures stay.
        assert_eq!(gallery.shown(&upload), Shown::Loading);
        assert!(!gallery.slots.contains_key(&upload));
        assert_eq!(gallery.shown("https://x/a.png"), Shown::Failed);

        // The same links again change nothing.
        let generation = gallery.generation;
        gallery.sign(&HashMap::from([(ID.to_owned(), link.clone())]));
        assert_eq!(gallery.generation, generation);

        // An expired link isn't used; the upload is signed through github.com instead.
        let stale = Instant::now().checked_sub(SIGNED_LINKS_LAST);
        if let Some(stale) = stale {
            gallery.signed.insert(ID.to_owned(), (link, stale));
            assert_eq!(gallery.presigned(&upload), None);
        }
    }

    #[test]
    fn a_fetch_replaced_by_a_new_link_is_dropped_when_it_lands() {
        let upload = format!("https://github.com/user-attachments/assets/{ID}");
        let mut gallery = Gallery::plain();
        // A fetch on the old link is under way.
        gallery.slots.insert(upload.clone(), Slot::Loading);
        gallery.requests.insert(upload.clone(), 1);

        let link = format!("https://private-user-images.githubusercontent.com/1/2-{ID}.png?jwt=t");
        gallery.sign(&HashMap::from([(ID.to_owned(), link)]));
        assert!(
            !gallery.slots.contains_key(&upload),
            "fetched again with the new link"
        );

        // The old fetch then fails; its result is stale and dropped.
        gallery
            .tx
            .send((upload.clone(), 1, Slot::Failed))
            .expect("channel open");
        assert!(!gallery.receive());
        assert_eq!(gallery.shown(&upload), Shown::Loading);

        // The current fetch's result is taken.
        gallery.requests.insert(upload.clone(), 2);
        gallery
            .tx
            .send((upload.clone(), 2, Slot::Image(RgbaImage::new(1, 1))))
            .expect("channel open");
        assert!(gallery.receive());
        assert_eq!(gallery.shown(&upload), Shown::Image);
    }

    #[test]
    fn without_kitty_nothing_is_fetched() {
        let mut gallery = Gallery::plain();
        gallery.want("https://x/a.png");
        assert!(!gallery.loading());
        assert!(!gallery.shows_media());
    }

    #[test]
    fn a_gitlab_pages_pictures_have_no_file_in_the_cache() {
        assert_eq!(Cache::of(Forge::GitLab), Cache::Memory);
        assert_eq!(Cache::of(Forge::GitHub), Cache::Disk);
        assert_eq!(Cache::of(Forge::Forgejo), Cache::Disk);
        for video in [false, true] {
            assert_eq!(
                kept(
                    "https://x/a.png",
                    video,
                    Cache::Memory,
                    &crate::pr::cache_file
                ),
                None
            );
        }
        // Where the cache can't be found there is nothing to compare with.
        if crate::pr::cache_file("x").is_some() {
            assert!(
                kept(
                    "https://x/a.png",
                    false,
                    Cache::Disk,
                    &crate::pr::cache_file
                )
                .is_some()
            );
        }
    }

    /// Serves a small PNG to the next `requests` requests, and gives its link base.
    fn serve_png(requests: usize) -> String {
        let mut png = Vec::new();
        RgbaImage::new(2, 2)
            .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    if io::Read::read(&mut stream, &mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    head.push(byte[0]);
                }
                let _ = io::Write::write_all(
                    &mut stream,
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        png.len()
                    )
                    .as_bytes(),
                );
                let _ = io::Write::write_all(&mut stream, &png);
            }
        });
        base
    }

    /// Fetches `link` for a page of `forge`, with the cache in `folder`.
    fn fetched_for(forge: Forge, link: &str, folder: &std::path::Path) -> Shown {
        let mut gallery = Gallery::drawing();
        let folder = folder.to_owned();
        gallery.cache_path = Arc::new(move |name| Some(folder.join(name)));
        gallery.draw_for(forge, None);
        fetched(&mut gallery, link)
    }

    /// Fetches `link`, and gives what it shows.
    fn fetched(gallery: &mut Gallery, link: &str) -> Shown {
        gallery.want(link);
        let waiting = Instant::now();
        while !gallery.receive() {
            assert!(
                waiting.elapsed() < Duration::from_secs(20),
                "no picture came"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        gallery.shown(link)
    }

    #[test]
    fn a_fetch_keeps_a_file_in_the_cache_only_for_the_page_that_may() {
        let folder = std::env::temp_dir().join(format!(
            "leaf-media-test-{}-{}",
            std::process::id(),
            hash(&format!("{:?}", Instant::now()))
        ));
        let base = serve_png(2);
        let files = || std::fs::read_dir(&folder).map_or(0, Iterator::count);

        let private = fetched_for(Forge::GitLab, &format!("{base}/private.png"), &folder);
        assert_eq!(private, Shown::Image);
        assert_eq!(files(), 0, "a GitLab page's picture was written");

        let public = fetched_for(Forge::GitHub, &format!("{base}/public.png"), &folder);
        assert_eq!(public, Shown::Image);
        assert_eq!(files(), 1, "a GitHub page's picture was not kept");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn an_upload_that_needs_a_sign_in_is_read_with_one() {
        // Nothing listens on port 1, so the link itself gives no picture.
        let uploads = Uploads {
            host: "127.0.0.1:1".into(),
            project: "42".into(),
        };
        let mut png = Vec::new();
        RgbaImage::new(2, 2)
            .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let page = |uploads: Option<&Uploads>| {
            let mut gallery = Gallery::drawing();
            let (png, asked) = (png.clone(), Arc::new(AtomicUsize::new(0)));
            let count = Arc::clone(&asked);
            gallery.read_upload = Arc::new(move |uploads, link| {
                count.fetch_add(1, Ordering::Relaxed);
                assert_eq!(uploads.project, "42");
                link.ends_with("/a.png").then(|| png.clone())
            });
            gallery.draw_for(Forge::GitLab, uploads);
            (gallery, asked)
        };
        let (mut gallery, asked) = page(Some(&uploads));
        assert_eq!(
            fetched(&mut gallery, "https://127.0.0.1:1/a.png"),
            Shown::Image
        );
        assert_eq!(
            fetched(&mut gallery, "https://127.0.0.1:1/b.png"),
            Shown::Failed
        );
        assert_eq!(asked.load(Ordering::Relaxed), 2);

        // A picture that loads signed out is not asked for again.
        let public = format!("{}/public.png", serve_png(1));
        assert_eq!(fetched(&mut gallery, &public), Shown::Image);
        assert_eq!(asked.load(Ordering::Relaxed), 2);

        // Without a project there is nothing to sign in for.
        let (mut gallery, asked) = page(None);
        assert_eq!(
            fetched(&mut gallery, "https://127.0.0.1:1/a.png"),
            Shown::Failed
        );
        assert_eq!(asked.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_picture_that_failed_elsewhere_is_fetched_again_on_its_own_projects_page() {
        let project = |number: &str| Uploads {
            host: "127.0.0.1:1".into(),
            project: number.into(),
        };
        const SECRET: &str = "0123456789abcdef0123456789abcdef";
        let (ours, theirs) = (project("42"), project("43"));
        let upload =
            |name: &str| format!("https://127.0.0.1:1/-/project/42/uploads/{SECRET}/{name}");
        let (failed, loading, loaded) = (upload("a.png"), upload("b.png"), upload("c.png"));
        let elsewhere = "https://img.example.com/a.png";

        let mut gallery = Gallery::drawing();
        gallery.read_upload = Arc::new(|uploads, _| {
            let mut png = Vec::new();
            RgbaImage::new(2, 2)
                .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
                .ok()?;
            (uploads.project == "42").then_some(png)
        });
        gallery.draw_for(Forge::GitLab, Some(&theirs));
        assert_eq!(fetched(&mut gallery, &failed), Shown::Failed);
        gallery.slots.insert(elsewhere.into(), Slot::Failed);
        gallery.slots.insert(loading.clone(), Slot::Loading);
        gallery.requests.insert(loading.clone(), 100);
        gallery.hold(&loaded, RgbaImage::new(1, 1));

        let generation = gallery.generation;
        gallery.draw_for(Forge::GitLab, Some(&ours));
        assert!(
            gallery.generation > generation,
            "the page is laid out again"
        );
        assert!(!gallery.slots.contains_key(&loading));
        assert_eq!(gallery.shown(&loaded), Shown::Image);
        assert_eq!(gallery.shown(elsewhere), Shown::Failed);

        // The fetch from the other page lands late, and is dropped.
        gallery
            .tx
            .send((loading.clone(), 100, Slot::Failed))
            .expect("channel open");
        assert!(!gallery.receive());
        assert_eq!(fetched(&mut gallery, &failed), Shown::Image);

        // Drawing the same page again retries nothing.
        gallery.slots.insert(failed.clone(), Slot::Failed);
        gallery.draw_for(Forge::GitLab, Some(&ours));
        assert_eq!(gallery.shown(&failed), Shown::Failed);
    }

    #[test]
    fn a_picture_that_stalls_is_given_up_on() {
        let uploads = Uploads {
            host: "gitlab.example.com".into(),
            project: "42".into(),
        };
        for link in [
            "https://gitlab.example.com/a.png",
            "https://img.example.com/a.png",
        ] {
            let agent = agent_for(link, Some(&uploads));
            assert_eq!(agent.config().timeouts().global, Some(FILE_TIMEOUT));
        }
    }

    #[test]
    fn no_token_is_read_for_a_link_that_is_not_github() {
        assert!(repo_file_requests("https://gitlab.com/o/r/-/raw/main/a.png").is_empty());
        for url in [
            "https://gitlab.com/o/r/uploads/a/b.png",
            "http://github.com/user-attachments/assets/a",
        ] {
            let token = token_for(url, || panic!("read the token for {url}"));
            assert_eq!(token, None);
        }
        let upload = "https://github.com/user-attachments/assets/a";
        assert_eq!(token_for(upload, || Some("fixture")), Some("fixture"));
    }

    /// Answers every request with a stream description whose media comes over
    /// UDP to `port`, and gives the link to it.
    fn serve_udp_description(port: u16) -> String {
        let body = format!(
            "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=x\nc=IN IP4 127.0.0.1\nt=0 0\n\
             m=video {port} RTP/AVP 96\na=rtpmap:96 H264/90000\n"
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}/v.mp4", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = io::Read::read(&mut stream, &mut [0; 4096]);
                let _ = io::Write::write_all(
                    &mut stream,
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/sdp\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        link
    }

    /// Whether the port `probe` is connected to is closed: the system refuses
    /// what is sent there. Binding the port to find out would open it, and on
    /// macOS a program another test starts at that moment can keep it open.
    /// A refusal can get lost, so only a second without one means open.
    fn udp_port_is_closed(probe: &std::net::UdpSocket) -> bool {
        probe
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        (0..10).any(|_| {
            let answer = probe.send(&[0]).and_then(|_| probe.recv(&mut [0]));
            // Windows reports a refusal as a reset.
            answer.is_err_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset
                )
            })
        })
    }

    #[test]
    fn a_poster_is_taken_only_from_a_web_link() {
        if !video::has_ffmpeg() {
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("tcp://{}", listener.local_addr().unwrap());
        let (tx, connections) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
                let _ = tx.send(());
            }
        });
        assert!(poster(&link).is_none());
        assert!(
            connections
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "ffmpeg connected to {link}"
        );
    }

    #[test]
    fn a_web_video_cannot_lead_ffmpeg_to_another_protocol() {
        if !video::has_ffmpeg() {
            return;
        }
        // Another test's child program can hold a copy of `free` and keep the
        // port open, so look until a port is closed.
        let (probe, port) = loop {
            let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let address = free.local_addr().unwrap();
            probe.connect(address).unwrap();
            drop(free);
            if udp_port_is_closed(&probe) {
                break (probe, address.port());
            }
        };
        let link = serve_udp_description(port);
        let taking = std::thread::spawn(move || poster(&link));
        while !taking.is_finished() {
            assert!(udp_port_is_closed(&probe), "ffmpeg opened UDP port {port}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(taking.join().unwrap().is_none());
    }

    /// Serves the files in `folder` by name, and gives the link to it.
    fn serve_folder(folder: std::path::PathBuf) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0; 4096];
                let read = io::Read::read(&mut stream, &mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let name = request.split(' ').nth(1).unwrap_or_default();
                let body = std::fs::read(folder.join(name.trim_start_matches('/')));
                let body = body.unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = io::Write::write_all(&mut stream, head.as_bytes());
                let _ = io::Write::write_all(&mut stream, &body);
            }
        });
        base
    }

    #[test]
    fn an_encrypted_web_playlist_still_gives_a_poster() {
        if !video::has_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("v.key"), b"0123456789abcdef").unwrap();
        std::fs::write(dir.path().join("key-info"), "v.key\nv.key\n").unwrap();
        let made = Command::new("ffmpeg")
            .current_dir(dir.path())
            .args(["-v", "error", "-f", "lavfi", "-i", "color=red:s=64x48:d=1"])
            .args(["-c:v", "mpeg2video", "-f", "hls"])
            .args(["-hls_key_info_file", "key-info", "v.m3u8"])
            .output()
            .unwrap();
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let playlist = std::fs::read_to_string(dir.path().join("v.m3u8")).unwrap();
        assert!(playlist.contains("METHOD=AES-128"), "{playlist}");

        let base = serve_folder(dir.path().to_owned());
        let frame = poster(&format!("{base}/v.m3u8")).expect("a frame");
        assert_eq!(frame.dimensions(), (64, 48));
    }

    /// Runs itself again with a stand-in for the system's opener first on
    /// PATH, which writes down each link it's given and opens nothing.
    #[cfg(unix)]
    #[test]
    fn a_page_opens_web_links_and_the_reader_every_link_it_follows() {
        use std::os::unix::fs::PermissionsExt;

        let followed = ["HTTP://x.test/a", "https://x.test/b", "mailto:me@x.test"];
        let web = ["HTTPS://x.test/c", "http://x.test/d"];
        if std::env::var_os("LEAF_TEST_OPENED").is_some() {
            for link in followed {
                let target = crate::render::Link::Url(link.into());
                let Ok(crate::follow::Follow::Web(url)) = crate::follow::resolve(&target, None)
                else {
                    panic!("the reader doesn't follow {link}");
                };
                open(&url).expect(link);
            }
            for link in web {
                open_web(link).expect(link);
            }
            for link in [
                "mailto:me@x.test",
                "file:///nonexistent-leaf-test",
                "/nonexistent-leaf-test",
                "nonexistent-leaf-test",
                "",
            ] {
                let error = open_web(link).expect_err(link);
                assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{link}");
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let opened = dir.path().join("opened");
        for name in ["open", "xdg-open"] {
            let opener = dir.path().join(name);
            let script = "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$LEAF_TEST_OPENED\"\n";
            std::fs::write(&opener, script).unwrap();
            std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "prmedia::tests::a_page_opens_web_links_and_the_reader_every_link_it_follows",
            ])
            .env("PATH", dir.path())
            .env("LEAF_TEST_OPENED", &opened)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && report.contains("1 passed"),
            "{report}"
        );

        let mut expected: Vec<&str> = followed.into_iter().chain(web).collect();
        expected.sort_unstable();
        let waiting = Instant::now();
        loop {
            // `open` doesn't wait for the opener, so its writing may come later.
            let text = std::fs::read_to_string(&opened).unwrap_or_default();
            let mut links: Vec<&str> = text.lines().collect();
            links.sort_unstable();
            if links == expected {
                break;
            }
            assert!(waiting.elapsed() < Duration::from_secs(20), "{links:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
