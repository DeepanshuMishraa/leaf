//! The first-party registry. Only these providers can claim commands and open files automatically.

use std::path::Path;
use std::sync::OnceLock;

use crate::{Dispatcher, audio, database, docs, extstore, is_url, model, office, pg, picture};

static LINKED: OnceLock<Option<Dispatcher>> = OnceLock::new();

pub fn init(linked: Option<Dispatcher>) {
    let _ = LINKED.set(linked);
}

pub fn linked() -> Option<Dispatcher> {
    LINKED.get().copied().flatten()
}

macro_rules! registry {
    ($($variant:ident: $id:literal, $description:literal, [$($command:literal),*];)*) => {
        #[derive(Debug, Clone, Copy, Eq, PartialEq)]
        pub enum Feature { $($variant,)* }

        pub const ALL: &[Feature] = &[$(Feature::$variant,)*];

        impl Feature {
            pub fn id(self) -> &'static str {
                match self { $(Self::$variant => $id,)* }
            }

            pub fn description(self) -> &'static str {
                match self { $(Self::$variant => $description,)* }
            }

            pub fn commands(self) -> &'static [&'static str] {
                match self { $(Self::$variant => &[$($command),*],)* }
            }
        }
    }
}

registry! {
    Reader: "reader", "Read text, source, Markdown, HTML, reStructuredText, PDF and EPUB", ["font"];
    Docs: "docs", "Look up manuals and search their topics", ["docs"];
    Web: "web", "Read web articles and linked publications", [];
    Pictures: "pictures", "Open pictures, zoom and browse their folder", [];
    Aloud: "aloud", "Read aloud and choose a voice", ["voice", "voices"];
    Translate: "translate", "Translate the current page", [];
    Office: "office", "Read Word documents and PowerPoint slides", [];
    Sheets: "sheets", "Browse spreadsheets and edit CSV and TSV files", [];
    Sqlite: "sqlite", "Inspect SQLite databases and run read-only queries", [];
    Postgres: "postgres", "Browse PostgreSQL databases and run read-only queries", [];
    Audio: "audio", "Play local audio or search for music", ["play"];
    Models: "models", "Open 3D models in a graphics terminal", [];
    Board: "board", "Draw and export whiteboards", ["board", "whiteboard"];
    Git: "git", "Stage, review and commit changes in a Git worktree", ["git"];
    Diff: "diff", "Inspect patches and saved comments", ["diff", "comments"];
    Pr: "pr", "Browse pull requests and issues", ["pr", "mr"];
    Plan: "plan", "Review an agent's plan block by block", ["plan"];
    Review: "review", "Send file-by-file feedback to an agent", ["review"];
    Agents: "agents", "Set up agents, choose a pane and send questions", ["agents","agent","ask","hook","hooks","skills","skill"];
    Sponsors: "sponsors", "Show the people who sponsor Leaf", ["sponsor","sponsors"];
    Browser: "browser", "Open Terminal Browser or WebKit", ["browser"];
    Design: "design", "Create, inspect and review design canvases", ["design"];
    Sim: "sim", "Open and drive iOS and Android simulators", ["sim", "simulator"];
}

use Feature::*;

pub fn find(id: &str) -> Option<Feature> {
    ALL.iter().copied().find(|f| f.id() == id)
}

pub fn command(name: &str) -> Option<Feature> {
    ALL.iter().copied().find(|f| f.commands().contains(&name))
}

pub fn reserved(id: &str) -> bool {
    find(id).is_some()
        || command(id).is_some()
        || matches!(
            id,
            "config"
                | "ui"
                | "open"
                | "help"
                | "rex"
                | "plugin"
                | "extension"
                | "version"
                | "upgrade"
                | "update"
                | "core"
                | "standard"
                | "custom"
        )
}

/// Refuses a new extension that takes a reserved name.
pub fn check_name(id: &str) -> Result<(), String> {
    if reserved(id) {
        return Err(format!(
            "`{id}` is reserved by Leaf. Choose a different extension ID."
        ));
    }
    Ok(())
}

impl Feature {
    pub fn opens_files(self) -> bool {
        self.open_example().is_some()
    }

    pub fn open_example(self) -> Option<&'static str> {
        Some(match self {
            Reader => "book.pdf",
            Docs => "docs:https://example.org/manual",
            Web => "https://example.org/article",
            Pictures => "picture.png",
            Office => "report.docx",
            Sheets => "workbook.xlsx",
            Sqlite => "data.sqlite",
            Postgres => "--database-url",
            Models => "--model scene.glb",
            Audio => "song.mp3",
            _ => return None,
        })
    }

    pub fn provider(self) -> Feature {
        match self {
            Docs | Web | Pictures | Aloud | Translate => Reader,
            _ => self,
        }
    }

    /// Whether `args`, as dispatched to this feature, open something a
    /// terminal may start again after it restarts (see `resume`). A feature
    /// resumes by default. It opts out commands an agent waits on, which
    /// would come back without the agent, and commands that change
    /// something, which shouldn't run twice.
    pub fn resumes(self, args: &[String]) -> bool {
        let command = args.first().map(String::as_str);
        let sub = args.get(1).map(String::as_str);
        match self {
            Review | Plan | Agents => false,
            Reader | Aloud => !matches!(command, Some("font" | "voice")),
            Board => !args.iter().any(|arg| arg == "--export"),
            Git => !matches!(
                sub,
                Some("status" | "handoff" | "propose" | "__todo" | "__message")
            ),
            Browser => command == Some("browser") && !matches!(sub, Some("setup" | "bar")),
            Design => !matches!(sub, Some("new" | "check" | "tree" | "comments" | "shot")),
            Sim => sub == Some("open"),
            _ => true,
        }
    }

    pub fn supported(self) -> bool {
        match self {
            Sim => cfg!(target_os = "macos"),
            Models => cfg!(any(target_os = "macos", target_os = "linux")),
            _ => true,
        }
    }

    pub fn linked(self) -> bool {
        LINKED.get().is_none_or(Option::is_some) && (self != Models || cfg!(feature = "models"))
    }

    pub fn enabled(self) -> bool {
        extstore::local().is_ok_and(|state| state.enabled(self))
    }

    pub fn require(self) -> Result<(), String> {
        if !self.supported() {
            return Err(match self {
                Sim => "`leaf sim` runs on macOS only. Open a session on a Mac host and run `leaf sim open` there.",
                _ => "3D models need Linux or macOS 13 or later.",
            }.into());
        }
        let state = extstore::local()?;
        if !state.installed(self) {
            let name = if self == Models {
                "the 3D model viewer"
            } else {
                self.id()
            };
            return Err(format!(
                "{name} isn't installed. Run `leaf extension install {}`.",
                self.id()
            ));
        }
        if !state.enabled(self) {
            return Err(format!(
                "{} is disabled. Run `leaf extension enable {}`.",
                self.id(),
                self.id()
            ));
        }
        Ok(())
    }
}

pub fn target(name: &str) -> Feature {
    if pg::recognizes(name) {
        return Postgres;
    }
    if docs::recent_url(name).is_some() {
        return Docs;
    }
    if is_url(name) {
        return Web;
    }
    file(Path::new(name))
}

pub fn file(path: &Path) -> Feature {
    if database::recognizes(path) {
        return Sqlite;
    }
    if model::recognizes(path) {
        return Models;
    }
    if audio::is_audio(path) {
        return Audio;
    }
    if picture::is_picture(path) {
        return Pictures;
    }
    match office::Kind::of(path) {
        Some(office::Kind::Sheets) => Sheets,
        Some(_) => Office,
        None => Reader,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn views_resume_but_agent_commands_and_changes_do_not() {
        for (feature, line) in [
            (Reader, "open notes.md"),
            (Docs, "docs --here rust"),
            (Diff, "diff --staged"),
            (Pr, "pr 12"),
            (Pr, "mr 12"),
            (Git, "git"),
            (Board, "board sketch.excalidraw"),
            (Browser, "browser https://example.org"),
            (Design, "design page.leaf"),
            (Sim, "sim open 1234"),
            (Sqlite, "open data.sqlite"),
        ] {
            assert!(feature.resumes(&words(line)), "{line}");
        }
        for (feature, line) in [
            (Review, "review --wait"),
            (Plan, "plan plan.md"),
            (Agents, "agent setup"),
            (Reader, "font select plex"),
            (Board, "board sketch.excalidraw --export sketch.png"),
            (Git, "git status"),
            (Browser, "browser setup"),
            (Design, "design new page.leaf"),
            (Design, "design shot page.leaf --canvas -o out.png"),
            (Sim, "sim tap @e3"),
        ] {
            assert!(!feature.resumes(&words(line)), "{line}");
        }
    }

    #[test]
    fn every_extension_and_command_has_one_owner() {
        for &feature in ALL {
            assert_eq!(find(feature.id()), Some(feature));
            assert!(reserved(feature.id()));
            for cmd in feature.commands() {
                assert_eq!(command(cmd), Some(feature));
                assert!(reserved(cmd));
            }
        }
        assert!(!reserved("clock"));
    }

    #[test]
    fn mr_is_another_name_for_pr() {
        assert_eq!(command("mr"), Some(Pr));
        assert_eq!(command("pr"), Some(Pr));
    }

    #[test]
    fn docs_is_a_picker_target_even_without_other_viewers() {
        let mut state = extstore::State::default();
        state.change_profile("custom").unwrap();
        assert!(!crate::picker::available(&state));
        state.toggle("docs", true).unwrap();
        assert!(crate::picker::available(&state));
        assert!(!state.enabled(Reader));
        assert_eq!(target(Docs.open_example().unwrap()), Docs);
    }

    #[test]
    fn the_picker_and_direct_open_agree_on_misnamed_sqlite_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        for (header, expected) in [("SQLite format 3\0", Sqlite), ("%PDF-1.7", Reader)] {
            std::fs::write(&path, header).unwrap();
            assert_eq!(file(&path), expected);
            assert_eq!(target(path.to_str().unwrap()), expected);
        }
    }

    #[test]
    fn automatic_model_dispatch_leaves_music_and_ambiguous_files_in_reader() {
        assert_eq!(file(Path::new("scene.GlB")), Models);
        for name in ["data.raw", "notes.X", "mesh.xml"] {
            assert_eq!(file(Path::new(name)), Reader, "{name}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reel.ABC");
        for (header, expected) in [
            (&b"X:1\nK:D\nDFA"[..], Reader),
            (b"Ogawa", Models),
            (b"\x89HDF\r\n\x1a\n", Models),
        ] {
            std::fs::write(&path, header).unwrap();
            assert_eq!(file(&path), expected);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn only_ogre_mesh_xml_opens_in_models() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.mesh.XML");
        for xml in [
            "<settings/>",
            "<!-- <mesh><submeshes> --> <settings/>",
            "<mesh><settings/></mesh>",
            "<mesh><settings><submeshes></submeshes></settings></mesh>",
            "<mesh>",
        ] {
            std::fs::write(&path, xml).unwrap();
            assert_eq!(file(&path), Reader, "{xml}");
        }
        for xml in [
            "<?xml version=\"1.0\"?>\n<mesh>\n  <submeshes><submesh/></submeshes></mesh>",
            "<mesh><!-- vertices --><sharedgeometry vertexcount=\"3\"></sharedgeometry></mesh>",
            "<mesh><submeshnames><submeshname name=\"body\" index=\"0\"/></submeshnames><submeshes><submesh/></submeshes></mesh>",
            "<mesh><skeletonlink name=\"rig\"/><sharedgeometry vertexcount=\"3\"></sharedgeometry></mesh>",
        ] {
            std::fs::write(&path, xml).unwrap();
            assert_eq!(file(&path), Models, "{xml}");
        }
        let late = format!(
            "<mesh><submeshnames>{}</submeshnames><submeshes></submeshes></mesh>",
            "x".repeat(64 * 1024)
        );
        std::fs::write(&path, late).unwrap();
        assert_eq!(file(&path), Reader);
    }

    #[cfg(unix)]
    #[test]
    fn model_detection_does_not_wait_for_a_fifo_writer() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["trap.mesh.xml", "trap.abc"] {
            let path = dir.path().join(name);
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(file(&path)).unwrap());
            assert_eq!(
                rx.recv_timeout(std::time::Duration::from_secs(2)),
                Ok(Reader)
            );
        }
    }

    #[test]
    fn the_most_specific_handler_wins_without_running_a_plugin() {
        for (name, feature) in [
            ("clock", Reader),
            ("test.pdf", Reader),
            ("./x.Mp3", Audio),
            ("postgresql://localhost/db.mp3", Postgres),
            ("https://example.org/test.obj", Web),
            ("docs:https://example.org", Docs),
            ("x.obj", Models),
            ("x.docx", Office),
            ("x.XLSX", Sheets),
            ("./image.png", Pictures),
            ("data.sqlite", Sqlite),
        ] {
            assert_eq!(target(name), feature, "{name}");
        }
        assert_eq!(command("whiteboard"), Some(Board));
    }
}
