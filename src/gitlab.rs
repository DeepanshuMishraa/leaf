//! GitLab merge request reads through GraphQL: with `glab` when it can
//! answer, otherwise over HTTPS. `pr` routes GitLab items here.

use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::forgenet::{AGENT, MAX_JSON_BYTES, run_cli};
use crate::github;

const GLAB_TIMEOUT: Duration = Duration::from_secs(12);
pub(crate) const READ_ONLY: &str =
    "GitLab is read-only in leaf. Open this page in your browser to make changes.";

#[derive(Debug, Clone, thiserror::Error)]
pub enum GitLabFailed {
    #[error("Sign in to see your merge requests on {host}. {next}{said}")]
    SignIn {
        host: String,
        next: String,
        said: String,
    },
    #[error("{what} isn't on {host}, or you can't see it. {next}{said}")]
    Missing {
        host: String,
        what: String,
        next: String,
        said: String,
    },
    #[error("GitLab at {host} returned HTTP {status}. {next}{said}")]
    Http {
        host: String,
        status: u16,
        next: String,
        said: String,
    },
    #[error(
        "Could not reach GitLab at {host} ({cause}). Check the connection, then try again.{said}"
    )]
    Read {
        host: String,
        cause: String,
        said: String,
    },
    #[error(
        "GitLab at {host} doesn't know something leaf asks for ({cause}). Leaf needs GitLab 17.4 or later. Open the page in your browser.{said}"
    )]
    TooOld {
        host: String,
        cause: String,
        said: String,
    },
    #[error(
        "GitLab at {host} answered with something leaf couldn't read ({cause}). Open the page in your browser to check it.{said}"
    )]
    Unreadable {
        host: String,
        cause: String,
        said: String,
    },
}

/// How to sign in to `host`. `trusted` is whether leaf would use a sign-in there.
fn sign_in(host: &str, trusted: bool) -> String {
    let token = "set GITLAB_TOKEN to a token with `read_api`";
    // `glab` takes neither a port nor an IPv6 address as a host.
    let glab = !host.contains(':');
    match (trusted, glab) {
        (false, true) => format!(
            "If this is your GitLab, set GITLAB_HOST to {host}. Then sign in with `glab auth login --hostname {host}`, or {token}."
        ),
        (false, false) => {
            format!("If this is your GitLab, set GITLAB_HOST to {host}. Then {token}.")
        }
        (true, true) => format!("Run `glab auth login --hostname {host}`, or {token}."),
        (true, false) => {
            format!("To sign in, {token}. `glab` can't use a host with a port or an IPv6 address.")
        }
    }
}

struct Client {
    host: String,
    base: String,
    token: Option<String>,
    glab: bool,
}

struct Answer {
    data: Value,
    /// Who the answer is for; `None` when signed out.
    me: Option<String>,
    /// Why `glab` didn't answer, to add to a later failure.
    said: String,
}

#[derive(Debug, PartialEq)]
enum Next {
    Use(Value),
    AskApi(String),
}

/// What to do with `glab`'s answer. A signed-out `glab` still reads public
/// projects, so its answer stands unless leaf has a token to do better.
fn after_glab(answer: Result<Value, String>, has_token: bool) -> Next {
    match answer {
        Ok(json) if has_token && json["data"]["currentUser"].is_null() => {
            Next::AskApi("it isn't signed in to this host".to_owned())
        }
        Ok(json) => Next::Use(json),
        Err(cause) => Next::AskApi(cause),
    }
}

fn glab_args(host: &str, query: &str, variables: &[(&str, &str)]) -> Vec<String> {
    let mut args: Vec<String> = ["api", "graphql", "--hostname", host]
        .map(str::to_owned)
        .to_vec();
    for (name, value) in std::iter::once(&("query", query)).chain(variables) {
        args.extend(["--raw-field".to_owned(), format!("{name}={value}")]);
    }
    args
}

/// `glab`'s own words on one line, without the banner around them.
fn glab_cause(stderr: &str) -> String {
    let words: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && *line != "ERROR")
        .collect();
    if words.is_empty() {
        "it gave no reason".to_owned()
    } else {
        words.join(" ")
    }
}

impl Client {
    fn new(host: &str) -> Self {
        Self::for_host(
            host,
            github::gitlab_trusts(host),
            github::glab_installed(),
            github::gitlab_token(host),
        )
    }

    /// A client for `host`. Neither `glab` nor the token goes to a host leaf
    /// doesn't trust, and `glab` can't sign in to a host with a port or an
    /// IPv6 address, so those get the token only.
    fn for_host(host: &str, trusted: bool, glab_installed: bool, token: Option<String>) -> Self {
        Self {
            host: host.to_owned(),
            base: format!("https://{host}"),
            token: token.filter(|_| trusted),
            glab: glab_installed && trusted && !host.contains(':'),
        }
    }

    fn sign_in(&self) -> String {
        sign_in(&self.host, github::gitlab_trusts(&self.host))
    }

    fn unreadable(&self, cause: impl ToString, said: &str) -> GitLabFailed {
        GitLabFailed::Unreadable {
            host: self.host.clone(),
            cause: cause.to_string(),
            said: said.to_owned(),
        }
    }

    fn ask(&self, query: &str, variables: &[(&str, &str)]) -> Result<Answer, GitLabFailed> {
        let mut said = String::new();
        if self.glab {
            match after_glab(self.over_glab(query, variables), self.token.is_some()) {
                Next::Use(json) => return self.answer(json, said),
                Next::AskApi(cause) => said = format!(" `glab` said: {cause}"),
            }
        }
        let json = self.over_http(query, variables, &said)?;
        self.answer(json, said)
    }

    fn over_glab(&self, query: &str, variables: &[(&str, &str)]) -> Result<Value, String> {
        let mut command = Command::new("glab");
        command
            .args(glab_args(&self.host, query, variables))
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        let output = run_cli(command, GLAB_TIMEOUT, MAX_JSON_BYTES)?;
        if !output.status.success() {
            return Err(glab_cause(&String::from_utf8_lossy(&output.stderr)));
        }
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
    }

    fn over_http(
        &self,
        query: &str,
        variables: &[(&str, &str)],
        said: &str,
    ) -> Result<Value, GitLabFailed> {
        let read = |cause: ureq::Error| GitLabFailed::Read {
            host: self.host.clone(),
            cause: cause.to_string(),
            said: said.to_owned(),
        };
        let variables: serde_json::Map<String, Value> = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();
        let body = json!({"query": query, "variables": variables}).to_string();
        let mut request = AGENT
            .post(&format!("{}/api/graphql", self.base))
            .header("user-agent", "leaf-reader")
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(token) = &self.token {
            request = request.header("private-token", token);
        }
        let mut response = request.send(body.as_str()).map_err(read)?;
        let status = response.status().as_u16();
        if status != 200 {
            let next = match status {
                300..=399 => {
                    "Use the server's final HTTPS address in the link or remote. Leaf doesn't follow API redirects.".to_owned()
                }
                401 | 403 if self.token.is_some() => {
                    "Check that GITLAB_TOKEN is current and has `read_api`.".to_owned()
                }
                401 | 403 => self.sign_in(),
                429 => "Wait a minute, then reload.".to_owned(),
                _ => "Try again in a moment.".to_owned(),
            };
            return Err(GitLabFailed::Http {
                host: self.host.clone(),
                status,
                next,
                said: said.to_owned(),
            });
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_JSON_BYTES)
            .read_to_vec()
            .map_err(read)?;
        serde_json::from_slice(&bytes).map_err(|e| self.unreadable(e, said))
    }

    fn answer(&self, mut json: Value, said: String) -> Result<Answer, GitLabFailed> {
        if let Some(error) = json["errors"].get(0) {
            let cause = error["message"].as_str().unwrap_or("no reason").to_owned();
            let old = matches!(
                error["extensions"]["code"].as_str(),
                Some("undefinedField" | "argumentNotAccepted" | "undefinedType")
            );
            return Err(if old {
                GitLabFailed::TooOld {
                    host: self.host.clone(),
                    cause,
                    said,
                }
            } else {
                self.unreadable(cause, &said)
            });
        }
        let data = json.get_mut("data").map(Value::take).unwrap_or_default();
        if !data.is_object() {
            return Err(self.unreadable("it holds no data", &said));
        }
        let me = data["currentUser"]["username"].as_str().map(str::to_owned);
        Ok(Answer { data, me, said })
    }
}

/// Your username on `host`, or `None` when signed out.
pub(crate) fn viewer(host: &str) -> Result<Option<String>, GitLabFailed> {
    Ok(Client::new(host)
        .ask("{ currentUser { username } }", &[])?
        .me)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// Answers each request in turn, and returns the requests it read.
    fn mock(
        answers: Vec<(&'static str, String)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            answers
                .into_iter()
                .map(|(status, body)| {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let mut request = String::new();
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap();
                        }
                        request.push_str(&line);
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                    }
                    let mut sent = vec![0; length];
                    reader.read_exact(&mut sent).unwrap();
                    request.push_str(&String::from_utf8(sent).unwrap());
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    request
                })
                .collect()
        });
        (base, thread)
    }

    fn client(base: String, token: Option<&str>) -> Client {
        Client {
            host: "gitlab.example.com".into(),
            base,
            token: token.map(str::to_owned),
            glab: false,
        }
    }

    fn failure(status: &'static str, body: &str) -> GitLabFailed {
        let (base, thread) = mock(vec![(status, body.to_owned())]);
        let failed = client(base, Some("fixture-token"))
            .ask("{ currentUser { username } }", &[])
            .err()
            .expect("a failure");
        thread.join().unwrap();
        failed
    }

    #[test]
    fn a_query_posts_its_variables_and_the_token() {
        let body = json!({"data": {"currentUser": {"username": "ann"}}}).to_string();
        let (base, thread) = mock(vec![("200 OK", body)]);
        let answer = client(base, Some("fixture-token"))
            .ask("query($project: ID!) { x }", &[("project", "g/p\"}")])
            .unwrap();
        assert_eq!(answer.me.as_deref(), Some("ann"));
        let request = thread.join().unwrap().remove(0);
        assert!(request.starts_with("POST /api/graphql HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("private-token: fixture-token\r\n")
        );
        let sent: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(sent["query"], "query($project: ID!) { x }");
        assert_eq!(sent["variables"], json!({"project": "g/p\"}"}));
    }

    #[test]
    fn a_query_without_a_token_sends_no_credential() {
        let (base, thread) = mock(vec![(
            "200 OK",
            json!({"data": {"currentUser": null}}).to_string(),
        )]);
        let answer = client(base, None).ask("{ x }", &[]).unwrap();
        assert_eq!(answer.me, None);
        let request = thread.join().unwrap().remove(0).to_ascii_lowercase();
        assert!(!request.contains("private-token") && !request.contains("authorization"));
    }

    #[test]
    fn each_failure_says_what_to_do_next() {
        let refused = failure(
            "401 Unauthorized",
            r#"{"errors":[{"message":"Invalid token"}]}"#,
        );
        assert!(refused.to_string().contains("GITLAB_TOKEN"), "{refused}");
        let limited = failure("429 Too Many Requests", "");
        assert!(limited.to_string().contains("Wait a minute"), "{limited}");
        // A redirect is reported and not followed, so the token stays here.
        let moved = failure("302 Found\r\nLocation: https://elsewhere.invalid/", "");
        assert!(moved.to_string().contains("final HTTPS address"), "{moved}");
    }

    #[test]
    fn a_server_that_lacks_a_field_is_said_to_be_too_old() {
        for code in ["undefinedField", "argumentNotAccepted"] {
            let body = json!({"errors": [{
                "message": "Field 'closedAt' doesn't exist on type 'MergeRequest'",
                "extensions": {"code": code}
            }]});
            let old = failure("200 OK", &body.to_string());
            assert!(matches!(old, GitLabFailed::TooOld { .. }));
            assert!(old.to_string().contains("GitLab 17.4"), "{old}");
        }
        let other = failure(
            "200 OK",
            r#"{"errors":[{"message":"Timeout on validation"}]}"#,
        );
        assert!(matches!(other, GitLabFailed::Unreadable { .. }));
        assert!(
            other.to_string().contains("Timeout on validation"),
            "{other}"
        );
    }

    #[test]
    fn a_sign_in_page_instead_of_an_answer_is_reported() {
        for body in ["<html><title>Sign in</title></html>", "[]", "{}"] {
            let page = failure("200 OK", body);
            assert!(matches!(page, GitLabFailed::Unreadable { .. }), "{page}");
        }
    }

    #[test]
    fn the_api_is_asked_when_glab_fails_or_is_signed_out() {
        let signed_in = json!({"data": {"currentUser": {"username": "ann"}}});
        let signed_out = json!({"data": {"currentUser": null}});
        assert_eq!(
            after_glab(Ok(signed_in.clone()), true),
            Next::Use(signed_in)
        );
        // Without a token the API knows no more than a signed-out glab.
        assert_eq!(
            after_glab(Ok(signed_out.clone()), false),
            Next::Use(signed_out.clone())
        );
        assert!(matches!(after_glab(Ok(signed_out), true), Next::AskApi(_)));
        assert_eq!(
            after_glab(Err("401 Unauthorized".into()), false),
            Next::AskApi("401 Unauthorized".into())
        );
    }

    #[test]
    fn glab_gets_the_host_and_each_value_as_its_own_argument() {
        assert_eq!(
            glab_args("gitlab.example.com", "{ x }", &[("project", "g/p")]),
            [
                "api",
                "graphql",
                "--hostname",
                "gitlab.example.com",
                "--raw-field",
                "query={ x }",
                "--raw-field",
                "project=g/p",
            ]
        );
    }

    #[test]
    fn glab_errors_are_told_on_one_line() {
        assert_eq!(
            glab_cause("\n   ERROR  \n\n  Get \"https://x\": timed out\n"),
            "Get \"https://x\": timed out"
        );
        assert_eq!(glab_cause("  \n"), "it gave no reason");
    }

    #[test]
    fn sign_in_advice_fits_the_host() {
        let named = sign_in("gitlab.example.com", true);
        assert!(named.contains("glab auth login --hostname gitlab.example.com"));
        // glab refuses a host with a port.
        let port = sign_in("gitlab.example.com:8443", true);
        assert!(port.contains("GITLAB_TOKEN") && !port.contains("glab auth login"));
        let unknown = sign_in("code.example.com", false);
        assert!(unknown.contains("GITLAB_HOST"), "{unknown}");
        // A host with a port or an IPv6 address gets the token advice only,
        // trusted or not, because glab can't be signed in to it.
        for host in ["code.example.com:8443", "[2001:db8::1]"] {
            let untrusted = sign_in(host, false);
            assert!(
                untrusted.contains(&format!("GITLAB_HOST to {host}")),
                "{untrusted}"
            );
            let trusted = sign_in(host, true);
            for advice in [untrusted, trusted] {
                assert!(advice.contains("GITLAB_TOKEN"), "{advice}");
                assert!(!advice.contains("glab auth login"), "{advice}");
            }
        }
    }

    #[test]
    fn glab_and_the_token_go_only_to_a_trusted_host() {
        let token = || Some("fixture-token".to_owned());
        // A host leaf doesn't trust gets neither, though both exist.
        let untrusted = Client::for_host("code.example.com", false, true, token());
        assert!(!untrusted.glab && untrusted.token.is_none());
        let trusted = Client::for_host("gitlab.example.com", true, true, token());
        assert!(trusted.glab && trusted.token.as_deref() == Some("fixture-token"));
        // glab isn't used when it isn't installed.
        assert!(!Client::for_host("gitlab.example.com", true, false, token()).glab);
        // glab refuses a port, so a host with one gets the token only.
        for host in ["gitlab.example.com:8443", "[2001:db8::1]"] {
            let ported = Client::for_host(host, true, true, token());
            assert!(!ported.glab && ported.token.is_some(), "{host}");
            assert_eq!(ported.base, format!("https://{host}"));
        }
    }
}
