//! Music from the web for the audio player: a YouTube, YouTube Music,
//! SoundCloud or Bandcamp link (anything yt-dlp plays), a Spotify song
//! link, or words to search YouTube Music for. yt-dlp finds the audio
//! stream and prints it, and the player starts on it at once (`stream.rs`)
//! while the same yt-dlp saves the track in leaf's cache. The waveform and
//! captions read the saved file, and a link played before opens from it
//! without asking yt-dlp again.
//!
//! Spotify's own audio is locked to its apps, so a Spotify link is read
//! for its title and artist and the song is found on YouTube Music.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Saved tracks kept; older ones are removed as new ones are saved.
const KEEP: usize = 60;
/// yt-dlp picks this: AAC in MP4, which ffmpeg streams, and symphonia and
/// macOS's speech recognition read once saved. Anything else is converted.
const FORMAT: &str = "bestaudio[ext=m4a]/bestaudio";
const PRINT: &str = "%(.{id,title,uploader,artist,track,duration,url,asr,ext})j";

#[derive(Debug, thiserror::Error)]
pub enum OnlineFailed {
    #[error("{}", .0.message())]
    Missing(Missing),
    #[error(
        "couldn't read the Spotify page {url} ({cause}). Check the link, or search by name: `leaf play \"artist song\"`."
    )]
    Spotify { url: String, cause: String },
    #[error(
        "leaf plays single Spotify songs, and {url} is {kind}. Open one of its songs, or search by name with `leaf play \"artist song\"`."
    )]
    SpotifyKind { url: String, kind: String },
    #[error(
        "yt-dlp found nothing to play for {what}: {cause}. Check the link or try other words. If YouTube changed, `brew upgrade yt-dlp` usually fixes it."
    )]
    NotFound { what: String, cause: String },
}

/// The tools playing from the web needs that aren't installed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Missing {
    YtDlp,
    Ffmpeg,
    Both,
}

impl Missing {
    /// What's missing from PATH now, if anything.
    fn now() -> Option<Missing> {
        Missing::of(on_path("yt-dlp"), on_path("ffmpeg"))
    }

    fn of(yt_dlp: bool, ffmpeg: bool) -> Option<Missing> {
        match (yt_dlp, ffmpeg) {
            (true, true) => None,
            (false, true) => Some(Missing::YtDlp),
            (true, false) => Some(Missing::Ffmpeg),
            (false, false) => Some(Missing::Both),
        }
    }

    fn message(self) -> String {
        let what = match self {
            Missing::YtDlp => "yt-dlp, which finds and downloads the music. It isn't installed",
            Missing::Ffmpeg => {
                "ffmpeg, which streams the music while it downloads. It isn't installed"
            }
            Missing::Both => {
                "yt-dlp, which finds and downloads the music, and ffmpeg, which streams it. Neither is installed"
            }
        };
        let install = if cfg!(target_os = "macos") {
            match self {
                Missing::YtDlp => "`brew install yt-dlp`",
                Missing::Ffmpeg => "`brew install ffmpeg`",
                Missing::Both => "`brew install yt-dlp ffmpeg`",
            }
        } else {
            match self {
                Missing::YtDlp => "`pipx install yt-dlp`",
                Missing::Ffmpeg => "your package manager, such as `sudo apt install ffmpeg`",
                Missing::Both => {
                    "`pipx install yt-dlp` and your package manager, such as `sudo apt install ffmpeg`"
                }
            }
        };
        format!(
            "playing from the web needs {what}. Install with {install}, then run the command again. Audio files on disk play without them."
        )
    }
}

/// What the person asked to hear.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Link(String),
    Search(String),
}

impl Request {
    /// A link when the words are one web address, else words to search for.
    pub fn parse(words: &[String]) -> Option<Request> {
        let joined = words.join(" ");
        let text = joined.trim();
        if text.is_empty() {
            return None;
        }
        let lower = text.to_ascii_lowercase();
        Some(
            if !text.contains(' ')
                && (lower.starts_with("http://") || lower.starts_with("https://"))
            {
                Request::Link(text.to_owned())
            } else {
                Request::Search(text.to_owned())
            },
        )
    }

    /// How the request reads on screen while it's being found.
    pub fn label(&self) -> String {
        match self {
            Request::Link(url) => url.clone(),
            Request::Search(words) => format!("“{words}”"),
        }
    }
}

/// A track's details.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub duration: Option<f64>,
}

/// A track saved in the cache, as the player's library lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub path: PathBuf,
    pub meta: Meta,
}

/// The details saved with `path`, when it's a track in the cache.
pub fn kept_meta(path: &Path) -> Option<Meta> {
    let dir = cache_dir()?;
    let in_cache = path
        .parent()
        .is_some_and(|parent| parent.canonicalize().ok() == dir.canonicalize().ok());
    if !in_cache {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path.with_extension("json")).ok()?).ok()
}

/// Every saved track, the most recently saved first.
pub fn library() -> Vec<Kept> {
    cache_dir().map(|dir| library_in(&dir)).unwrap_or_default()
}

fn library_in(dir: &Path) -> Vec<Kept> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut kept: Vec<(std::time::SystemTime, Kept)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|json| {
            // found.json and half-written entries don't parse as a track.
            let meta: Meta = serde_json::from_str(&std::fs::read_to_string(&json).ok()?).ok()?;
            let path = json.with_extension("m4a");
            let saved = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((saved, Kept { path, meta }))
        })
        .collect();
    kept.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.meta.title.cmp(&b.1.meta.title))
    });
    kept.into_iter().map(|(_, kept)| kept).collect()
}

/// A track found, ready to play.
pub enum Found {
    /// Saved before: it plays from the file.
    Saved { path: PathBuf, meta: Meta },
    /// Played from `url` while it's being saved.
    Streaming {
        meta: Meta,
        url: String,
        rate: u32,
        saving: Saving,
    },
}

/// A track being saved in the cache. Dropping it stops the download.
pub struct Saving {
    /// The saved file, once it's complete.
    pub saved: Arc<OnceLock<PathBuf>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Saving {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Fails when `request` isn't saved and the tools to fetch it are missing.
/// Quick, so the player checks it before taking over the screen.
pub fn ready(request: &Request) -> Result<(), OnlineFailed> {
    // A saved track plays without either tool.
    match Missing::now() {
        Some(missing) if cached(request).is_none() => Err(OnlineFailed::Missing(missing)),
        _ => Ok(()),
    }
}

/// `request` from the cache, when it was played before.
fn cached(request: &Request) -> Option<Found> {
    match request {
        Request::Link(url) => youtube_id(url),
        Request::Search(_) => None,
    }
    .or_else(|| remembered_in(cache_dir().as_deref()?, request))
    .and_then(|id| saved(&id))
}

/// Finds `request`: from the cache when it's a link played before, else
/// with yt-dlp, which goes on to save it. Takes seconds; call it off the
/// screen's thread.
pub fn find(request: &Request) -> Result<Found, OnlineFailed> {
    if let Some(found) = cached(request) {
        return Ok(found);
    }
    if let Some(missing) = Missing::now() {
        return Err(OnlineFailed::Missing(missing));
    }
    let found = match request {
        Request::Link(url) if is_spotify(url) => {
            let words = spotify_song(url)?;
            search(&words, url)
        }
        Request::Link(url) => fetch(url, url),
        Request::Search(words) => search(words, words),
    }?;
    if let (Found::Streaming { meta, .. }, Some(dir)) = (&found, cache_dir()) {
        remember_in(&dir, request, &meta.id);
    }
    Ok(found)
}

/// The file mapping searches and links to the tracks they found.
const FOUND: &str = "found.json";

/// How a search or link is looked up: a search ignores case and spacing,
/// and a link is kept as written, since its path and query can be
/// case-sensitive.
fn found_key(request: &Request) -> String {
    match request {
        Request::Link(url) => url.trim().to_owned(),
        Request::Search(words) => words
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase(),
    }
}

/// The track a search or link found before, by its ID.
fn remembered_in(dir: &Path, request: &Request) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(FOUND)).ok()?;
    let map: std::collections::HashMap<String, String> = serde_json::from_str(&text).ok()?;
    map.get(&found_key(request)).cloned()
}

/// Notes that `request` found track `id`; best effort, as it only saves time.
fn remember_in(dir: &Path, request: &Request, id: &str) {
    let path = dir.join(FOUND);
    let mut map: std::collections::HashMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    map.insert(found_key(request), id.to_owned());
    if let Ok(json) = serde_json::to_string(&map) {
        let _ = std::fs::write(path, json);
    }
}

/// The best match for `words` on YouTube Music, or on YouTube when it has
/// no song by that name.
fn search(words: &str, what: &str) -> Result<Found, OnlineFailed> {
    let music = format!(
        "https://music.youtube.com/search?q={}#songs",
        url::form_urlencoded::byte_serialize(words.as_bytes()).collect::<String>()
    );
    fetch(&music, what).or_else(|_| fetch(&format!("ytsearch1:{words}"), what))
}

/// Starts yt-dlp on `target`: it prints the track, then saves it.
fn fetch(target: &str, what: &str) -> Result<Found, OnlineFailed> {
    let not_found = |cause: String| OnlineFailed::NotFound {
        what: what.to_owned(),
        cause,
    };
    let dir = cache_dir().ok_or_else(|| not_found("HOME is unset, so there's no cache".into()))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| not_found(format!("couldn't create {}: {e}", dir.display())))?;
    // Each save downloads to a name of its own, so two players fetching the
    // same track never remove each other's partial file.
    let mark = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let mut child = Command::new("yt-dlp")
        .args([
            "-q",
            "--no-warnings",
            "--no-playlist",
            "-I",
            "1",
            "-f",
            FORMAT,
        ])
        // YouTube slows one long download to the pace of playing it; many
        // small ranges at once come down in seconds.
        .args(["-N", "8", "--http-chunk-size", "512K"])
        .args(["--print", PRINT, "--no-simulate", "-o"])
        .arg(dir.join(format!("%(id)s.download.{mark}.%(ext)s")))
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| not_found(format!("yt-dlp didn't start ({e})")))?;
    let first = child.stdout.take().and_then(|out| {
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).ok()?;
        Some(line)
    });
    let Some((meta, url, rate)) = first.as_deref().and_then(parse_printed) else {
        let mut why = String::new();
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_string(&mut why);
        }
        let _ = child.kill();
        let _ = child.wait();
        let why = why
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim_start_matches("ERROR: ").to_owned())
            .unwrap_or_else(|| "it printed no track".into());
        return Err(not_found(why));
    };
    let saving = Saving {
        saved: Arc::new(OnceLock::new()),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let (saved, cancel, kept) = (saving.saved.clone(), saving.cancel.clone(), meta.clone());
    let partial = format!("{}.download.{mark}.", meta.id);
    std::thread::spawn(move || finish_saving(child, &dir, &partial, &kept, &saved, &cancel));
    Ok(Found::Streaming {
        meta,
        url,
        rate,
        saving,
    })
}

/// Waits for yt-dlp to finish saving, then puts the track in its place.
/// `partial` starts the names of this save's own download files.
fn finish_saving(
    mut child: Child,
    dir: &Path,
    partial: &str,
    meta: &Meta,
    saved: &OnceLock<PathBuf>,
    cancel: &AtomicBool,
) {
    let succeeded = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            remove_partial(dir, partial);
            return;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break false,
        }
    };
    let downloaded = std::fs::read_dir(dir).ok().and_then(|entries| {
        entries.flatten().map(|e| e.path()).find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(partial))
        })
    });
    let (Some(downloaded), true) = (downloaded, succeeded) else {
        remove_partial(dir, partial);
        return;
    };
    let target = dir.join(format!("{}.m4a", meta.id));
    let placed = if downloaded.extension().is_some_and(|e| e == "m4a") {
        std::fs::rename(&downloaded, &target).is_ok()
    } else {
        // Opus in WebM: converted, so every reader takes it. Written under
        // this save's own name first, then moved into place whole.
        let converting = dir.join(format!("{partial}converted.m4a"));
        let converted = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
            .arg(&downloaded)
            .args(["-vn", "-c:a", "aac", "-b:a", "192k"])
            .arg(&converting)
            // The player owns the terminal. A failed conversion only means
            // the track isn't kept; it plays on from the stream.
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            && std::fs::rename(&converting, &target).is_ok();
        remove_partial(dir, partial);
        converted
    };
    if !placed {
        return;
    }
    if let Ok(json) = serde_json::to_string(meta) {
        let _ = std::fs::write(dir.join(format!("{}.json", meta.id)), json);
    }
    let _ = saved.set(target);
    prune(dir);
}

/// Removes this save's download files, whose names start with `partial`.
fn remove_partial(dir: &Path, partial: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(partial) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Keeps the `KEEP` most recently saved tracks.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut tracks: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "m4a"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    tracks.sort_by_key(|t| std::cmp::Reverse(t.0));
    for (_, path) in tracks.into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(path.with_extension("json"));
        let _ = std::fs::remove_file(path);
    }
}

/// A track saved before, by its YouTube ID.
fn saved(id: &str) -> Option<Found> {
    let dir = cache_dir()?;
    let path = dir.join(format!("{id}.m4a"));
    let meta: Meta =
        serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{id}.json"))).ok()?)
            .ok()?;
    path.is_file().then_some(Found::Saved { path, meta })
}

/// Where saved tracks live.
fn cache_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home?.join("Library/Caches")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".cache")))?
    };
    Some(base.join("leaf").join("audio"))
}

/// The track yt-dlp printed: its details, its stream and the stream's rate.
fn parse_printed(line: &str) -> Option<(Meta, String, u32)> {
    let json: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let text = |key: &str| {
        json.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let id = text("id")?;
    let url = text("url")?;
    let title = text("track").or_else(|| text("title"))?;
    // A channel named "Artist - Topic" is YouTube's page for the artist.
    let artist = text("artist")
        .or_else(|| text("uploader").map(|u| u.trim_end_matches(" - Topic").to_owned()));
    let rate = json
        .get("asr")
        .and_then(|v| v.as_u64())
        .filter(|r| (8_000..=192_000).contains(r))
        .map_or(44_100, |r| r as u32);
    let duration = json.get("duration").and_then(|v| v.as_f64());
    Some((
        Meta {
            id,
            title,
            artist,
            duration,
        },
        url,
        rate,
    ))
}

/// The video ID in a YouTube or YouTube Music link.
fn youtube_id(link: &str) -> Option<String> {
    let url = url::Url::parse(link).ok()?;
    let host = url.host_str()?.trim_start_matches("www.");
    let id = match host {
        "youtu.be" => url.path_segments()?.next()?.to_owned(),
        "youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            let mut segments = url.path_segments()?;
            match segments.next()? {
                "watch" => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
                "shorts" | "live" | "embed" => segments.next()?.to_owned(),
                _ => return None,
            }
        }
        _ => return None,
    };
    let valid = id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then_some(id)
}

fn is_spotify(link: &str) -> bool {
    url::Url::parse(link)
        .ok()
        .and_then(|u| u.host_str().map(|h| h == "open.spotify.com"))
        .unwrap_or(false)
}

/// "Artist Title" for a Spotify song link, read from its public page.
fn spotify_song(link: &str) -> Result<String, OnlineFailed> {
    let kind = url::Url::parse(link)
        .ok()
        .and_then(|u| {
            u.path_segments()?
                .find(|s| ["track", "album", "playlist", "artist", "episode", "show"].contains(s))
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if kind != "track" {
        let kind = match kind.as_str() {
            "" => "not a song".to_owned(),
            "album" | "artist" | "episode" => format!("an {kind}"),
            other => format!("a {other}"),
        };
        return Err(OnlineFailed::SpotifyKind {
            url: link.to_owned(),
            kind,
        });
    }
    let failed = |cause: String| OnlineFailed::Spotify {
        url: link.to_owned(),
        cause,
    };
    let page = ureq::get(link)
        .header("user-agent", "Mozilla/5.0 (leaf reader)")
        .call()
        .map_err(|e| failed(e.to_string()))?
        .into_body()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| failed(e.to_string()))?;
    song_words(&page).ok_or_else(|| failed("it names no song".into()))
}

/// "Artist Title" from a Spotify song page's tags.
fn song_words(page: &str) -> Option<String> {
    let meta = |name: &str| {
        let pattern = format!(
            r#"(?:property|name)="{}"\s+content="([^"]*)""#,
            regex::escape(name)
        );
        regex::Regex::new(&pattern)
            .ok()?
            .captures(page)
            .map(|c| unescape(&c[1]))
            .filter(|s| !s.is_empty())
    };
    let title = meta("og:title")?;
    let artist = meta("music:musician_description")
        .or_else(|| meta("og:description").and_then(|d| d.split(" · ").next().map(str::to_owned)));
    Some(match artist {
        Some(artist) => format!("{artist} {title}"),
        None => title,
    })
}

fn unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn on_path(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            std::fs::metadata(dir.join(program))
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn a_missing_tool_message_names_every_missing_tool_and_how_to_install_it() {
        assert_eq!(Missing::of(true, true), None);
        let both = OnlineFailed::Missing(Missing::Both).to_string();
        assert!(both.contains("yt-dlp") && both.contains("ffmpeg"), "{both}");
        assert!(both.contains("Neither is installed"), "{both}");
        let only = OnlineFailed::Missing(Missing::Ffmpeg).to_string();
        assert!(!only.contains("yt-dlp"), "{only}");
        if cfg!(target_os = "macos") {
            assert!(both.contains("`brew install yt-dlp ffmpeg`"), "{both}");
            assert_eq!(Missing::of(false, true), Some(Missing::YtDlp));
            assert!(only.contains("`brew install ffmpeg`"), "{only}");
        } else {
            assert!(both.contains("`pipx install yt-dlp`"), "{both}");
        }
    }

    #[test]
    fn one_web_address_is_a_link_and_anything_else_a_search() {
        assert_eq!(
            Request::parse(&words("https://youtu.be/dQw4w9WgXcQ")),
            Some(Request::Link("https://youtu.be/dQw4w9WgXcQ".into()))
        );
        assert_eq!(
            Request::parse(&words("daft punk one more time")),
            Some(Request::Search("daft punk one more time".into()))
        );
        assert_eq!(Request::parse(&[]), None);
        assert_eq!(Request::parse(&words("  ")), None);
    }

    #[test]
    fn youtube_ids_are_read_from_every_kind_of_link() {
        let id = Some("dQw4w9WgXcQ".to_owned());
        assert_eq!(
            youtube_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42"),
            id
        );
        assert_eq!(youtube_id("https://youtu.be/dQw4w9WgXcQ?si=abc"), id);
        assert_eq!(
            youtube_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ"),
            id
        );
        assert_eq!(youtube_id("https://youtube.com/shorts/dQw4w9WgXcQ"), id);
        assert_eq!(
            youtube_id("https://www.youtube.com/playlist?list=PL123"),
            None
        );
        assert_eq!(youtube_id("https://soundcloud.com/a/b"), None);
    }

    #[test]
    fn the_printed_track_gives_its_details_stream_and_rate() {
        let line = r#"{"id":"abc12345678","title":"Song (Official Video)","track":"Song","uploader":"Band - Topic","duration":181.0,"url":"https://example.com/a","asr":48000,"ext":"m4a"}"#;
        let (meta, url, rate) = parse_printed(line).unwrap();
        assert_eq!(meta.title, "Song");
        assert_eq!(meta.artist.as_deref(), Some("Band"));
        assert_eq!(meta.duration, Some(181.0));
        assert_eq!(url, "https://example.com/a");
        assert_eq!(rate, 48_000);
        let bare = r#"{"id":"x","title":"Talk","url":"https://e/a","asr":null,"duration":null}"#;
        let (meta, _, rate) = parse_printed(bare).unwrap();
        assert_eq!(
            (meta.title.as_str(), meta.artist, rate),
            ("Talk", None, 44_100)
        );
        assert!(parse_printed("ERROR: nope").is_none());
    }

    #[test]
    fn a_spotify_page_gives_the_artist_and_title() {
        let page = r#"<meta property="og:title" content="Never Gonna Give You Up"/><meta property="og:description" content="Rick Astley · Whenever You Need Somebody · Song · 1987"/><meta name="music:musician_description" content="Rick Astley"/>"#;
        assert_eq!(
            song_words(page).as_deref(),
            Some("Rick Astley Never Gonna Give You Up")
        );
        let without = r#"<meta property="og:title" content="Rock &amp; Roll"/><meta property="og:description" content="The Band · Album · Song · 1970"/>"#;
        assert_eq!(song_words(without).as_deref(), Some("The Band Rock & Roll"));
    }

    #[test]
    fn spotify_albums_and_playlists_say_to_open_a_song() {
        let error = spotify_song("https://open.spotify.com/album/1A2GTWGtFfWp7KSQTwWOyo")
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("is an album"), "{error}");
        let error = spotify_song("https://open.spotify.com/intl-de/playlist/37i9")
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("is a playlist"), "{error}");
    }

    #[test]
    fn the_library_lists_saved_tracks_newest_first() {
        let dir = std::env::temp_dir().join(format!("leaf-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let save = |id: &str, title: &str, age: u64| {
            let meta = Meta {
                id: id.into(),
                title: title.into(),
                artist: None,
                duration: Some(60.0),
            };
            std::fs::write(
                dir.join(format!("{id}.json")),
                serde_json::to_string(&meta).unwrap(),
            )
            .unwrap();
            let track = std::fs::File::create(dir.join(format!("{id}.m4a"))).unwrap();
            let when = std::time::SystemTime::now() - Duration::from_secs(age);
            track.set_modified(when).unwrap();
        };
        save("old", "Older", 600);
        save("new", "Newer", 10);
        // Details whose track is gone, and the searches file, aren't tracks.
        std::fs::write(dir.join("gone.json"), r#"{"id":"gone","title":"Gone"}"#).unwrap();
        std::fs::write(dir.join(FOUND), r#"{"a":"new"}"#).unwrap();
        let titles: Vec<String> = library_in(&dir).into_iter().map(|k| k.meta.title).collect();
        assert_eq!(titles, ["Newer", "Older"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_search_or_link_remembers_the_track_it_found() {
        let dir = std::env::temp_dir().join(format!("leaf-remember-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let search = |words: &str| Request::Search(words.into());
        let link = |url: &str| Request::Link(url.into());
        assert_eq!(remembered_in(&dir, &search("odesza a moment apart")), None);
        remember_in(&dir, &search("  ODESZA   a Moment apart "), "BwmzXTjDt7A");
        remember_in(&dir, &link("https://example.org/Audio"), "dQw4w9WgXcQ");
        assert_eq!(
            remembered_in(&dir, &search("odesza a moment apart")).as_deref(),
            Some("BwmzXTjDt7A"),
            "a search ignores case and spacing"
        );
        assert_eq!(
            remembered_in(&dir, &link("https://example.org/Audio")).as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            remembered_in(&dir, &link("https://example.org/audio")),
            None,
            "a link keeps its case"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
