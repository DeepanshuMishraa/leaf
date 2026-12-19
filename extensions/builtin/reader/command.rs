//! Read a file, web article or manual, and restore its place and annotations.

use crate::{
    Feature::{Reader, Translate, Web},
    aloud_command, article, builtin, config, doc,
    doc::Doc,
    docs, format, html, is_reader_flag, is_url, markdown,
    native::invalid,
    office, pdf, pg, picture, progress,
    progress::Store,
    readerfont, rst, sheet, text, translate, usage, viewer,
    viewer::ViewerOptions,
};
use std::cell::RefCell;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

#[path = "office_source.rs"]
mod office_source;
pub(crate) use office_source::serve_office;

pub fn reader(args: &[String]) -> ExitCode {
    #[cfg(target_os = "macos")]
    if let [mode, path, signal] = args
        && mode == "--rex-link-preview"
    {
        let signal = Path::new(signal);
        let result = open_with_ready(
            path,
            OpenOptions {
                format: Some(format::Format::Markdown),
                ..Default::default()
            },
            Some(signal.join("ready")),
            None,
        );
        let _ = std::fs::create_dir(signal.join("finished"));
        return result;
    }

    let rest = &args[1..];
    match args[0].as_str() {
        "docs" => docs::command(rest),
        "font" => readerfont::command(rest),
        "voices" => match rest {
            [] => aloud_command::voices_command(None),
            [flag, block] if flag == "--reader" => aloud_command::voices_command(Some(block)),
            [flag] if flag == "--list" => aloud_command::list_voices(),
            _ => {
                eprintln!("{}", usage());
                ExitCode::from(2)
            }
        },

        "voice" => aloud_command::voice_command(rest),
        "open" if rest.iter().any(|arg| is_reader_flag(arg)) => match reader_open_args(rest) {
            Ok((target, options)) => {
                if options.heading.is_some() {
                    // A restarted pane should resume where reading stopped.
                    let mut reported = vec!["open".into()];
                    if options.format.is_some() {
                        reported.extend(["--type".into(), "md".into()]);
                    }
                    reported.push(target.to_owned());
                    crate::resume::refine(&reported, true);
                }
                open_with_ready(target, options, None, None)
            }
            Err(why) => {
                eprintln!("leaf: {why}");
                ExitCode::from(2)
            }
        },
        "open" if rest.len() == 1 => {
            if let Some(url) = docs::recent_url(&rest[0]) {
                return docs::command(&["--here".into(), url.into()]);
            }
            open_with_ready(&rest[0], Default::default(), None, None)
        }
        _ => invalid(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct OpenOptions {
    pub format: Option<format::Format>,
    pub heading: Option<String>,
}

/// Reader flags can go on either side of the file, with or without `=`.
pub(crate) fn reader_open_args(args: &[String]) -> Result<(&str, OpenOptions), String> {
    let mut options = OpenOptions::default();
    let mut target = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if is_reader_flag(arg) {
            let (flag, value) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value)),
                None => (arg, args.next().filter(|s| !s.starts_with('-'))),
            };
            if flag == "--heading" {
                let slug = value
                    .filter(|s| !s.trim().is_empty() && !pg::recognizes(s))
                    .ok_or(
                        "--heading needs a slug, as in `leaf open --heading install README.md`. For a slug starting with a hyphen, use `--heading=-setup`.",
                    )?;
                if options.heading.is_some() {
                    return Err("--heading is given twice. Name one heading.".into());
                }
                options.heading = Some(slug.to_owned());
                continue;
            }
            if value.is_some_and(pg::recognizes) {
                return Err("--type needs a file format. Open PostgreSQL with leaf open.".into());
            }
            let name = value.filter(|s| !s.contains(std::path::is_separator)).ok_or(
                "--type needs a format, as in `leaf --type md NOTES`. Name md, rst, html, txt or a language such as py.",
            )?;
            if options.format.is_some() {
                return Err("--type is given twice. Name one format.".into());
            }
            options.format = Some(format::Format::parse(name).map_err(|e| e.to_string())?);
        } else if arg.starts_with('-') {
            return Err(format!(
                "{arg} isn't a reader option. Open a file as in `leaf open README.md`."
            ));
        } else if target.is_some() {
            let arg = if pg::recognizes(arg) {
                "a PostgreSQL URL"
            } else {
                arg
            };
            return Err(format!(
                "leaf opens one file at a time, and {arg} is a second one. Open them one by one."
            ));
        } else {
            target = Some(arg);
        }
    }
    if options.heading.is_some() {
        let target = target
            .filter(|s| !s.is_empty() && !s.contains("://"))
            .ok_or(
                "--heading needs one local file, as in `leaf open --heading install README.md`.",
            )?;
        let markdown = match options.format {
            Some(format::Format::Markdown) => true,
            Some(_) => false,
            None => markdown::is_markdown(Path::new(target)),
        };
        if !markdown {
            return Err("--heading needs Markdown. For a Markdown file without an extension, run `leaf open --type md --heading setup NOTES`.".into());
        }
        return Ok((target, options));
    }
    let target = target.ok_or("--type needs a file to open, as in `leaf --type md NOTES`.")?;
    if pg::recognizes(target) {
        return Err("Open PostgreSQL with leaf open and omit --type.".into());
    }
    if is_url(target) {
        return Err(format!(
            "--type reads a file, and {target} is a web page. Drop --type to read it: `leaf open {target}`."
        ));
    }
    Ok((target, options))
}

pub(crate) fn load(target: &str) -> Result<Doc, String> {
    if is_url(target) {
        Web.require()?;
        return article::open(target).map_err(|e| e.to_string());
    }
    let progress =
        target.to_ascii_lowercase().ends_with(".epub") && std::io::stderr().is_terminal();
    if progress {
        eprint!("Laying out {target}…");
    }
    let doc = load_file(Path::new(target));
    if progress {
        eprint!("\r\x1b[K");
    }
    doc
}

type DocumentLoader = fn(&Path) -> Result<Doc, String>;
pub(crate) static OFFICE_LOADER: std::sync::OnceLock<DocumentLoader> = std::sync::OnceLock::new();

pub(crate) fn load_file(path: &Path) -> Result<Doc, String> {
    builtin::file(path).require()?;
    let target = path.to_string_lossy();
    let lower = target.to_ascii_lowercase();
    if lower.ends_with(".pdf") || lower.ends_with(".epub") {
        return pdf::open(path).map_err(|e| e.to_string());
    }
    if markdown::is_markdown(path) {
        return markdown::open(path).map_err(|e| e.to_string());
    }
    if rst::is_rst(path) {
        return rst::open(path).map_err(|e| e.to_string());
    }
    if html::is_html(path) {
        return html::open(path).map_err(|e| e.to_string());
    }
    if picture::is_picture(path) {
        return picture::open(path).map_err(|e| e.to_string());
    }
    match office::Kind::of(path) {
        Some(office::Kind::Sheets) => return sheet::open(path).map_err(|e| e.to_string()),
        Some(_) => {
            let open = OFFICE_LOADER.get().copied().unwrap_or(office_source::open);
            return open(path);
        }
        None => {}
    }
    if let Some(advice) = office::older(path) {
        return Err(advice);
    }
    text::open(path).map_err(|e| e.to_string())
}

/// Remembers the image mode, each document's highlights and bookmarks, and where each
/// document (file or link) was left, so they come back next time. Progress that can't
/// be read or saved is reported after the reader closes; reading goes on.
fn resume(
    target: &str,
    page_count: Option<usize>,
    failure: &Rc<RefCell<Option<String>>>,
    engine: Option<translate::Engine>,
) -> ViewerOptions {
    let mut options = ViewerOptions {
        translate: engine,
        ..ViewerOptions::default()
    };
    let destination = options
        .translate
        .as_ref()
        .map(translate::Engine::notice_key);
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => Rc::new(RefCell::new(store)),
        Err(e) => {
            eprintln!("leaf: {e}");
            return options;
        }
    };
    let record = {
        let failure = failure.clone();
        move |result: Result<(), progress::StoreFailed>| {
            if let Err(e) = result {
                *failure.borrow_mut() = Some(e.to_string());
            }
        }
    };
    let key = if is_url(target) || docs::recent_url(target).is_some() {
        target.to_owned()
    } else {
        std::fs::canonicalize(target)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| target.to_owned())
    };

    options.source = Some(key.clone());
    match store.borrow().load_image_mode() {
        Ok(mode) => options.image_mode = mode.unwrap_or(options.image_mode),
        Err(e) => record(Err(e)),
    }
    match store.borrow().load_voice() {
        Ok(voice) => options.voice = voice.unwrap_or(options.voice),
        Err(e) => record(Err(e)),
    }
    match store.borrow().load_speed() {
        Ok(speed) => options.speed = speed.unwrap_or(options.speed),
        Err(e) => record(Err(e)),
    }
    if let Some(destination) = &destination {
        match store.borrow().load_translate_noted(destination) {
            Ok(noted) => options.translate_noted = noted,
            Err(e) => record(Err(e)),
        }
    }
    match store.borrow().load_highlights(&key) {
        Ok(highlights) => options.highlights = highlights,
        Err(e) => record(Err(e)),
    }
    match store.borrow().load_strokes(&key) {
        // Like bookmarks, ink past the end was drawn on a longer copy of the file.
        Ok(strokes) => {
            options.strokes = strokes
                .into_iter()
                .filter(|s| page_count.is_none_or(|count| s.page < count))
                .collect()
        }
        Err(e) => record(Err(e)),
    }
    let paged = page_count.is_some();
    match store.borrow().load_bookmarks(&key, paged) {
        // A page past the end was marked in a longer copy of the file.
        Ok(bookmarks) => {
            options.bookmarks = bookmarks
                .into_iter()
                .filter(|b| page_count.is_none_or(|count| b.position < count))
                .collect()
        }
        Err(e) => record(Err(e)),
    }
    if page_count.is_some() {
        match store.borrow().load(&key) {
            Ok(saved) => options.start_page = saved.map(|p| p.page),
            Err(e) => record(Err(e)),
        }
    } else {
        match store.borrow().load_scroll(&key) {
            Ok(saved) => options.start_anchor = saved.map(|s| s.anchor),
            Err(e) => record(Err(e)),
        }
    }

    options.on_image_mode = {
        let (store, record) = (store.clone(), record.clone());
        Box::new(move |mode| record(store.borrow().save_image_mode(mode)))
    };
    options.on_voice = {
        let (store, record) = (store.clone(), record.clone());
        Box::new(move |voice| record(store.borrow().save_voice(voice)))
    };
    if let Some(destination) = destination {
        let (store, record) = (store.clone(), record.clone());
        options.on_translate_noted =
            Box::new(move || record(store.borrow().save_translate_noted(&destination)));
    }
    options.on_speed = {
        let (store, record) = (store.clone(), record.clone());
        Box::new(move |speed| record(store.borrow().save_speed(speed)))
    };
    options.on_highlights = {
        let (store, record, key) = (store.clone(), record.clone(), key.clone());
        Box::new(move |highlights| record(store.borrow_mut().save_highlights(&key, highlights)))
    };
    options.on_strokes = {
        let (store, record, key) = (store.clone(), record.clone(), key.clone());
        Box::new(move |strokes| record(store.borrow_mut().save_strokes(&key, strokes)))
    };
    options.on_bookmarks = {
        let (store, record, key) = (store.clone(), record.clone(), key.clone());
        Box::new(move |bookmarks| record(store.borrow_mut().save_bookmarks(&key, paged, bookmarks)))
    };
    match page_count {
        Some(_) => {
            options.on_page = Box::new(move |progress| record(store.borrow().save(&key, progress)))
        }
        None => {
            options.on_scroll =
                Box::new(move |scroll| record(store.borrow().save_scroll(&key, scroll)))
        }
    }
    options
}

pub(crate) fn open_docs(page: docs::Page) -> ExitCode {
    let url = page.guide.url.to_string();
    open_with_ready(&url, Default::default(), None, Some(page))
}

pub(crate) fn open_with_ready(
    first: &str,
    OpenOptions {
        mut format,
        mut heading,
    }: OpenOptions,
    mut ready: Option<PathBuf>,
    docs: Option<docs::Page>,
) -> ExitCode {
    let config = match config::load_for(Reader) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut target = first.to_owned();
    let mut path_override: Option<PathBuf> = None;
    let mut guide = None;
    let mut pending = docs.map(|page| {
        guide = Some(page.guide);
        (page.doc, None, None)
    });
    let mut history = viewer::ReaderHistory::default();
    let mut seen = std::collections::HashSet::new();
    // Moving along a folder of pictures opens the reader again on each one, so
    // every picture keeps its own place, ink and bookmarks. Set while moving:
    // the direction, and how many pictures may still be skipped if one won't open.
    let mut moving: Option<(i32, usize)> = None;
    loop {
        let source_path = path_override
            .clone()
            .unwrap_or_else(|| PathBuf::from(&target));
        let watch = (!is_url(&target)).then(|| {
            let watch = doc::Watch::new(source_path.clone());
            match &format {
                Some(format) => watch.read_as(format.clone()),
                None => watch,
            }
        });
        let (doc, viewport, notice) = match pending.take().map(Ok).unwrap_or_else(|| {
            match (&format, path_override.as_deref()) {
                (Some(format), _) => format.open(&source_path),
                (None, Some(path)) => load_file(path),
                (None, None) => load(&target),
            }
            .map(|doc| (doc, None, None))
        }) {
            Ok(loaded) => loaded,
            Err(message) => {
                if let Some((step, left)) = moving.filter(|(_, left)| *left > 0)
                    && let Some(next) = picture::neighbour(&source_path, step)
                {
                    if seen.contains(&next) {
                        return ExitCode::SUCCESS;
                    }
                    seen.insert(source_path.clone());
                    target = next.to_string_lossy().into_owned();
                    path_override = Some(next);
                    moving = Some((step, left - 1));
                    continue;
                }
                eprintln!("leaf: {message}");
                return ExitCode::from(1);
            }
        };
        let failure = Rc::new(RefCell::new(None));
        seen.insert(source_path.clone());
        let docs_key = guide.as_ref().map(docs::Guide::key);
        let mut options = resume(
            docs_key.as_deref().unwrap_or(&target),
            doc.page_count,
            &failure,
            config
                .translate_engine()
                .ok()
                .flatten()
                .filter(|_| Translate.enabled()),
        );
        options.max_text_width = config.reader.max_width;
        options.max_image_rows = config.reader.max_image_rows;
        options.colorful_markdown = config.reader.colorful_markdown;
        options.hide_link_urls = config.reader.hide_link_urls;
        options.keys = config.keys.clone();
        options.outline_width = config.outline.width;
        options.picture_path = watch.as_ref().map(|_| source_path);
        options.watch = watch;
        options.start_viewport = viewport;
        options.start_heading = heading.take();
        options.start_notice = notice;
        options.docs = guide.take();
        if let Some(ready) = ready.take() {
            options.on_first_draw = Some(Box::new(move || std::fs::create_dir(ready)));
        }
        let result = viewer::run(doc, options, &mut history);
        if let Some(message) = failure.borrow().as_ref() {
            eprintln!("leaf: {message}");
        }
        match result {
            Ok(None) => return ExitCode::SUCCESS,
            Ok(Some(viewer::Go::Docs { page, viewport })) => {
                target = page.guide.url.to_string();
                guide = Some(page.guide);
                pending = Some((page.doc, viewport, None));
            }
            Ok(Some(viewer::Go::Neighbour { path, step })) => {
                match picture::neighbour(&path, step) {
                    Some(next) => {
                        format = None;
                        moving = Some((step, picture::in_folder(&path).len()));
                        target = next.to_string_lossy().into_owned();
                        path_override = Some(next);
                    }
                    None => return ExitCode::SUCCESS,
                }
            }
            Ok(Some(viewer::Go::Open {
                path,
                doc,
                viewport,
                notice,
            })) => {
                format = None;
                moving = None;
                target = path.to_string_lossy().into_owned();
                path_override = Some(path);
                pending = Some((doc, viewport, notice));
            }
            Err(e) => {
                eprintln!(
                    "leaf: the terminal failed ({e}). Your place and highlights up to now are saved."
                );
                return ExitCode::from(1);
            }
        }
    }
}
