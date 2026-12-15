//! Run `leaf docs` from a home directory with no project or external network.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

fn leaf(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_leaf"));
    command
        .current_dir(home)
        .env("HOME", home)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"));
    for name in ["REX_SESSION", "REX_BLOCK", "HERDR_ENV", "TMUX", "TMUX_PANE"] {
        command.env_remove(name);
    }
    command
}

#[test]
fn docs_is_discoverable_and_a_missing_name_or_non_web_url_is_not_a_file() {
    let home = tempfile::tempdir().unwrap();
    for args in [&["--help"][..], &["docs", "--help"]] {
        let output = leaf(home.path()).args(args).output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("leaf docs"));
    }
    for args in [
        &["docs"][..],
        &["docs", "file:///tmp/README.md"],
        &["docs", "--unknown"],
    ] {
        let output = leaf(home.path()).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("leaf docs"));
    }
}

fn manual(
    requests: usize,
    respond: fn(&str) -> (&'static str, &'static str, &'static str),
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for _ in 0..requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(&stream);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            paths.push(line.split_whitespace().nth(1).unwrap().to_owned());
            loop {
                line.clear();
                if input.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let (status, headers, body) = respond(paths.last().unwrap());
            write!(stream, "HTTP/1.1 {status}\r\n{headers}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        }
        paths
    });
    (origin, server)
}

#[test]
fn a_redirected_manual_searches_its_navigation_and_keeps_the_destination_fragment() {
    let home = tempfile::tempdir().unwrap();
    let (origin, server) = manual(3, |path| match path {
        "/manual" => ("302 Found", "Location: /help/intro\r\n", ""),
        "/help/intro" => (
            "200 OK",
            "Content-Type: text/html\r\n",
            "<nav><a href='guide.md#bindings'>Key bindings</a></nav><main><p>Intro</p></main>",
        ),
        "/help/guide.md" => (
            "200 OK",
            "Content-Type: text/markdown\r\n",
            "# Guide\n\n## Bindings\n\nUse a map.",
        ),
        _ => ("404 Not Found", "", ""),
    });
    let output = leaf(home.path())
        .args(["docs", &format!("{origin}/manual"), "key", "bindings"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("{origin}/help/guide.md#bindings")
    );
    assert_eq!(
        server.join().unwrap(),
        ["/manual", "/help/intro", "/help/guide.md"]
    );
}

#[test]
fn each_redirect_can_replace_clear_or_inherit_the_section() {
    let home = tempfile::tempdir().unwrap();
    let (origin, server) = manual(7, |path| match path {
        "/start" => ("302 Found", "Location: /docs/intro#install\r\n", ""),
        "/docs/intro" => ("307 Temporary Redirect", "Location: guide\r\n", ""),
        "/clear" => ("301 Moved Permanently", "Location: /docs/guide#\r\n", ""),
        "/docs/guide" => (
            "200 OK",
            "Content-Type: text/markdown\r\n",
            "# Guide\n\n## Install",
        ),
        _ => ("404 Not Found", "", ""),
    });
    for (path, fragment) in [
        ("/start#old", "#install"),
        ("/docs/intro#original", "#original"),
        ("/clear#old", "#"),
    ] {
        let output = leaf(home.path())
            .args(["docs", &format!("{origin}{path}")])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("{origin}/docs/guide{fragment}")
        );
    }
    assert_eq!(
        server.join().unwrap(),
        [
            "/start",
            "/docs/intro",
            "/docs/guide",
            "/docs/intro",
            "/docs/guide",
            "/clear",
            "/docs/guide"
        ]
    );
}

#[cfg(unix)]
#[test]
fn tmux_opens_one_focused_docs_pane_and_preserves_the_query_as_data() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let tmux = home.path().join("tmux");
    std::fs::write(
        &tmux,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > args\necho '%2'\n",
    )
    .unwrap();
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700)).unwrap();
    let query = "neovim 'number' $(touch unexpected)";
    let output = leaf(home.path())
        .env("PATH", home.path())
        .env("TMUX", "test")
        .env("TMUX_PANE", "%1")
        .args(["docs", query])
        .output()
        .unwrap();
    assert!(output.status.success());
    let args = std::fs::read_to_string(home.path().join("args")).unwrap();
    assert!(args.starts_with("split-window\n-h\n") && args.contains("\n-t\n%1\n"));
    let words = shlex::split(args.lines().last().unwrap()).unwrap();
    assert_eq!(words[1..], ["docs", "--docs-pane", query]);
    assert!(!home.path().join("unexpected").exists());
}
