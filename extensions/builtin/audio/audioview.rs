//! The audio player: a track playing in the terminal (`leaf play
//! song.mp3`). From the top, the title, a live spectrum with its reflection,
//! the caption being spoken with its word marked (macOS), the whole track's
//! waveform as the seek bar, and the controls. The library of saved tracks
//! (`audiolibrary`) opens in a sidebar beside it. It draws in the terminal
//! theme's accent colors and follows the theme as it changes.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEvent, KeyEventKind, MouseButton,
    MouseEvent, MouseEventKind,
};
use crossterm::execute;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::aloud::SPEEDS;
use crate::audio::{Info, clock};
use crate::audiokeys::{AudioAction, AudioLibraryAction};
use crate::audiolibrary::{Ink, Library};
use crate::captions::{Captions, Now, Status};
use crate::keymap::{Action, Keymap};
use crate::look::Look;
use crate::mono::Rgb;
use crate::online::{self, Found, Kept, Request, Saving};
use crate::player::{Player, PlayerFailed};
use crate::scheme::Colors;
use crate::spectrum::{self, Spectrum};
use crate::stream::Stream;
use crate::theme::mix;
use crate::waveform::Waveform;
use crate::windowtitle::window_title;

/// The widest the player gets; wider terminals center it.
const WIDEST: u16 = 96;
/// Partial blocks, an eighth of a cell apart.
const EIGHTHS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
/// Frames a second while something moves.
const FRAME: Duration = Duration::from_millis(33);
const STEP: f64 = 5.0;
const FAR: f64 = 30.0;

/// What to play.
pub enum Source {
    File(PathBuf),
    Web(Request),
}

/// Plays `source` until the person quits.
pub fn run(
    source: Source,
    keys: Keymap<AudioAction>,
    library_keys: Keymap<AudioLibraryAction>,
) -> Result<(), PlayerFailed> {
    // A file opens before the screen does, so one that won't play says so
    // plainly on the command line.
    let opened = match &source {
        Source::File(path) => Some(Player::open_file(path)?),
        Source::Web(request) => {
            online::ready(request)?;
            None
        }
    };
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture);
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let mut look = Look::detect();
    let _ = execute!(io::stdout(), EnableMouseCapture);
    let result = (|| {
        let (player, title, artist, file, saving) = match (source, opened) {
            (Source::File(path), Some(player)) => {
                // A track saved from the web has no tags, but its details are kept.
                if let Some(meta) = online::kept_meta(&path) {
                    let artist = meta.artist.unwrap_or_default();
                    (player, meta.title, artist, Some(path), None)
                } else {
                    let title = player.info().title.clone().unwrap_or_else(|| {
                        path.file_stem()
                            .map_or_else(|| "audio".into(), |s| s.to_string_lossy().into_owned())
                    });
                    let artist = [player.info().artist.clone(), player.info().album.clone()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("  ·  ");
                    (player, title, artist, Some(path), None)
                }
            }
            (Source::Web(request), _) => {
                let Some(found) = find(&request, &keys, &mut look, &mut terminal)? else {
                    return Ok(());
                };
                match found {
                    Found::Saved { path, meta } => {
                        let player = Player::open_file(&path)?;
                        let artist = meta.artist.unwrap_or_default();
                        (player, meta.title, artist, Some(path), None)
                    }
                    Found::Streaming {
                        meta,
                        url,
                        rate,
                        saving,
                    } => {
                        let info = Info {
                            rate,
                            duration: meta.duration,
                            title: Some(meta.title.clone()),
                            artist: meta.artist.clone(),
                            album: None,
                        };
                        let stream = Stream::new(url, info, saving.saved.clone());
                        let player = Player::open(Box::new(stream))?;
                        let artist = meta.artist.unwrap_or_default();
                        (player, meta.title, artist, None, Some(saving))
                    }
                }
            }
            (Source::File(_), None) => return Ok(()),
        };
        let _ = execute!(io::stdout(), window_title(format!("♪ {title}")));
        let mut app = App {
            title,
            subtitle: artist,
            waveform: file.as_deref().map(Waveform::scan),
            captions: file.as_deref().map(Captions::start),
            playing: file,
            saving,
            player,
            keys,
            library_keys,
            library: None,
            look,
            spectrum: Spectrum::default(),
            bands: 0,
            last: Instant::now(),
            show_captions: true,
            help: false,
            quit: false,
            seek_bar: None,
        };
        event_loop(&mut app, &mut terminal).map_err(PlayerFailed::Terminal)
    })();
    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

/// Looks for `request` while showing that it's looking; `None` when the
/// person quits first.
fn find(
    request: &Request,
    keys: &Keymap<AudioAction>,
    look: &mut Look,
    terminal: &mut ratatui::DefaultTerminal,
) -> Result<Option<Found>, PlayerFailed> {
    let (tx, rx) = mpsc::channel();
    let asked = request.clone();
    std::thread::spawn(move || {
        let _ = tx.send(online::find(&asked));
    });
    let label = request.label();
    let _ = execute!(io::stdout(), window_title(format!("♪ {label}")));
    let started = Instant::now();
    loop {
        match rx.try_recv() {
            Ok(found) => return Ok(Some(found?)),
            Err(mpsc::TryRecvError::Disconnected) => return Ok(None),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let palette = Palette::of(look.colors());
        let t = started.elapsed().as_secs_f32();
        terminal
            .draw(|f| draw_finding(f.area(), f.buffer_mut(), &palette, &label, t, keys))
            .map_err(PlayerFailed::Terminal)?;
        if event::poll(FRAME).map_err(PlayerFailed::Terminal)?
            && let Event::Key(key) = event::read().map_err(PlayerFailed::Terminal)?
            && key.kind != KeyEventKind::Release
            && keys.actions(&key).first() == Some(&AudioAction::Quit)
        {
            return Ok(None);
        }
    }
}

/// Where the player's rows go in a pane. From the top: title, spectrum and
/// its reflection, caption, seek bar, times and controls, with the hint on
/// the last row. A short pane leaves out the spectrum and caption.
#[derive(Debug, PartialEq)]
struct Rows {
    top: u16,
    /// Bar and reflection heights, when there's room for them.
    spectrum: Option<(u16, u16)>,
}

impl Rows {
    /// Title 3, caption 4, seek bar 2, times 2, controls 1, the gap under
    /// the spectrum 1, and the hint with a row above it.
    const FULL: u16 = 15;
    /// Title 3, seek bar 2, times 2, controls 1 and the hint.
    const COMPACT: u16 = 9;

    /// `None` when the pane is too short for even the compact rows.
    fn fit(height: u16) -> Option<Rows> {
        let room = height.saturating_sub(Rows::FULL + 2);
        let bars = (room * 3 / 4).clamp(2, 16);
        let reflection = (bars / 3).clamp(1, 4);
        let used = Rows::FULL + bars + reflection;
        if height >= used {
            Some(Rows {
                top: (height - used) / 2,
                spectrum: Some((bars, reflection)),
            })
        } else if height >= Rows::COMPACT {
            Some(Rows {
                top: (height - Rows::COMPACT) / 2,
                spectrum: None,
            })
        } else {
            None
        }
    }
}

/// The screen while a track is being found: what was asked for, over a
/// slow wave in the spectrum's colors.
fn draw_finding(
    area: Rect,
    buf: &mut Buffer,
    palette: &Palette,
    label: &str,
    t: f32,
    keys: &Keymap<AudioAction>,
) {
    let width = area.width.saturating_sub(8).min(WIDEST);
    if width < 20 || area.height < 8 {
        buf.set_string(area.x, area.y, "♪ finding…", palette.dim());
        return;
    }
    let x = area.x + (area.width - width) / 2;
    let rows: u16 = 3;
    let y = area.y + area.height.saturating_sub(rows + 5) / 2;
    let dots = ".".repeat((t * 2.0) as usize % 4);
    centered(
        buf,
        x,
        y,
        width,
        &format!("Finding{dots:<3}"),
        Style::default().add_modifier(Modifier::BOLD),
    );
    centered(
        buf,
        x,
        y + 1,
        width,
        &fit(label, usize::from(width)),
        palette.dim(),
    );
    let bands = usize::from(width / 2);
    let offset = x + (width - bands as u16 * 2) / 2 + 1;
    let top = y + 3;
    for band in 0..bands {
        let phase = band as f32 * 0.32 - t * 3.0;
        let level = 0.25 + 0.2 * phase.sin() + 0.1 * (phase * 0.37 + t).sin();
        let eighths = (level.clamp(0.0, 1.0) * f32::from(rows) * 8.0).round() as u16;
        let hue = mix(palette.low, palette.high, band as f32 / bands.max(2) as f32);
        for row in 0..rows {
            let filled = eighths.saturating_sub(row * 8).min(8);
            if filled > 0 {
                let style = Style::default().fg(palette.faded(hue, 0.25));
                set(
                    buf,
                    offset + band as u16 * 2,
                    top + rows - 1 - row,
                    EIGHTHS[usize::from(filled)],
                    style,
                );
            }
        }
    }
    let hint = format!("{} cancel", keys.first(AudioAction::Quit));
    centered(
        buf,
        area.x,
        area.y + area.height - 1,
        area.width,
        &hint,
        palette.dim(),
    );
}

fn event_loop(app: &mut App, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    loop {
        terminal.draw(|f| app.draw(f.area(), f.buffer_mut()))?;
        if app.quit {
            return Ok(());
        }
        let wait = if app.moving() {
            FRAME
        } else {
            app.look.due().min(Duration::from_millis(250))
        };
        let idle = !event::poll(wait)?;
        if idle {
            app.look.refresh(true);
            continue;
        }
        loop {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
                Event::Mouse(mouse) => app.mouse(mouse),
                _ => {}
            }
            if app.quit || !event::poll(Duration::ZERO)? {
                break;
            }
        }
    }
}

struct App {
    title: String,
    subtitle: String,
    player: Player,
    /// Both start once there's a file: at once for a file, and for a track
    /// from the web, when it's saved.
    waveform: Option<Waveform>,
    captions: Option<Captions>,
    /// A track from the web being saved; dropping it stops the download.
    saving: Option<Saving>,
    /// The file playing; `None` while a track from the web isn't saved yet.
    playing: Option<PathBuf>,
    keys: Keymap<AudioAction>,
    library_keys: Keymap<AudioLibraryAction>,
    /// The sidebar of saved tracks, while it's open.
    library: Option<Library>,
    look: Look,
    spectrum: Spectrum,
    /// Bands drawn last time, which the next update measures.
    bands: usize,
    last: Instant,
    show_captions: bool,
    help: bool,
    quit: bool,
    /// Where the seek bar was drawn: its left edge, width and rows.
    seek_bar: Option<(u16, u16, u16, u16)>,
}

/// The colors the player draws in.
struct Palette {
    text: Color,
    background: Rgb,
    /// The spectrum's gradient runs from `low` (bass) to `high` (treble).
    low: Rgb,
    high: Rgb,
    accent: Rgb,
}

impl Palette {
    fn of(colors: Colors) -> Self {
        let light = colors.light;
        let background =
            colors
                .theme
                .map(|t| t.background)
                .unwrap_or(if light { [250; 3] } else { [16; 3] });
        let (low, high, accent) = match colors.theme {
            Some(theme) => (theme.accent, theme.magenta, theme.accent),
            None if light => ([40, 110, 220], [150, 60, 200], [40, 110, 220]),
            None => ([110, 170, 255], [200, 130, 255], [110, 170, 255]),
        };
        // An accent as light (or dark) as the background is pushed apart from it.
        let lift = |c: Rgb| {
            if crate::theme::is_light(c) == light {
                mix(c, if light { [0; 3] } else { [255; 3] }, 0.35)
            } else {
                c
            }
        };
        Palette {
            text: Color::Reset,
            background,
            low: lift(low),
            high: lift(high),
            accent: lift(accent),
        }
    }

    fn rgb(c: Rgb) -> Color {
        Color::Rgb(c[0], c[1], c[2])
    }

    /// `c` faded toward the background by `amount`.
    fn faded(&self, c: Rgb, amount: f32) -> Color {
        Palette::rgb(mix(c, self.background, amount))
    }

    fn dim(&self) -> Style {
        Style::default().add_modifier(Modifier::DIM)
    }
}

impl App {
    /// Whether the screen changes on its own: playing, or bars still falling.
    fn moving(&self) -> bool {
        !self.player.paused()
            || self.spectrum.levels().iter().any(|l| *l > 0.0)
            || self.spectrum.peaks().any(|p| p > 0.0)
    }

    fn key(&mut self, key: KeyEvent) {
        if self.help {
            self.help = false;
            return;
        }
        // The library hears its keys first; the rest still reach the player.
        if let Some(library) = &mut self.library
            && let Some(action) = self.library_keys.actions(&key).first().copied()
        {
            match action {
                AudioLibraryAction::Close => self.library = None,
                AudioLibraryAction::Down => library.move_by(1),
                AudioLibraryAction::Up => library.move_by(-1),
                AudioLibraryAction::First => library.first(),
                AudioLibraryAction::Last => library.last(),
                AudioLibraryAction::Play => {
                    if let Some(kept) = library.selected().cloned() {
                        self.switch(kept);
                    }
                }
            }
            return;
        }
        let Some(action) = self.keys.actions(&key).first().copied() else {
            return;
        };
        let at = self.player.position();
        match action {
            AudioAction::Quit => self.quit = true,
            AudioAction::PlayPause => self.player.toggle(),
            AudioAction::Back => self.player.seek(at - STEP),
            AudioAction::Forward => self.player.seek(at + STEP),
            AudioAction::BackFar => self.player.seek(at - FAR),
            AudioAction::ForwardFar => self.player.seek(at + FAR),
            AudioAction::Start => self.player.seek(0.0),
            AudioAction::Slower => self.player.set_speed(step_speed(self.player.speed(), -1)),
            AudioAction::Faster => self.player.set_speed(step_speed(self.player.speed(), 1)),
            AudioAction::Speed => self.player.set_speed(cycle_speed(self.player.speed())),
            AudioAction::NormalSpeed => self.player.set_speed(1.0),
            AudioAction::Louder => self.player.set_volume(self.player.volume() + 0.1),
            AudioAction::Quieter => self.player.set_volume(self.player.volume() - 0.1),
            AudioAction::Captions => self.show_captions = !self.show_captions,
            AudioAction::Library => {
                self.library = match self.library {
                    Some(_) => None,
                    None => Some(Library::open(self.in_library().as_deref())),
                }
            }
            AudioAction::Keep => {
                if let Some(saving) = &mut self.saving {
                    saving.toggle_keep();
                }
            }
            AudioAction::Help => self.help = true,
        }
    }

    /// The track playing as the library lists it: for a track from the web,
    /// its copy in the library rather than the temporary file playing.
    fn in_library(&self) -> Option<PathBuf> {
        self.saving
            .as_ref()
            .and_then(Saving::kept)
            .or_else(|| self.playing.clone())
    }

    /// Plays `kept` in place of the track playing, at the same speed and
    /// volume. A track from the web still downloading stops saving, and
    /// one not kept is deleted.
    fn switch(&mut self, kept: Kept) {
        if self.in_library().as_deref() == Some(kept.path.as_path()) {
            return;
        }
        // Paused first, so two tracks never sound at once.
        let was_playing = !self.player.paused();
        if was_playing {
            self.player.toggle();
        }
        let player = match Player::open_file(&kept.path) {
            Ok(player) => player,
            Err(e) => {
                if was_playing {
                    self.player.toggle();
                }
                self.subtitle = format!("couldn't play {}: {e}", kept.meta.title);
                return;
            }
        };
        player.set_speed(self.player.speed());
        player.set_volume(self.player.volume());
        self.player = player;
        let _ = execute!(io::stdout(), window_title(format!("♪ {}", kept.meta.title)));
        self.title = kept.meta.title;
        self.subtitle = kept.meta.artist.unwrap_or_default();
        self.waveform = Some(Waveform::scan(&kept.path));
        self.captions = Some(Captions::start(&kept.path));
        self.saving = None;
        self.spectrum = Spectrum::default();
        self.playing = Some(kept.path);
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        if let Some(library) = &mut self.library {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(kept) = library.select_at(mouse.column, mouse.row).cloned() {
                        self.switch(kept);
                        return;
                    }
                }
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    if library.contains(mouse.column, mouse.row) =>
                {
                    let by = if mouse.kind == MouseEventKind::ScrollUp {
                        -1
                    } else {
                        1
                    };
                    library.move_by(by);
                    return;
                }
                _ => {}
            }
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((x, width, top, bottom)) = self.seek_bar
                    && (top..=bottom).contains(&mouse.row)
                    && (x..x + width).contains(&mouse.column)
                    && let Some(duration) = self.player.info().duration
                {
                    let fraction =
                        f64::from(mouse.column - x) / f64::from(width.saturating_sub(1).max(1));
                    self.player.seek(fraction * duration);
                }
            }
            MouseEventKind::ScrollUp => self.player.set_volume(self.player.volume() + 0.05),
            MouseEventKind::ScrollDown => self.player.set_volume(self.player.volume() - 0.05),
            _ => {}
        }
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) {
        // A track from the web gets its waveform and captions once saved.
        if self.waveform.is_none()
            && let Some(saving) = &mut self.saving
            && let Some(path) = saving.saved.get().cloned()
        {
            saving.settle();
            self.waveform = Some(Waveform::scan(&path));
            self.captions = Some(Captions::start(&path));
            self.playing = Some(path);
        }
        let palette = Palette::of(self.look.colors());
        let full = area;
        let current = self.in_library();
        let area = match self.library.as_mut() {
            Some(library) => {
                // Beside the player when both fit, else over it.
                let side = (area.width * 2 / 5).clamp(26, 40);
                let side = if area.width < side + 44 {
                    area.width
                } else {
                    side
                };
                let ink = Ink {
                    text: Style::default().fg(palette.text),
                    dim: palette.dim(),
                    accent: Style::default().fg(Palette::rgb(palette.accent)),
                    selected: Style::default()
                        .fg(palette.text)
                        .add_modifier(Modifier::BOLD),
                };
                let footer = format!(
                    "{} play   {} close",
                    self.library_keys.first(AudioLibraryAction::Play),
                    self.library_keys.first(AudioLibraryAction::Close)
                );
                let sidebar = Rect::new(area.x, area.y, side, area.height);
                library.draw(sidebar, buf, &ink, current.as_deref(), &footer);
                Rect::new(area.x + side, area.y, area.width - side, area.height)
            }
            None => area,
        };
        let elapsed = self.last.elapsed().as_secs_f32().min(0.25);
        self.last = Instant::now();
        let samples = self.player.recent(spectrum::SIZE);
        self.spectrum.update(
            &samples,
            self.player.info().rate,
            self.bands.max(1),
            elapsed,
        );

        let width = area.width.saturating_sub(8).min(WIDEST);
        let x = area.x + (area.width - width) / 2;
        if area.width == 0 {
            // The library covers the whole pane.
            if self.help {
                self.draw_help(full, buf);
            }
            return;
        }
        let Some(rows) = Rows::fit(area.height).filter(|_| width >= 20) else {
            buf.set_string(area.x, area.y, "♪ make the pane bigger", palette.dim());
            return;
        };
        let mut y = area.y + rows.top;

        self.draw_title(x, y, width, buf, &palette);
        y += 3;
        if let Some((bars, reflection)) = rows.spectrum {
            self.draw_spectrum(Rect::new(x, y, width, bars), reflection, buf, &palette);
            y += bars + reflection + 1;
            self.draw_caption(Rect::new(x, y, width, 3), buf, &palette);
            y += 4;
        }
        self.draw_seek_bar(Rect::new(x, y, width, 2), buf, &palette);
        y += 2;
        self.draw_times(x, y, width, buf, &palette);
        y += 2;
        self.draw_controls(x, y, width, buf, &palette);
        let hint_y = area.y + area.height - 1;
        self.draw_hint(area.x, hint_y, area.width, buf, &palette);
        if self.help {
            self.draw_help(full, buf);
        }
    }

    fn draw_title(&self, x: u16, y: u16, width: u16, buf: &mut Buffer, palette: &Palette) {
        let title = fit(&self.title, usize::from(width));
        centered(
            buf,
            x,
            y,
            width,
            &title,
            Style::default().add_modifier(Modifier::BOLD),
        );
        if !self.subtitle.is_empty() {
            let subtitle = fit(&self.subtitle, usize::from(width));
            centered(buf, x, y + 1, width, &subtitle, palette.dim());
        }
    }

    /// Bars rising from a floor line, with a faint reflection under it.
    fn draw_spectrum(&mut self, area: Rect, reflection: u16, buf: &mut Buffer, palette: &Palette) {
        // A bar and a gap per band.
        let bands = usize::from(area.width / 2);
        let offset = area.x + (area.width - bands as u16 * 2) / 2 + 1;
        self.bands = bands;
        let levels = self.spectrum.levels().to_vec();
        let peaks: Vec<f32> = self.spectrum.peaks().collect();
        let rows = f32::from(area.height);
        for (band, level) in levels.iter().enumerate().take(bands) {
            let col = offset + band as u16 * 2;
            let t = band as f32 / bands.saturating_sub(1).max(1) as f32;
            let hue = mix(palette.low, palette.high, t);
            let eighths = (level * rows * 8.0).round() as u16;
            for row in 0..area.height {
                let filled = eighths.saturating_sub(row * 8).min(8);
                let y = area.bottom() - 1 - row;
                if filled > 0 {
                    // Brighter toward the top of the bar.
                    let lift = 0.3 * (1.0 - f32::from(row + 1) / rows);
                    let style = Style::default().fg(palette.faded(hue, lift));
                    set(buf, col, y, EIGHTHS[usize::from(filled)], style);
                }
            }
            // The peak hangs a moment above the bar, then falls; shown only
            // clear of the bar, so it reads as a mark and not as noise.
            if let Some(&peak) = peaks.get(band) {
                let row = (peak * rows).floor() as u16;
                if row < area.height && row >= eighths.div_ceil(8) && peak - level > 1.0 / rows {
                    let y = area.bottom() - 1 - row;
                    set(
                        buf,
                        col,
                        y,
                        '▁',
                        Style::default().fg(palette.faded(hue, 0.15)),
                    );
                }
            }
            // The reflection: the bar's foot, mirrored, fading out downward.
            for row in 0..reflection {
                let filled = eighths.saturating_sub(row * 8).min(8);
                if filled == 0 {
                    continue;
                }
                let fade = 0.72 + 0.2 * f32::from(row) / f32::from(reflection);
                let glyph = if filled >= 4 { '▀' } else { '▔' };
                let style = Style::default().fg(palette.faded(hue, fade));
                set(buf, col, area.bottom() + row, glyph, style);
            }
        }
    }

    fn draw_caption(&self, area: Rect, buf: &mut Buffer, palette: &Palette) {
        if !self.show_captions {
            return;
        }
        let at = self.player.position();
        let note = |buf: &mut Buffer, text: &str| {
            let text = fit(text, usize::from(area.width));
            centered(buf, area.x, area.y + 1, area.width, &text, palette.dim());
        };
        let Some(captions) = &self.captions else {
            if cfg!(target_os = "macos") {
                note(buf, "captions start once the track is saved…");
            }
            return;
        };
        match captions.at(at) {
            Some(now) => draw_words(&now, area, buf, palette),
            None => match captions.status() {
                Status::Preparing(what) => note(buf, &format!("captions: {what}…")),
                Status::Listening if !captions.any() => note(buf, "listening…"),
                Status::Off(why) => note(buf, &format!("no captions: {why}")),
                Status::Listening | Status::Done => {}
            },
        }
    }

    /// The whole track's waveform; what's been heard in the accent, the
    /// rest faint, and a dotted line where it isn't read yet.
    fn draw_seek_bar(&mut self, area: Rect, buf: &mut Buffer, palette: &Palette) {
        let columns = usize::from(area.width);
        let duration = self.player.info().duration;
        self.seek_bar = duration.map(|_| (area.x, area.width, area.y, area.y + 1));
        let Some(duration) = duration.filter(|d| *d > 0.0) else {
            let line = "─".repeat(columns);
            buf.set_string(area.x, area.y + 1, line, palette.dim());
            return;
        };
        let shape = match &self.waveform {
            Some(waveform) => waveform.columns(columns, duration),
            None => vec![None; columns],
        };
        let played = ((self.player.position() / duration) * columns as f64) as usize;
        for (i, level) in shape.iter().enumerate() {
            let col = area.x + i as u16;
            let heard = i < played;
            let head = i == played.min(columns - 1);
            let color = if head {
                palette.text
            } else if heard {
                Palette::rgb(palette.accent)
            } else {
                palette.faded(palette.accent, 0.78)
            };
            let style = Style::default().fg(color);
            match level {
                None => set(buf, col, area.y + 1, '·', palette.dim()),
                Some(level) => {
                    // Up from the middle, and a shorter mirror under it.
                    let eighths = ((level * 8.0).round() as usize).clamp(1, 8);
                    set(buf, col, area.y, EIGHTHS[eighths], style);
                    let mirror = if eighths >= 6 { '▀' } else { '▔' };
                    set(buf, col, area.y + 1, mirror, style);
                }
            }
        }
    }

    fn draw_times(&self, x: u16, y: u16, width: u16, buf: &mut Buffer, palette: &Palette) {
        let at = clock(self.player.position());
        buf.set_string(x, y, &at, Style::default());
        if let Some(duration) = self.player.info().duration {
            let left = format!("-{}", clock(duration - self.player.position()));
            let w = left.width() as u16;
            buf.set_string(x + width.saturating_sub(w), y, left, palette.dim());
        }
        // Speed and volume between them, only when they're not the usual.
        let mut middle = Vec::new();
        let speed = self.player.speed();
        if (speed - 1.0).abs() > f32::EPSILON {
            middle.push(format!("{}×", trim_speed(speed)));
        }
        let volume = (self.player.volume() * 100.0).round() as u32;
        if volume < 100 {
            middle.push(format!("vol {volume}%"));
        }
        if !middle.is_empty() {
            centered(buf, x, y, width, &middle.join("  ·  "), palette.dim());
        }
    }

    fn draw_controls(&self, x: u16, y: u16, width: u16, buf: &mut Buffer, palette: &Palette) {
        let playing = !self.player.paused();
        let main = if playing { "❚❚" } else { "▶" };
        let back = "«";
        let forward = "»";
        let line = format!("{back}     {main}     {forward}");
        let w = line.width() as u16;
        let start = x + width.saturating_sub(w) / 2;
        buf.set_string(start, y, back, palette.dim());
        let main_x = start + back.width() as u16 + 5;
        let style = Style::default()
            .fg(Palette::rgb(palette.accent))
            .add_modifier(Modifier::BOLD);
        buf.set_string(main_x, y, main, style);
        buf.set_string(main_x + main.width() as u16 + 5, y, forward, palette.dim());
    }

    fn draw_hint(&self, x: u16, y: u16, width: u16, buf: &mut Buffer, palette: &Palette) {
        let k = |a| self.keys.first(a);
        let dim = palette.dim();
        // Captions and keep in the accent while they're on, so the hint
        // shows which.
        let accent = Style::default().fg(Palette::rgb(palette.accent));
        let captions = if self.show_captions { accent } else { dim };
        // A track from the web says whether it's kept in the library.
        let keep = self.saving.as_ref().map(|saving| {
            if saving.keeps() {
                (format!("{} kept", k(AudioAction::Keep)), accent)
            } else {
                (format!("{} not kept", k(AudioAction::Keep)), dim)
            }
        });
        // As many as fit, most used first.
        let parts: Vec<(String, Style)> = [
            Some((format!("{} play", k(AudioAction::PlayPause)), dim)),
            Some((
                format!(
                    "{} seek",
                    self.keys.pair(AudioAction::Back, AudioAction::Forward)
                ),
                dim,
            )),
            keep,
            Some((format!("{} library", k(AudioAction::Library)), dim)),
            Some((format!("{} speed", k(AudioAction::Speed)), dim)),
            Some((
                format!(
                    "{} volume",
                    self.keys.pair(AudioAction::Louder, AudioAction::Quieter)
                ),
                dim,
            )),
            Some((format!("{} captions", k(AudioAction::Captions)), captions)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let tail = (format!("{} keys", k(AudioAction::Help)), dim);
        const GAP: usize = 3;
        let line_width = |parts: &[&(String, Style)]| {
            parts.iter().map(|(text, _)| text.width()).sum::<usize>()
                + GAP * parts.len().saturating_sub(1)
        };
        let mut shown: Vec<&(String, Style)> = Vec::new();
        for part in &parts {
            let line = [shown.as_slice(), &[part, &tail]].concat();
            if line_width(&line) as u16 > width {
                break;
            }
            shown.push(part);
        }
        shown.push(&tail);
        let mut col = x + width.saturating_sub(line_width(&shown) as u16) / 2;
        for (text, style) in shown {
            buf.set_string(col, y, text, *style);
            col += (text.width() + GAP) as u16;
        }
    }

    fn draw_help(&self, area: Rect, buf: &mut Buffer) {
        let player = AudioAction::TABLE
            .iter()
            .zip(AudioAction::ABOUT)
            .map(|((_, action, _), about)| (self.keys.label(*action), (*about).to_owned()));
        let library = AudioLibraryAction::TABLE
            .iter()
            .zip(AudioLibraryAction::ABOUT)
            .map(|((_, action, _), about)| {
                (
                    self.library_keys.label(*action),
                    format!("library: {about}"),
                )
            });
        let lines: Vec<(String, String)> = player.chain(library).collect();
        let key_width = lines.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
        let width = area.width.saturating_sub(4).min(60);
        let height = (lines.len() as u16 + 4).min(area.height.saturating_sub(2));
        let x = area.x + (area.width - width) / 2;
        let y = area.y + (area.height - height) / 2;
        for row in y..y + height {
            for col in x..x + width {
                if let Some(cell) = buf.cell_mut((col, row)) {
                    cell.reset();
                }
            }
        }
        let bold = Style::default().add_modifier(Modifier::BOLD);
        buf.set_string(x + 2, y + 1, "Keys", bold);
        let room = usize::from(width.saturating_sub(4));
        for (i, (keys, about)) in lines.iter().enumerate() {
            let row = y + 3 + i as u16;
            if row >= y + height {
                break;
            }
            let line = format!("{keys:<key_width$}  {about}");
            buf.set_string(x + 2, row, fit(&line, room), Style::default());
        }
    }
}

/// The phrase being spoken, wrapped and centered, at most two lines: the
/// words said in the text color, the one being said in the accent, the
/// rest faint.
fn draw_words(now: &Now, area: Rect, buf: &mut Buffer, palette: &Palette) {
    let room = usize::from(area.width.min(72));
    let lines = wrap(&now.phrase.words, room);
    // Placed by the last word reached, so a pause doesn't scroll back.
    let current_line = now
        .reached
        .and_then(|w| lines.iter().position(|line| line.contains(&w)))
        .unwrap_or(0);
    let first = current_line.saturating_sub(usize::from(
        current_line + 1 >= lines.len() && current_line > 0,
    ));
    for (row, line) in lines.iter().skip(first).take(2).enumerate() {
        let text_width: usize = line
            .clone()
            .map(|i| now.phrase.words[i].text.width() + 1)
            .sum::<usize>()
            .saturating_sub(1);
        let mut col = area.x + (area.width.saturating_sub(text_width as u16)) / 2;
        let y = area.y + row as u16 + u16::from(lines.len() == 1);
        for i in line.clone() {
            let word = &now.phrase.words[i].text;
            let style = match (now.word, now.reached) {
                (Some(current), _) if i == current => Style::default()
                    .fg(Palette::rgb(palette.accent))
                    .add_modifier(Modifier::BOLD),
                (_, Some(reached)) if i <= reached => Style::default().fg(palette.text),
                _ => Style::default().fg(palette.faded(
                    match palette.text {
                        Color::Rgb(r, g, b) => [r, g, b],
                        _ => {
                            if crate::theme::is_light(palette.background) {
                                [0; 3]
                            } else {
                                [235; 3]
                            }
                        }
                    },
                    0.6,
                )),
            };
            buf.set_string(col, y, word, style);
            col += word.width() as u16 + 1;
        }
    }
}

/// Word indexes of `words` broken into lines at most `room` wide.
fn wrap(words: &[crate::captions::Word], room: usize) -> Vec<std::ops::Range<usize>> {
    let mut lines = Vec::new();
    let (mut start, mut used) = (0, 0);
    for (i, word) in words.iter().enumerate() {
        let w = word.text.width();
        if i > start && used + 1 + w > room {
            lines.push(start..i);
            (start, used) = (i, w);
        } else {
            used += w + usize::from(i > start);
        }
    }
    if start < words.len() {
        lines.push(start..words.len());
    }
    lines
}

/// The speeds the speed key goes round.
const CYCLE: [f32; 3] = [1.0, 1.5, 2.0];

/// The speed after `speed` in `CYCLE`: the next one up, or back to 1×
/// after the last.
fn cycle_speed(speed: f32) -> f32 {
    CYCLE
        .iter()
        .copied()
        .find(|s| *s > speed + 0.01)
        .unwrap_or(CYCLE[0])
}

/// The next speed up (`1`) or down (`-1`) from `speed`.
fn step_speed(speed: f32, direction: i32) -> f32 {
    let index = SPEEDS
        .iter()
        .position(|s| (s - speed).abs() < 0.01)
        .unwrap_or(2) as i32;
    let next = (index + direction).clamp(0, SPEEDS.len() as i32 - 1) as usize;
    SPEEDS[next]
}

/// `1.25` as `1.25`, `1.5` as `1.5`, `2.0` as `2`.
fn trim_speed(speed: f32) -> String {
    let text = format!("{speed:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn set(buf: &mut Buffer, x: u16, y: u16, glyph: char, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_char(glyph).set_style(style);
    }
}

fn centered(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) {
    let w = text.width() as u16;
    buf.set_string(x + width.saturating_sub(w) / 2, y, text, style);
}

/// `text` cut to `width` cells, with an ellipsis when cut.
pub(crate) fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + 2 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::captions::Word;

    fn words(text: &str) -> Vec<Word> {
        text.split(' ')
            .enumerate()
            .map(|(i, w)| Word {
                start: i as f64,
                end: i as f64 + 0.5,
                text: w.into(),
            })
            .collect()
    }

    #[test]
    fn every_row_fits_above_the_hint_at_any_height() {
        assert_eq!(Rows::fit(8), None);
        for height in 0..80 {
            let Some(rows) = Rows::fit(height) else {
                assert!(height < Rows::COMPACT, "{height}");
                continue;
            };
            let middle = rows
                .spectrum
                .map_or(0, |(bars, reflection)| bars + reflection + 1 + 4);
            // Title, spectrum and caption, seek bar, times, controls.
            let bottom = rows.top + 3 + middle + 2 + 2 + 1;
            assert!(bottom < height, "{height}: {rows:?} ends at {bottom}");
        }
        assert!(Rows::fit(18).is_some_and(|rows| rows.spectrum.is_some()));
    }

    #[test]
    fn captions_wrap_at_word_boundaries() {
        let lines = wrap(&words("the quick brown fox jumps"), 10);
        assert_eq!(lines, vec![0..2, 2..4, 4..5]);
        assert_eq!(wrap(&words("hi"), 10), vec![0..1]);
    }

    #[test]
    fn speed_steps_through_the_reading_speeds_and_stops_at_the_ends() {
        assert_eq!(cycle_speed(1.0), 1.5);
        assert_eq!(cycle_speed(1.5), 2.0);
        assert_eq!(cycle_speed(2.0), 1.0);
        assert_eq!(
            cycle_speed(0.75),
            1.0,
            "from a slower speed, the next one up"
        );
        assert_eq!(cycle_speed(1.25), 1.5);
        assert_eq!(cycle_speed(3.0), 1.0, "past the last, back to normal");
        assert_eq!(step_speed(1.0, 1), 1.25);
        assert_eq!(step_speed(1.0, -1), 0.75);
        assert_eq!(step_speed(4.0, 1), 4.0);
        assert_eq!(step_speed(0.5, -1), 0.5);
        assert_eq!(trim_speed(1.25), "1.25");
        assert_eq!(trim_speed(2.0), "2");
        assert_eq!(trim_speed(1.5), "1.5");
    }

    #[test]
    fn long_titles_are_cut_with_an_ellipsis() {
        assert_eq!(fit("short", 10), "short");
        assert_eq!(fit("a very long title", 8), "a very …");
    }
}
