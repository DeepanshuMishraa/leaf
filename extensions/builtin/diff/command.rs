//! Parse diff sources and show changes or saved comments.

use crate::{
    Feature::Diff, config, diff, diffview, github, margin, native::show_help, progress,
    progress::Store,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

pub fn diff(args: &[String]) -> ExitCode {
    if args[1..].iter().any(|arg| arg == "-h" || arg == "--help") {
        return show_help();
    }
    if args[0] == "comments" {
        comments_command(&args[1..])
    } else {
        diff_command(&args[1..])
    }
}

fn diff_command(args: &[String]) -> ExitCode {
    let (request, layout) = match diff_request(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("leaf: {message}");
            return ExitCode::from(2);
        }
    };
    let loaded = match request.load() {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    let failure = Rc::new(RefCell::new(None));
    let mut options = match diff_options(&loaded.key, failure.clone()) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(layout) = layout {
        options.layout = layout;
    }
    let result = diffview::run(loaded, options).map(|_| ());
    if let Some(message) = failure.borrow().as_ref() {
        eprintln!("leaf: {message}");
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "leaf: the terminal failed ({e}). Comments written up to now are saved when the store is writable."
            );
            ExitCode::from(1)
        }
    }
}

/// Lists saved review comments so an editor, script or agent can pick them up.
fn comments_command(args: &[String]) -> ExitCode {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => {
                eprintln!("leaf: unknown option {other}. Run `leaf comments --help` for usage.");
                return ExitCode::from(2);
            }
        }
    }
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    let comments = match store.load_all_diff_comments() {
        Ok(comments) => comments,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    if json {
        print!("{}", comments_json(&comments));
    } else if comments.is_empty() {
        println!("No comments.");
    } else {
        for keyed in &comments {
            let comment = &keyed.saved.comment;
            println!(
                "{}  {}  {}",
                comment.label(),
                comment.anchor.side.as_str(),
                comment.state.label()
            );
            println!("  {}", keyed.key);
            for line in comment.body.lines() {
                println!("  {line}");
            }
            println!();
        }
    }
    ExitCode::SUCCESS
}
pub(crate) fn comments_json(comments: &[progress::KeyedComment]) -> String {
    use std::fmt::Write as _;

    if comments.is_empty() {
        return "[]\n".to_owned();
    }
    let mut out = String::from("[\n");
    for (index, keyed) in comments.iter().enumerate() {
        let comment = &keyed.saved.comment;
        let _ = writeln!(out, "  {{");
        let _ = writeln!(out, "    \"key\": \"{}\",", github::json_escape(&keyed.key));
        let _ = writeln!(out, "    \"id\": {},", keyed.saved.id);
        let _ = writeln!(
            out,
            "    \"file\": \"{}\",",
            github::json_escape(&comment.anchor.file)
        );
        let _ = writeln!(out, "    \"side\": \"{}\",", comment.anchor.side.as_str());
        let _ = writeln!(out, "    \"start_line\": {},", comment.anchor.start_line);
        let _ = writeln!(out, "    \"end_line\": {},", comment.anchor.end_line);
        let _ = writeln!(out, "    \"state\": \"{}\",", comment.state.as_str());
        let _ = writeln!(
            out,
            "    \"body\": \"{}\"",
            github::json_escape(&comment.body)
        );
        let comma = if index + 1 == comments.len() { "" } else { "," };
        let _ = writeln!(out, "  }}{comma}");
    }
    out.push_str("]\n");
    out
}

/// Opens the comment store and the comments saved for this diff. A store that
/// can't be opened only means comments last for this run. Settings that can't
/// be read stop the diff before it opens, as they stop the reader.
pub(crate) fn diff_options(
    key: &str,
    failure: Rc<RefCell<Option<String>>>,
) -> Result<diffview::Options, config::ConfigFailed> {
    let config = config::load_for(Diff)?;
    let mut options = diffview::Options {
        comments: Vec::new(),
        store: None,
        failure: failure.clone(),
        tabs: false,
        layout: diffview::Layout::Split,
        wrap: config.diff.wrap,
        auto_refresh: config.diff.auto_refresh,
        scrolloff: config.diff.scrolloff,
        ribbons: config.diff.ribbons,
        keys: config.keys,
        outline_width: config.outline.width,
        margin: margin::diff_margin(key, failure.clone()),
    };
    match Store::open(&progress::default_path()) {
        Ok(store) => {
            match store.load_diff_comments(key) {
                Ok(comments) => options.comments = comments,
                Err(e) => *failure.borrow_mut() = Some(e.to_string()),
            }
            match store.load_diff_layout() {
                Ok(layout) => options.layout = layout.unwrap_or_default(),
                Err(e) => *failure.borrow_mut() = Some(e.to_string()),
            }
            options.store = Some(store);
        }
        Err(e) => *failure.borrow_mut() = Some(e.to_string()),
    }
    // `[diff] layout` wins over the layout last used.
    if let Some(layout) = config.diff.layout {
        options.layout = layout;
    }
    Ok(options)
}

fn is_patch(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("diff") || extension.eq_ignore_ascii_case("patch")
        })
}

fn looks_like_range(spec: &str) -> bool {
    spec.contains("..") || spec.contains('~') || spec.contains('^') || spec == "@"
}

fn set_origin(
    slot: &mut Option<diff::Origin>,
    origin: diff::Origin,
    what: &str,
) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!(
            "{what} can't be combined with another diff source. Use one of a path, a range, a patch file or a GitHub link."
        ));
    }
    *slot = Some(origin);
    Ok(())
}

/// Parses `leaf diff` arguments into a request, discovering the repository and
/// making paths relative to its root, and the layout to open it in.
pub(crate) fn diff_request(
    args: &[String],
) -> Result<(diff::Request, Option<diffview::Layout>), String> {
    let mut origin: Option<diff::Origin> = None;
    let mut layout = None;
    let mut base: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut options = true;
    let mut at = 0;
    while at < args.len() {
        let arg = &args[at];
        at += 1;
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg.starts_with('-') {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            let value = |at: &mut usize| -> Result<String, String> {
                if let Some(value) = inline.clone() {
                    return Ok(value);
                }
                let value = args.get(*at).cloned().ok_or_else(|| {
                    format!("{flag} needs a value, such as `{flag} main`. See `leaf diff --help`.")
                })?;
                *at += 1;
                Ok(value)
            };
            match flag {
                "--unstaged" | "-u" => set_origin(&mut origin, diff::Origin::Unstaged, flag)?,
                "--staged" | "-s" => {
                    set_origin(&mut origin, diff::Origin::Staged, "--staged")?;
                }
                "--branch" | "-b" => {
                    set_origin(&mut origin, diff::Origin::Branch { base: None }, "--branch")?;
                }
                "--inline" | "-i" => layout = Some(diffview::Layout::Inline),
                "--base" => base = Some(value(&mut at)?),
                "--range" | "-r" => {
                    let spec = value(&mut at)?;
                    set_origin(&mut origin, diff::Origin::Range { spec }, "--range")?;
                }
                "--patch" => {
                    let path = value(&mut at)?;
                    set_origin(
                        &mut origin,
                        diff::Origin::Patch {
                            path: PathBuf::from(path),
                        },
                        "--patch",
                    )?;
                }
                other => {
                    return Err(format!(
                        "Unknown option {other}. Run `leaf diff --help` for the options."
                    ));
                }
            }
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            if github::Resource::parse_url(arg).is_none() {
                return Err(github::GithubFailed::NotForge { url: arg.clone() }.to_string());
            }
            set_origin(&mut origin, diff::Origin::Github { url: arg.clone() }, arg)?;
            continue;
        }
        let path = Path::new(arg);
        if path.is_file() && is_patch(path) {
            set_origin(
                &mut origin,
                diff::Origin::Patch {
                    path: path.to_owned(),
                },
                arg,
            )?;
            continue;
        }
        if looks_like_range(arg) {
            set_origin(&mut origin, diff::Origin::Range { spec: arg.clone() }, arg)?;
            continue;
        }
        paths.push(arg.clone());
    }

    if let Some(base) = base {
        match origin {
            None => origin = Some(diff::Origin::Branch { base: Some(base) }),
            Some(diff::Origin::Branch { base: None }) => {
                origin = Some(diff::Origin::Branch { base: Some(base) })
            }
            Some(_) => {
                return Err(format!(
                    "--base {base} can't be combined with another diff source. Use it alone or with --branch."
                ));
            }
        }
    }

    let cwd = std::env::current_dir().unwrap_or_default();
    // A patch file or a link needs no repository, so a failure to read one is
    // kept until something asks for it.
    let mut unreadable = None;
    let mut discover = |start: &Path| match diff::Repo::discover(start) {
        Ok(repo) => Some(repo),
        Err(diff::DiffFailed::NotRepo { .. }) => None,
        Err(e) => {
            unreadable = Some(e.to_string());
            None
        }
    };
    let repo = paths
        .first()
        .and_then(|path| discover(Path::new(path)))
        .or_else(|| discover(&cwd));
    let no_repo = |path: &Path| {
        unreadable.clone().unwrap_or_else(|| {
            diff::DiffFailed::NotRepo {
                path: path.to_owned(),
            }
            .to_string()
        })
    };

    // A name that isn't on disk may still be a branch or commit.
    let mut files = Vec::new();
    for path in paths {
        if Path::new(&path).exists() {
            let repo = repo.as_ref().ok_or_else(|| no_repo(Path::new(&path)))?;
            let canonical = std::fs::canonicalize(&path).map_err(|e| {
                format!(
                    "Could not read {path} ({e}). Check that it exists and is readable, then try again."
                )
            })?;
            let inside = canonical.strip_prefix(&repo.root).map_err(|_| {
                format!(
                    "{path} is outside the repository at {}. Run leaf diff from inside the repository, or point it at a path in the same repository.",
                    repo.root.display()
                )
            })?;
            let relative = inside.to_string_lossy().replace('\\', "/");
            if !relative.is_empty() {
                files.push(relative);
            }
            continue;
        }
        if let Some(repo) = &repo
            && repo.has_rev(&path)
        {
            set_origin(
                &mut origin,
                diff::Origin::Range { spec: path.clone() },
                &path,
            )?;
            continue;
        }
        if repo.is_none()
            && let Some(cause) = &unreadable
        {
            return Err(cause.clone());
        }
        return Err(format!(
            "{path} is not a file, a directory, a revision in this repository, or a GitHub link. Check the path, or pass a revision with `--range {path}`."
        ));
    }

    let origin = origin.unwrap_or(diff::Origin::Working);
    let local = matches!(
        origin,
        diff::Origin::Working
            | diff::Origin::Unstaged
            | diff::Origin::Staged
            | diff::Origin::Branch { .. }
            | diff::Origin::Range { .. }
    );
    if local && repo.is_none() {
        return Err(no_repo(&cwd));
    }
    Ok((
        diff::Request {
            origin,
            repo,
            paths: files,
        },
        layout,
    ))
}
