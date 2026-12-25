//! GitLab merge request reads through GraphQL: with `glab` when it can
//! answer, otherwise over HTTPS. `pr` routes GitLab items here.

use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};

use crate::forgenet::{AGENT, MAX_JSON_BYTES, past_renewal, run_cli};
use crate::github;
use crate::pr::{
    self, Detail, Ended, Ending, Entry, Event, EventKind, Host, InlineComments, Kind, Mergeability,
    PrRef, Reviewer, SearchResults, State, Status, Verdict,
};
use crate::prmedia::{self, FILE_TIMEOUT};

pub(crate) mod joblog;
pub(crate) mod pipeline;

const GLAB_TIMEOUT: Duration = Duration::from_secs(12);
pub(crate) const READ_ONLY: &str =
    "GitLab is read-only in leaf. Open this page in your browser to make changes.";
pub(crate) const CAN_MERGE: &str = "GitLab says it can merge";
pub(crate) const BLOCKED: &str =
    "GitLab blocks merging. Check its approvals, threads, and pipelines.";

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
        "GitLab at {host} answered with more than 8 MiB, which is more than leaf reads. Open the page in your browser.{said}"
    )]
    TooBig { host: String, said: String },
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

/// How to sign in to `host`. `trusted` is whether leaf would use a sign-in
/// there, and `takes_token` whether that includes one from the environment.
fn sign_in(host: &str, trusted: bool, takes_token: bool) -> String {
    let token = if trusted && !takes_token {
        format!("name {host} in GITLAB_HOST and set GITLAB_TOKEN to a token with `read_api`")
    } else {
        "set GITLAB_TOKEN to a token with `read_api`".to_owned()
    };
    // `glab` takes neither a port nor an IPv6 address as a host.
    let glab = !host.contains(':');
    match (trusted, glab) {
        (false, true) => format!(
            "If this is your GitLab, name {host} in GITLAB_HOST. Then sign in with `glab auth login --hostname {host}`, or {token}."
        ),
        (false, false) => {
            format!("If this is your GitLab, name {host} in GITLAB_HOST. Then {token}.")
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
    /// Whether `glab` timed out or didn't start, not that it refused.
    glab_down: bool,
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
        // An error answer has no data either, so it is read before sign-in.
        Ok(json) if has_token && json["errors"].get(0).is_some() => Next::AskApi(
            json["errors"][0]["message"]
                .as_str()
                .unwrap_or("it gave an error")
                .to_owned(),
        ),
        Ok(json) if has_token && json["data"]["currentUser"].is_null() => {
            Next::AskApi("it isn't signed in to this host".to_owned())
        }
        Ok(json) => Next::Use(json),
        Err(cause) => Next::AskApi(cause),
    }
}

/// Why `glab` didn't answer, ahead of `note` and the advice. `glab_down` is
/// whether it didn't run or finish, which a second try can mend; a refused
/// sign-in it can't.
fn glab_lead(said: &str, glab_down: bool, note: &str) -> String {
    let retry = if glab_down { " Try again." } else { "" };
    match said.trim() {
        "" => String::new(),
        said => format!("{said}.{note}{retry} "),
    }
}

/// Why `glab` didn't answer, and what it said.
struct GlabFailed {
    cause: String,
    down: bool,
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

/// A header that signs a request in, and its value.
type Credential = (&'static str, String);

/// The sign-in `glab` wrote. GitLab takes an access token this way too.
fn bearer(said: &[u8]) -> Option<Credential> {
    let token = std::str::from_utf8(said).ok()?.trim();
    (!token.is_empty()).then(|| ("authorization", format!("Bearer {token}")))
}

/// Where a redirect leads, unless that gives up HTTPS.
fn moved_to(from: &str, location: &str) -> Option<String> {
    let from = url::Url::parse(from).ok()?;
    let to = from.join(location).ok()?;
    (to.scheme() == "https" || to.scheme() == from.scheme()).then(|| to.into())
}

/// What `glab` wrote, if it finished well.
fn run_glab(command: Command, timeout: Duration, limit: u64) -> Result<Vec<u8>, GlabFailed> {
    let output =
        run_cli(command, timeout, limit).map_err(|cause| GlabFailed { cause, down: true })?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(GlabFailed {
            cause: glab_cause(&String::from_utf8_lossy(&output.stderr)),
            down: false,
        })
    }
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

/// A file from the API, or its end.
struct Part {
    bytes: Vec<u8>,
    /// Whether there's more before it.
    cut: bool,
}

/// Why a file couldn't be read.
#[derive(Debug)]
enum FileFailed {
    /// There's no sign-in to ask with.
    SignedOut,
    Refused(u16),
    /// It was asked too often. It may say how long to wait.
    Throttled(Option<Duration>),
    TooBig,
    Read(String),
}

/// What the first of `sign_ins` that works reads. When none does and one was
/// asked too often, that's the answer, because it may say how long to wait.
fn first_read(
    sign_ins: impl Iterator<Item = Credential>,
    read: impl Fn(&Credential) -> Result<Part, FileFailed>,
) -> Result<Part, FileFailed> {
    let mut failed = FileFailed::SignedOut;
    for credential in sign_ins {
        match read(&credential) {
            Ok(part) => return Ok(part),
            Err(e) => {
                failed = match (failed, e) {
                    (FileFailed::Throttled(one), FileFailed::Throttled(two)) => {
                        FileFailed::Throttled(one.max(two))
                    }
                    (throttled @ FileFailed::Throttled(_), _) => throttled,
                    (_, e) => e,
                }
            }
        }
    }
    Err(failed)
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
    /// doesn't trust. [`github::gitlab_token`] has already kept the token to
    /// gitlab.com and the hosts in `GITLAB_HOST`. `glab` can't sign in to a
    /// host with a port or an IPv6 address, so those get the token only.
    fn for_host(host: &str, trusted: bool, glab_installed: bool, token: Option<String>) -> Self {
        Self {
            host: host.to_owned(),
            base: format!("https://{host}"),
            token: token.filter(|_| trusted),
            glab: glab_installed && trusted && !host.contains(':'),
        }
    }

    fn sign_in(&self) -> String {
        sign_in(
            &self.host,
            github::gitlab_trusts(&self.host),
            github::gitlab_token_allowed(&self.host),
        )
    }

    /// GitLab answers a page that isn't there and one you can't see the same.
    fn missing(&self, what: String, answer: &Answer) -> GitLabFailed {
        GitLabFailed::Missing {
            host: self.host.clone(),
            what,
            next: match &answer.me {
                Some(me) => format!("Check the link, and that {me} can open it."),
                None => format!(
                    "{}Check the link. If it's private, sign in. {}",
                    glab_lead(
                        &answer.said,
                        answer.glab_down,
                        " Leaf then asked without it, so a private project can look missing."
                    ),
                    self.sign_in()
                ),
            },
            said: if answer.me.is_some() {
                answer.said.clone()
            } else {
                String::new()
            },
        }
    }

    /// The failure for a list that needs a sign-in the answer didn't have.
    fn signed_out(&self, answer: &Answer) -> GitLabFailed {
        GitLabFailed::SignIn {
            host: self.host.clone(),
            next: format!(
                "{}{}",
                glab_lead(&answer.said, answer.glab_down, ""),
                self.sign_in()
            ),
            said: String::new(),
        }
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
        let mut glab_down = false;
        if self.glab {
            let found = past_renewal(
                || self.over_glab(query, variables),
                |failed| failed.cause.clone(),
            );
            glab_down = matches!(&found, Err(failed) if failed.down);
            match after_glab(found.map_err(|failed| failed.cause), self.token.is_some()) {
                Next::Use(json) => return self.answer(json, said, false),
                Next::AskApi(cause) => said = format!(" `glab` said: {cause}"),
            }
        }
        let json = self.over_http(query, variables, &said)?;
        self.answer(json, said, glab_down)
    }

    fn glab_call(&self, query: &str, variables: &[(&str, &str)]) -> Command {
        self.glab_with(glab_args(&self.host, query, variables))
    }

    fn glab_with(&self, args: impl IntoIterator<Item = String>) -> Command {
        let mut command = github::glab_for(&self.host);
        command.args(args).env("NO_COLOR", "1").stdin(Stdio::null());
        command
    }

    fn glab_token(&self) -> Command {
        self.glab_with(["config", "get", "token", "--host", &self.host].map(str::to_owned))
    }

    /// A file from the API, read signed in.
    fn file(&self, path: &str) -> Option<Vec<u8>> {
        self.signed(|credential| self.fetch(path, credential, None))
            .ok()
            .map(|part| part.bytes)
    }

    /// The last `most` bytes of a file from the API, read signed in. A server
    /// that has no ranges sends all of it, which is an error past `most`.
    fn tail(&self, path: &str, most: u64) -> Result<Part, FileFailed> {
        self.signed(|credential| self.fetch(path, credential, Some(most)))
    }

    /// Reads with `glab`'s sign-in when it has one, else with the token.
    /// `glab` doesn't fetch the file itself, because it sends an access token
    /// on to wherever GitLab redirects.
    fn signed(
        &self,
        read: impl Fn(&Credential) -> Result<Part, FileFailed>,
    ) -> Result<Part, FileFailed> {
        let stored = self
            .glab
            .then(|| run_glab(self.glab_token(), GLAB_TIMEOUT, MAX_JSON_BYTES).ok())
            .flatten()
            .and_then(|said| bearer(&said));
        let token = self.token.clone().map(|token| ("private-token", token));
        first_read([stored, token].into_iter().flatten(), read)
    }

    /// Reads a file, or its last `most` bytes, with one sign-in. GitLab may
    /// redirect to the storage that has it, which is asked without the sign-in.
    fn fetch(
        &self,
        path: &str,
        (name, value): &Credential,
        most: Option<u64>,
    ) -> Result<Part, FileFailed> {
        let broken = |cause: &dyn ToString| FileFailed::Read(cause.to_string());
        let get = |url: &str| {
            let request = AGENT
                .get(url)
                .config()
                .timeout_global(Some(FILE_TIMEOUT))
                .build()
                .header("user-agent", "leaf-reader");
            match most {
                Some(most) => request.header("range", format!("bytes=-{most}")),
                None => request,
            }
        };
        let url = format!("{}/api/v4/{path}", self.base);
        let mut response = get(&url)
            .header(*name, value)
            .call()
            .map_err(|e| broken(&e))?;
        let redirected = response.status().is_redirection();
        if redirected {
            let moved = response
                .headers()
                .get("location")
                .and_then(|location| moved_to(&url, location.to_str().ok()?))
                .ok_or_else(|| broken(&"it redirects to an address leaf doesn't follow"))?;
            response = get(&moved).call().map_err(|e| broken(&e))?;
        }
        let start = match response.status().as_u16() {
            200 => 0,
            // `bytes 12-19/20`
            206 if most.is_some() => response
                .headers()
                .get("content-range")
                .and_then(|range| {
                    range
                        .to_str()
                        .ok()?
                        .strip_prefix("bytes ")?
                        .split('-')
                        .next()
                })
                .and_then(|start| start.parse::<u64>().ok())
                .ok_or_else(|| broken(&"it doesn't say which part it sent"))?,
            // An empty file has no last bytes.
            416 if most.is_some() => {
                return Ok(Part {
                    bytes: Vec::new(),
                    cut: false,
                });
            }
            429 => {
                // How long storage asks to be left alone isn't about GitLab.
                let wait = response
                    .headers()
                    .get("retry-after")
                    .filter(|_| !redirected)
                    .and_then(|wait| wait.to_str().ok()?.trim().parse().ok())
                    .map(Duration::from_secs);
                return Err(FileFailed::Throttled(wait));
            }
            status => return Err(FileFailed::Refused(status)),
        };
        // `ureq` refuses a body that is exactly as long as its limit.
        let bytes = response
            .body_mut()
            .with_config()
            .limit(most.map_or(prmedia::MAX_BYTES, |most| most + 1))
            .read_to_vec()
            .map_err(|cause| match cause {
                ureq::Error::BodyExceedsLimit(_) => FileFailed::TooBig,
                other => broken(&other),
            })?;
        Ok(Part {
            bytes,
            cut: start > 0,
        })
    }

    fn over_glab(&self, query: &str, variables: &[(&str, &str)]) -> Result<Value, GlabFailed> {
        let answer = run_glab(
            self.glab_call(query, variables),
            GLAB_TIMEOUT,
            MAX_JSON_BYTES,
        )?;
        serde_json::from_slice(&answer).map_err(|e| GlabFailed {
            cause: e.to_string(),
            down: false,
        })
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
            .map_err(|cause| match cause {
                ureq::Error::BodyExceedsLimit(_) => GitLabFailed::TooBig {
                    host: self.host.clone(),
                    said: said.to_owned(),
                },
                other => read(other),
            })?;
        serde_json::from_slice(&bytes).map_err(|e| self.unreadable(e, said))
    }

    fn answer(
        &self,
        mut json: Value,
        said: String,
        glab_down: bool,
    ) -> Result<Answer, GitLabFailed> {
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
        Ok(Answer {
            data,
            me,
            said,
            glab_down,
        })
    }
}

/// Your username on `host`, or `None` when signed out.
pub(crate) fn viewer(host: &str) -> Result<Option<String>, GitLabFailed> {
    Ok(Client::new(host)
        .ask("{ currentUser { username } }", &[])?
        .me)
}

/// How many pages of 100 threads, or of 100 done rows, leaf reads.
const MAX_PAGES: usize = 3;

const VIEW: &str = "query($project: ID!, $iid: String!, $after: String) { currentUser { username } project(fullPath: $project) { id mergeRequest(iid: $iid) { iid title description state draft createdAt updatedAt mergedAt closedAt author { username } mergeUser { username } sourceBranch targetBranch diffHeadSha headPipeline { id status updatedAt mergeRequestEventType project { fullPath } } detailedMergeStatus diffStatsSummary { additions deletions } labels(first: 100) { nodes { title } } reviewers(first: 100) { nodes { username mergeRequestInteraction { reviewState } } } approvedBy(first: 100) { nodes { username } } commits(first: 100) { pageInfo { hasNextPage } nodes { sha shortId title committedDate author { username } authorName } } ...threads } } } ";
const MORE_THREADS: &str = "query($project: ID!, $iid: String!, $after: String) { currentUser { username } project(fullPath: $project) { mergeRequest(iid: $iid) { ...threads } } } ";
const THREADS: &str = "fragment threads on MergeRequest { discussions(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { resolved notes(first: 100) { pageInfo { hasNextPage } nodes { id system body createdAt author { username } systemNoteMetadata { action } position { newPath oldPath newLine oldLine } } } } } }";

/// The items of a list. GitLab can send a `null` among them, which is skipped.
fn nodes(connection: &Value) -> impl Iterator<Item = &Value> {
    pr::array(connection, "nodes")
        .iter()
        .filter(|node| !node.is_null())
}

/// What follows a list.
struct Following {
    /// Whether GitLab has more, whatever else it sent.
    more: bool,
    /// Where the next page starts.
    cursor: Option<String>,
}

fn following(connection: &Value) -> Following {
    let info = &connection["pageInfo"];
    let more = info["hasNextPage"] == true;
    Following {
        more,
        cursor: info["endCursor"]
            .as_str()
            .filter(|_| more)
            .map(str::to_owned),
    }
}

/// A person's username. GitLab sends no person for a deleted account.
fn user(person: &Value) -> String {
    person["username"].as_str().unwrap_or("ghost").to_owned()
}

pub(crate) fn view(pr: &PrRef, host: &str) -> Result<Detail, GitLabFailed> {
    view_with(&Client::new(host), pr)
}

fn view_with(client: &Client, pr: &PrRef) -> Result<Detail, GitLabFailed> {
    let number = pr.number.to_string();
    let variables = [("project", pr.repo.as_str()), ("iid", number.as_str())];
    let answer = client.ask(&format!("{VIEW}{THREADS}"), &variables)?;
    let page = &answer.data["project"]["mergeRequest"];
    if !page.is_object() {
        return Err(client.missing(pr.label(), &answer));
    }
    let mut threads: Vec<Value> = nodes(&page["discussions"]).cloned().collect();
    let mut next = following(&page["discussions"]);
    for _ in 1..MAX_PAGES {
        let Some(after) = &next.cursor else { break };
        let [project, iid] = variables;
        // What was read is still useful when a later page fails. `next` stays
        // set, so the view says it's partial. A page that has no list is no
        // better.
        let Ok(more) = client.ask(
            &format!("{MORE_THREADS}{THREADS}"),
            &[project, iid, ("after", after)],
        ) else {
            break;
        };
        let list = &more.data["project"]["mergeRequest"]["discussions"];
        if !list.is_object() {
            break;
        }
        threads.extend(nodes(list).cloned());
        next = following(list);
    }
    let partial = next.more
        || following(&page["commits"]).more
        || threads
            .iter()
            .any(|thread| following(&thread["notes"]).more);
    let mut detail = detail(pr.clone(), page, &threads, partial);
    if let Some(id) = answer.data["project"]["id"]
        .as_str()
        .and_then(|id| id.rsplit('/').next())
    {
        let uploads = Uploads {
            host: client.host.clone(),
            project: id.to_owned(),
        };
        link_uploads(&mut detail, &uploads);
        detail.uploads = Some(uploads);
    }
    detail.pipeline = match pipeline::head(page) {
        Some(found) => pipeline::Head::Found(found),
        None if answer.me.is_some() => pipeline::Head::Missing(pipeline::NO_PIPELINE.to_owned()),
        None => pipeline::Head::Missing(format!(
            "{} You're signed out, so it may be hidden. {}",
            pipeline::NO_PIPELINE,
            client.sign_in()
        )),
    };
    Ok(detail)
}

const ROWS: &str = "fragment rows on MergeRequestConnection { pageInfo { hasNextPage endCursor } nodes { iid title draft updatedAt mergedAt author { username } project { fullPath } } }";

/// One search the list is made of, all on the checkout's GitLab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Search {
    Branch { project: String, branch: String },
    Project(String),
    Authored,
    Reviewing,
    Assigned,
}

/// This branch's (a default branch has none of its own), this project's,
/// yours, those waiting on your review and those assigned to you.
pub(crate) fn searches(project: &str, branch: Option<&str>) -> Vec<Search> {
    let mut out = Vec::new();
    if let Some(branch) = branch.filter(|branch| !matches!(*branch, "main" | "master")) {
        out.push(Search::Branch {
            project: project.to_owned(),
            branch: branch.to_owned(),
        });
    }
    out.extend([
        Search::Project(project.to_owned()),
        Search::Authored,
        Search::Reviewing,
        Search::Assigned,
    ]);
    out
}

impl Search {
    fn query(&self, status: Status) -> String {
        let (state, sort) = match status {
            Status::Open => ("opened", "UPDATED_DESC"),
            Status::Done => ("merged", "MERGED_AT_DESC"),
        };
        let page = format!("state: {state}, sort: {sort}, first: 100, after: $after");
        let mine = |field: &str, filter: &str| {
            format!(
                "query($after: String) {{ currentUser {{ username rows: {field}({page}{filter}) {{ ...rows }} }} }} {ROWS}"
            )
        };
        match self {
            Search::Branch { .. } => format!(
                "query($project: ID!, $branch: String!, $after: String) {{ currentUser {{ username }} project(fullPath: $project) {{ rows: mergeRequests({page}, sourceBranches: [$branch]) {{ ...rows }} }} }} {ROWS}"
            ),
            Search::Project(_) => format!(
                "query($project: ID!, $after: String) {{ currentUser {{ username }} project(fullPath: $project) {{ rows: mergeRequests({page}) {{ ...rows }} }} }} {ROWS}"
            ),
            Search::Authored => mine("authoredMergeRequests", ""),
            // A request leaves once it's answered, so done ones are all you reviewed.
            Search::Reviewing => mine(
                "reviewRequestedMergeRequests",
                match status {
                    Status::Open => ", reviewStates: [UNREVIEWED, REVIEW_STARTED, UNAPPROVED]",
                    Status::Done => "",
                },
            ),
            Search::Assigned => mine("assignedMergeRequests", ""),
        }
    }

    fn project(&self) -> Option<&str> {
        match self {
            Search::Branch { project, .. } | Search::Project(project) => Some(project),
            Search::Authored | Search::Reviewing | Search::Assigned => None,
        }
    }

    fn variables(&self) -> Vec<(&str, &str)> {
        match self {
            Search::Branch { project, branch } => {
                vec![("project", project), ("branch", branch)]
            }
            Search::Project(project) => vec![("project", project)],
            Search::Authored | Search::Reviewing | Search::Assigned => Vec::new(),
        }
    }
}

pub(crate) fn search(
    host: &str,
    search: &Search,
    status: Status,
) -> Result<SearchResults, GitLabFailed> {
    search_with(&Client::new(host), search, status)
}

fn search_with(
    client: &Client,
    search: &Search,
    status: Status,
) -> Result<SearchResults, GitLabFailed> {
    let query = search.query(status);
    let pages = match status {
        Status::Open => 1,
        Status::Done => MAX_PAGES,
    };
    let mut entries = Vec::new();
    let mut more = false;
    let mut after: Option<String> = None;
    for page in 0..pages {
        let mut variables = search.variables();
        if let Some(after) = &after {
            variables.push(("after", after));
        }
        // What was read is still useful when a later page fails or has no
        // list. `more` stays set, so the list says it's partial.
        let answer = match client.ask(&query, &variables) {
            Ok(answer) => answer,
            Err(_) if page > 0 => break,
            Err(failed) => return Err(failed),
        };
        let owner = match search.project() {
            Some(project) if !answer.data["project"].is_object() => {
                if page > 0 {
                    break;
                }
                return Err(client.missing(project.to_owned(), &answer));
            }
            Some(_) => &answer.data["project"],
            None if answer.me.is_none() => {
                if page > 0 {
                    break;
                }
                return Err(client.signed_out(&answer));
            }
            None => &answer.data["currentUser"],
        };
        let rows = &owner["rows"];
        if !rows.is_object() {
            if page > 0 {
                break;
            }
            return Err(client.unreadable("it holds no list of merge requests", &answer.said));
        }
        entries.extend(nodes(rows).filter_map(|row| entry(&client.host, row)));
        let next = following(rows);
        more = next.more;
        after = next.cursor;
        if after.is_none() {
            break;
        }
    }
    Ok(SearchResults {
        entries,
        truncated: more,
    })
}

fn entry(host: &str, row: &Value) -> Option<Entry> {
    Some(Entry {
        pr: PrRef {
            repo: row["project"]["fullPath"].as_str()?.to_owned(),
            number: row["iid"].as_str()?.parse().ok()?,
            host: Host::GitLab(host.to_owned()),
        },
        title: pr::text(row, "title"),
        author: user(&row["author"]),
        updated: pr::utc(&pr::text(row, "updatedAt")),
        draft: row["draft"] == true,
        ended: row["mergedAt"].as_str().map(|at| Ended {
            how: Ending::Merged,
            at: pr::utc(at),
        }),
    })
}

fn mergeability(status: &str) -> Mergeability {
    match status {
        "MERGEABLE" => Mergeability::Ready,
        "CONFLICT" => Mergeability::Conflicts,
        "NEED_REBASE" => Mergeability::Behind,
        "BLOCKED_STATUS"
        | "CI_MUST_PASS"
        | "CI_STILL_RUNNING"
        | "COMMITS_STATUS"
        | "DISCUSSIONS_NOT_RESOLVED"
        | "DRAFT_STATUS"
        | "EXTERNAL_STATUS_CHECKS"
        | "JIRA_ASSOCIATION"
        | "LOCKED_LFS_FILES"
        | "LOCKED_PATHS"
        | "MERGE_TIME"
        | "NOT_APPROVED"
        | "NOT_OPEN"
        | "REQUESTED_CHANGES"
        | "SECURITY_POLICIES_VIOLATIONS"
        | "SECURITY_POLICY_PIPELINE_CHECK"
        | "TITLE_NOT_MATCHING" => Mergeability::Blocked,
        // Still being worked out, or newer than leaf.
        _ => Mergeability::Unknown,
    }
}

/// `path:line` for a note on the diff. A removed line has only its old place,
/// and a note on a whole file or a picture has no line.
fn place(position: &Value) -> Option<String> {
    let at = |path: &str, line: &str| {
        let path = position[path].as_str()?;
        Some(match position[line].as_u64() {
            Some(line) => format!("{path}:{line}"),
            None => path.to_owned(),
        })
    };
    if position["newLine"].is_null() && !position["oldLine"].is_null() {
        at("oldPath", "oldLine")
    } else {
        at("newPath", "newLine").or_else(|| at("oldPath", "oldLine"))
    }
}

fn note_event(note: &Value, resolved: bool) -> Option<Event> {
    let body = pr::text(note, "body");
    let kind = if note["system"] == true {
        let verdict = match note["systemNoteMetadata"]["action"].as_str()? {
            "approved" => Verdict::Approved,
            "unapproved" => Verdict::Withdrawn,
            "requested_changes" => Verdict::ChangesRequested,
            _ => return None,
        };
        EventKind::Review {
            verdict,
            body: String::new(),
        }
    } else if let Some(path) = place(&note["position"]) {
        EventKind::Inline { path, body }
    } else {
        EventKind::Comment { body }
    };
    Some(Event {
        id: note["id"]
            .as_str()
            .and_then(|id| id.rsplit('/').next())
            .map(str::to_owned),
        at: pr::utc(&pr::text(note, "createdAt")),
        actor: user(&note["author"]),
        kind,
        resolved,
    })
}

/// The project that holds a page's uploads. A sign-in is used for these and
/// for no other link on the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Uploads {
    pub(crate) host: String,
    /// The project's number: its name has no address for uploads.
    pub(crate) project: String,
}

/// An upload's folder and name, as they end its address. The name holds no
/// escape that GitLab could read as a slash or a dot.
static UPLOAD_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^/uploads/[0-9a-f]{32}/(?:[A-Za-z0-9_.+-]|%[89A-Fa-f][0-9A-Fa-f])+$")
        .expect("pattern is valid")
});

impl Uploads {
    /// Where GitLab's own pages link to the project's uploads.
    fn address(&self) -> String {
        format!("https://{}/-/project/{}", self.host, self.project)
    }

    /// Reads the upload that `link` names, signed in. `None` when it isn't one
    /// of these, there is no sign-in, or it can't be read.
    pub(crate) fn read(&self, link: &str) -> Option<Vec<u8>> {
        Client::new(&self.host).file(&self.path(link)?)
    }

    /// Whether `link` names one of these.
    pub(crate) fn holds(&self, link: &str) -> bool {
        self.path(link).is_some()
    }

    /// What the API calls the upload that `link` names, if it is one of these.
    fn path(&self, link: &str) -> Option<String> {
        let link = url::Url::parse(link).ok()?;
        let address = url::Url::parse(&self.address()).ok()?;
        let name = link.as_str().strip_prefix(address.as_str())?;
        UPLOAD_NAME
            .is_match(name)
            .then(|| format!("projects/{}{name}", self.project))
    }

    /// Whether `link` is on this host, and the host may use a certificate that
    /// only the system knows. gitlab.com doesn't.
    pub(crate) fn needs_system_tls(&self, link: &str) -> bool {
        let origin = |link: &str| url::Url::parse(link).ok().map(|link| link.origin());
        self.host != "gitlab.com" && origin(link) == origin(&self.address())
    }
}

/// An upload as a description or a comment names it: a path that only the
/// project's own pages can follow.
static UPLOAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(\]\(\s*<?|\b(?:src|href)=["'])(/uploads/[0-9a-f]{32}/)"#)
        .expect("pattern is valid")
});

/// Gives uploads the address that GitLab's own pages use for them.
fn link_uploads(detail: &mut Detail, uploads: &Uploads) {
    let link = |text: &mut String| {
        let base = format!("${{1}}{}$2", uploads.address());
        *text = UPLOAD.replace_all(text, base).into_owned();
    };
    link(&mut detail.body);
    for event in &mut detail.timeline {
        if let EventKind::Comment { body } | EventKind::Inline { body, .. } = &mut event.kind {
            link(body);
        }
    }
}

fn detail(pr: PrRef, page: &Value, threads: &[Value], partial: bool) -> Detail {
    let state = match (page["state"].as_str(), &page["draft"]) {
        (Some("merged"), _) => State::Merged,
        (Some("closed"), _) => State::Closed,
        (_, Value::Bool(true)) => State::Draft,
        _ => State::Open,
    };
    let date = |key: &str| pr::utc(&pr::text(page, key));
    let author = user(&page["author"]);
    let mut timeline = vec![Event {
        id: None,
        at: date("createdAt"),
        actor: author.clone(),
        kind: EventKind::Opened,
        resolved: false,
    }];
    // GitLab lists commits newest first. Reversed, commits made in the same
    // second keep their order through the sort below.
    let mut commits: Vec<&Value> = nodes(&page["commits"]).collect();
    commits.reverse();
    timeline.extend(commits.into_iter().map(|commit| {
        let sha = pr::text(commit, "sha");
        Event {
            id: Some(sha).filter(|sha| !sha.is_empty()),
            at: pr::utc(&pr::text(commit, "committedDate")),
            actor: commit["author"]["username"]
                .as_str()
                .map_or_else(|| pr::text(commit, "authorName"), str::to_owned),
            kind: EventKind::Commit {
                sha: pr::text(commit, "shortId"),
                headline: pr::text(commit, "title"),
            },
            resolved: false,
        }
    }));
    timeline.extend(threads.iter().flat_map(|thread| {
        let resolved = thread["resolved"] == true;
        nodes(&thread["notes"]).filter_map(move |note| note_event(note, resolved))
    }));
    let ending = match state {
        State::Merged => Some(("mergedAt", user(&page["mergeUser"]), EventKind::Merged)),
        State::Closed => Some(("closedAt", String::new(), EventKind::Closed)),
        _ => None,
    };
    if let Some((at, actor, kind)) = ending {
        timeline.push(Event {
            id: None,
            at: date(at),
            actor,
            kind,
            resolved: false,
        });
    }
    // A commit can be older than the merge request, which still opens the list.
    timeline[1..].sort_by_key(|event| pr::seconds(&event.at));

    let mut reviewers: Vec<Reviewer> = nodes(&page["reviewers"])
        .map(|person| Reviewer {
            login: user(person),
            verdict: match person["mergeRequestInteraction"]["reviewState"].as_str() {
                Some("APPROVED") => Verdict::Approved,
                Some("REQUESTED_CHANGES") => Verdict::ChangesRequested,
                Some("REVIEWED") => Verdict::Commented,
                _ => Verdict::Requested,
            },
        })
        .collect();
    for person in nodes(&page["approvedBy"]) {
        let login = user(person);
        if !reviewers.iter().any(|reviewer| reviewer.login == login) {
            reviewers.push(Reviewer {
                login,
                verdict: Verdict::Approved,
            });
        }
    }

    Detail {
        pr,
        kind: Kind::Pull,
        assignees: Vec::new(),
        title: pr::text(page, "title"),
        body: pr::text(page, "description"),
        state,
        author,
        updated: date("updatedAt"),
        base: pr::text(page, "targetBranch"),
        head: pr::text(page, "sourceBranch"),
        head_sha: pr::text(page, "diffHeadSha"),
        additions: pr::number(&page["diffStatsSummary"], "additions"),
        deletions: pr::number(&page["diffStatsSummary"], "deletions"),
        labels: nodes(&page["labels"])
            .map(|label| pr::text(label, "title"))
            .collect(),
        reviewers,
        checks: Vec::new(),
        mergeability: mergeability(&pr::text(page, "detailedMergeStatus")),
        methods: Vec::new(),
        can_write: false,
        media: Default::default(),
        uploads: None,
        pipeline: Default::default(),
        timeline,
        inline_comments: if partial {
            InlineComments::Partial
        } else {
            InlineComments::Complete
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    /// How long the mock waits for each request before the test fails.
    const REQUEST_LIMIT: Duration = Duration::from_secs(30);

    /// Answers each request in turn, and returns the requests it read.
    pub(super) fn mock(
        answers: Vec<(&'static str, String)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let (base, _, thread) = mock_open(answers);
        (base, thread)
    }

    /// Like `mock`, and also gives back the listener, which stays open, so a
    /// test can tell whether a request came that it has no answer for. A
    /// request that doesn't come in `REQUEST_LIMIT` fails the test.
    fn mock_open(
        answers: Vec<(&'static str, String)>,
    ) -> (
        String,
        Arc<TcpListener>,
        std::thread::JoinHandle<Vec<String>>,
    ) {
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let open = Arc::clone(&listener);
        let thread = std::thread::spawn(move || {
            answers
                .into_iter()
                .map(|(status, body)| {
                    let waiting = std::time::Instant::now();
                    let (mut stream, _) = loop {
                        match listener.accept() {
                            Ok(accepted) => break accepted,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(
                                    waiting.elapsed() < REQUEST_LIMIT,
                                    "no request came in {REQUEST_LIMIT:?}"
                                );
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            Err(e) => panic!("accept failed: {e}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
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
        (base, open, thread)
    }

    pub(super) fn client(base: String, token: Option<&str>) -> Client {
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
        let named = sign_in("gitlab.example.com", true, true);
        assert!(named.contains("glab auth login --hostname gitlab.example.com"));
        assert!(!named.contains("GITLAB_HOST"), "{named}");
        // A GitLab by its name alone gets no token until GITLAB_HOST names it.
        for host in ["gitlab.example.com", "gitlab.example.com:8443"] {
            let unnamed = sign_in(host, true, false);
            assert!(
                unnamed.contains(&format!("name {host} in GITLAB_HOST and set GITLAB_TOKEN")),
                "{unnamed}"
            );
        }
        // glab refuses a host with a port.
        let port = sign_in("gitlab.example.com:8443", true, true);
        assert!(port.contains("GITLAB_TOKEN") && !port.contains("glab auth login"));
        let unknown = sign_in("code.example.com", false, false);
        assert!(unknown.contains("GITLAB_HOST"), "{unknown}");
        // A host with a port or an IPv6 address gets the token advice only,
        // trusted or not, because glab can't be signed in to it.
        for host in ["code.example.com:8443", "[2001:db8::1]"] {
            let untrusted = sign_in(host, false, false);
            assert!(
                untrusted.contains(&format!("name {host} in GITLAB_HOST")),
                "{untrusted}"
            );
            let trusted = sign_in(host, true, true);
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

    #[test]
    fn glab_is_started_without_a_token_the_host_may_not_have() {
        let client = Client::for_host("gitlab.unnamed.example", true, true, None);
        let call = client.glab_call("{ currentUser { username } }", &[]);
        assert!(
            call.get_envs()
                .any(|(name, value)| name == "GITLAB_TOKEN" && value.is_none())
        );
    }

    fn merge_request() -> PrRef {
        PrRef {
            repo: "group/app".into(),
            number: 7,
            host: Host::GitLab("gitlab.example.com".into()),
        }
    }

    fn note(id: u64, author: &str, at: &str, body: &str) -> Value {
        json!({
            "id": format!("gid://gitlab/Note/{id}"), "system": false, "body": body,
            "createdAt": at, "author": {"username": author},
            "systemNoteMetadata": null, "position": null
        })
    }

    fn system(id: u64, author: &str, at: &str, action: &str) -> Value {
        let mut note = note(id, author, at, "words GitLab wrote");
        note["system"] = json!(true);
        note["systemNoteMetadata"] = json!({"action": action});
        note
    }

    fn thread(resolved: bool, notes: Vec<Value>) -> Value {
        json!({"resolved": resolved, "notes": {"pageInfo": {"hasNextPage": false}, "nodes": notes}})
    }

    fn page() -> Value {
        json!({
            "iid": "7", "title": "Add a cache", "description": "Why.",
            "state": "opened", "draft": false,
            "createdAt": "2026-12-01T08:00:00Z", "updatedAt": "2026-12-02T08:00:00Z",
            "mergedAt": null, "closedAt": null,
            "author": {"username": "ann"}, "mergeUser": null,
            "sourceBranch": "cache", "targetBranch": "main", "diffHeadSha": "abcdef0123",
            "detailedMergeStatus": "NOT_APPROVED",
            "diffStatsSummary": {"additions": 5, "deletions": 2},
            "labels": {"nodes": [{"title": "type::feature"}]},
            "reviewers": {"nodes": [
                {"username": "bo", "mergeRequestInteraction": {"reviewState": "REQUESTED_CHANGES"}},
                {"username": "cy", "mergeRequestInteraction": {"reviewState": "UNREVIEWED"}},
                {"username": "di", "mergeRequestInteraction": {"reviewState": "REVIEWED"}}
            ]},
            "approvedBy": {"nodes": [{"username": "eve"}]},
            "commits": {"pageInfo": {"hasNextPage": false}, "nodes": [{
                "sha": "abcdef0123", "shortId": "abcdef01", "title": "Add it",
                "committedDate": "2026-12-01T09:30:00+01:00",
                "author": null, "authorName": "Ann Example"
            }]},
            "discussions": {"pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": []}
        })
    }

    fn read(page: Value, threads: Vec<Value>) -> Detail {
        detail(merge_request(), &page, &threads, false)
    }

    #[test]
    fn a_merge_request_reads_into_its_parts() {
        let d = read(page(), Vec::new());
        assert_eq!((d.state, d.kind), (State::Open, Kind::Pull));
        assert_eq!((d.additions, d.deletions), (5, 2));
        assert_eq!((d.base.as_str(), d.head.as_str()), ("main", "cache"));
        assert_eq!(d.head_sha, "abcdef0123");
        assert_eq!(d.labels, ["type::feature"]);
        let reviewers: Vec<_> = d
            .reviewers
            .iter()
            .map(|r| (r.login.as_str(), r.verdict))
            .collect();
        assert_eq!(
            reviewers,
            [
                ("bo", Verdict::ChangesRequested),
                ("cy", Verdict::Requested),
                ("di", Verdict::Commented),
                ("eve", Verdict::Approved),
            ]
        );
        assert!(!d.can_write && d.methods.is_empty() && d.checks.is_empty());
        // The commit's local time is read as UTC.
        assert_eq!(d.timeline[1].at, "2026-12-01T08:30:00Z");
        assert_eq!(d.timeline[1].actor, "Ann Example");
    }

    #[test]
    fn the_head_pipeline_is_read_with_the_merge_request() {
        let mut with = page();
        with["headPipeline"] = json!({
            "id": "gid://gitlab/Ci::Pipeline/901", "status": "RUNNING",
            "updatedAt": "2026-12-02T08:00:00Z", "mergeRequestEventType": "MERGED_RESULT",
            "project": {"fullPath": "fork/app"}
        });
        let d = viewed(vec![answer(with, Vec::new(), None)]);
        let pipeline::Head::Found(found) = d.pipeline else {
            panic!("no pipeline: {:?}", d.pipeline)
        };
        // A fork's pipeline is in the fork.
        assert_eq!((found.id, found.project.as_str()), (901, "fork/app"));
        assert_eq!(found.jobs, pipeline::Jobs::Loading);
        assert!(found.stale());
    }

    #[test]
    fn a_merge_request_without_a_pipeline_says_so_and_how_to_sign_in() {
        let d = viewed(vec![answer(page(), Vec::new(), None)]);
        let pipeline::Head::Missing(why) = d.pipeline else {
            panic!("a pipeline: {:?}", d.pipeline)
        };
        assert!(why.starts_with(pipeline::NO_PIPELINE), "{why}");
        assert!(why.contains("glab auth login"), "{why}");
    }

    #[test]
    fn states_and_endings_read_from_gitlab() {
        let mut merged = page();
        merged["state"] = json!("merged");
        merged["mergedAt"] = json!("2026-12-03T08:00:00Z");
        let d = read(merged, Vec::new());
        assert_eq!(d.state, State::Merged);
        assert_eq!(d.timeline.last().unwrap().kind, EventKind::Merged);

        let mut closed = page();
        closed["state"] = json!("closed");
        closed["closedAt"] = json!("2026-12-03T08:00:00Z");
        let d = read(closed, Vec::new());
        assert_eq!(d.state, State::Closed);
        assert_eq!(d.timeline.last().unwrap().kind, EventKind::Closed);

        let mut draft = page();
        draft["draft"] = json!(true);
        assert_eq!(read(draft, Vec::new()).state, State::Draft);
        // Locked is the moment while GitLab merges it.
        let mut locked = page();
        locked["state"] = json!("locked");
        assert_eq!(read(locked, Vec::new()).state, State::Open);
    }

    #[test]
    fn a_thread_becomes_comments_with_their_place_and_whether_it_is_resolved() {
        let mut line = note(1, "bo", "2026-12-01T10:00:00Z", "Why here?");
        line["position"] =
            json!({"newPath": "src/a.rs", "oldPath": "src/a.rs", "newLine": 12, "oldLine": null});
        let mut removed = note(3, "bo", "2026-12-01T12:00:00Z", "Keep this");
        removed["position"] = json!({"newPath": "src/new.rs", "oldPath": "src/old.rs", "newLine": null, "oldLine": 4});
        let mut whole_file = note(4, "bo", "2026-12-01T13:00:00Z", "Nice picture");
        whole_file["position"] =
            json!({"newPath": "a.png", "oldPath": "a.png", "newLine": null, "oldLine": null});
        let d = read(
            page(),
            vec![
                thread(
                    true,
                    vec![line, note(2, "ann", "2026-12-01T11:00:00Z", "Moved")],
                ),
                thread(false, vec![removed]),
                thread(false, vec![whole_file]),
            ],
        );
        let shown: Vec<_> = d.timeline[2..]
            .iter()
            .map(|event| match &event.kind {
                EventKind::Inline { path, .. } => (path.as_str(), event.resolved),
                EventKind::Comment { body } => (body.as_str(), event.resolved),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("src/a.rs:12", true),
                ("Moved", true),
                ("src/old.rs:4", false),
                ("a.png", false),
            ]
        );
        assert_eq!(d.timeline[2].id.as_deref(), Some("1"));
    }

    #[test]
    fn only_review_system_notes_are_shown() {
        let at = "2026-12-01T10:00:00Z";
        let d = read(
            page(),
            [
                "approved",
                "unapproved",
                "requested_changes",
                "label",
                "commit",
                "reviewed",
            ]
            .into_iter()
            .zip(1..)
            .map(|(action, id)| thread(false, vec![system(id, "bo", at, action)]))
            .collect(),
        );
        let verdicts: Vec<_> = d
            .timeline
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::Review { verdict, body } => {
                    assert!(body.is_empty());
                    Some(*verdict)
                }
                EventKind::Comment { .. } => panic!("a system note is not a comment"),
                _ => None,
            })
            .collect();
        assert_eq!(
            verdicts,
            [
                Verdict::Approved,
                Verdict::Withdrawn,
                Verdict::ChangesRequested
            ]
        );
    }

    #[test]
    fn a_deleted_persons_words_are_kept() {
        let mut gone = note(1, "x", "2026-12-01T10:00:00Z", "Still here");
        gone["author"] = Value::Null;
        let mut page = page();
        page["author"] = Value::Null;
        let d = read(page, vec![thread(false, vec![gone])]);
        assert_eq!(d.author, "ghost");
        assert_eq!(d.timeline.last().unwrap().actor, "ghost");
    }

    #[test]
    fn each_merge_status_says_what_leaf_knows() {
        for (status, expected) in [
            ("MERGEABLE", Mergeability::Ready),
            ("CONFLICT", Mergeability::Conflicts),
            ("NEED_REBASE", Mergeability::Behind),
            ("CHECKING", Mergeability::Unknown),
            ("UNCHECKED", Mergeability::Unknown),
            ("PREPARING", Mergeability::Unknown),
            ("APPROVALS_SYNCING", Mergeability::Unknown),
            ("NOT_APPROVED", Mergeability::Blocked),
            ("DISCUSSIONS_NOT_RESOLVED", Mergeability::Blocked),
            ("CI_STILL_RUNNING", Mergeability::Blocked),
            ("A_STATUS_FROM_NEXT_YEAR", Mergeability::Unknown),
        ] {
            assert_eq!(mergeability(status), expected, "{status}");
        }
    }

    fn answer(mut page: Value, threads: Vec<Value>, next: Option<&str>) -> String {
        page["discussions"] = json!({
            "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
            "nodes": threads
        });
        json!({"data": {"currentUser": null, "project": {"mergeRequest": page}}}).to_string()
    }

    #[test]
    fn later_threads_are_read_from_where_the_last_page_ended() {
        let first = thread(false, vec![note(1, "bo", "2026-12-01T10:00:00Z", "One")]);
        let second = thread(false, vec![note(2, "bo", "2026-12-01T11:00:00Z", "Two")]);
        let (base, server) = mock(vec![
            ("200 OK", answer(page(), vec![first], Some("CURSOR"))),
            ("200 OK", answer(json!({}), vec![second], None)),
        ]);
        let d = view_with(&client(base, None), &merge_request()).unwrap();
        assert_eq!(d.inline_comments, pr::InlineComments::Complete);
        assert_eq!(d.timeline.len(), 4);
        let requests = server.join().unwrap();
        assert!(!requests[0].contains("CURSOR"));
        assert!(requests[1].contains(r#""after":"CURSOR""#));
        assert!(!requests[1].contains("description"));
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn uploads() -> Uploads {
        Uploads {
            host: "gitlab.example.com".into(),
            project: "42".into(),
        }
    }

    #[test]
    fn a_sign_in_is_used_only_for_the_projects_own_uploads() {
        let ours = format!("https://gitlab.example.com/-/project/42/uploads/{SECRET}");
        for name in ["a.png", "a-b_c+1.png", "caf%C3%A9.png"] {
            assert_eq!(
                uploads().path(&format!("{ours}/{name}")),
                Some(format!("projects/42/uploads/{SECRET}/{name}"))
            );
        }
        assert_eq!(
            uploads().path(&format!("{ours}/café.png")),
            Some(format!("projects/42/uploads/{SECRET}/caf%C3%A9.png"))
        );
        let elsewhere = |start: &str| format!("{start}/uploads/{SECRET}/a.png");
        for link in [
            elsewhere("https://gitlab.example.com/-/project/43"),
            elsewhere("https://gitlab.example.com/-/project/421"),
            elsewhere("https://other.example.com/-/project/42"),
            elsewhere("https://gitlab.example.com:8443/-/project/42"),
            elsewhere("https://gitlab.example.com@other.example.com/-/project/42"),
            elsewhere("http://gitlab.example.com/-/project/42"),
            format!("{ours}/../../../43/uploads/{SECRET}/a.png"),
            format!("{ours}/..%2F..%2Fa.png"),
            format!("{ours}/:branch"),
            format!("{ours}/a/b.png"),
            format!("{ours}/a.png?x=1"),
            format!("{ours}/"),
            "https://gitlab.example.com/-/project/42/uploads/short/a.png".into(),
        ] {
            assert_eq!(uploads().path(&link), None, "{link}");
        }
    }

    #[test]
    fn the_systems_certificates_are_for_the_pages_own_host_and_not_gitlab_com() {
        let on = |host: &str, link: &str| {
            Uploads {
                host: host.into(),
                project: "42".into(),
            }
            .needs_system_tls(link)
        };
        assert!(on("gitlab.example.com", "https://gitlab.example.com/a.png"));
        assert!(on(
            "git.example.com:8443",
            "https://git.example.com:8443/a.png"
        ));
        assert!(!on(
            "gitlab.example.com",
            "https://gitlab.example.com.evil.example/a.png"
        ));
        assert!(!on("gitlab.example.com", "https://img.example.com/a.png"));
        assert!(!on("gitlab.com", "https://gitlab.com/a.png"));
    }

    #[test]
    fn a_file_is_read_with_the_token_and_only_when_there_is_one() {
        let path = format!("projects/42/uploads/{SECRET}/a.png");
        let (base, thread) = mock(vec![("200 OK", "the picture".into())]);
        assert_eq!(
            client(base, Some("fixture-token")).file(&path).as_deref(),
            Some(&b"the picture"[..])
        );
        let request = thread.join().unwrap().remove(0).to_ascii_lowercase();
        assert!(request.starts_with(&format!("get /api/v4/{path} http/1.1")));
        assert!(request.contains("private-token: fixture-token\r\n"));

        // Signed out, the page's own address has already been tried.
        assert_eq!(client("http://127.0.0.1:1".into(), None).file(&path), None);
    }

    #[test]
    fn a_file_that_is_refused_is_not_a_picture() {
        let (base, thread) = mock(vec![("404 Not Found", "words".into())]);
        assert_eq!(
            client(base, Some("fixture-token")).file("projects/42"),
            None
        );
        thread.join().unwrap();
    }

    #[test]
    fn a_file_kept_in_other_storage_is_read_there_without_the_token() {
        for credential in [
            ("private-token", "fixture-token".to_owned()),
            ("authorization", "Bearer fixture-token".to_owned()),
        ] {
            let (storage, stored) = mock(vec![("200 OK", "the picture".into())]);
            let moved = format!("302 Found\r\nLocation: {storage}/bucket/a.png?signed=1");
            let (base, asked) = mock(vec![(moved.leak(), String::new())]);
            let client = client(base, None);
            assert_eq!(
                client
                    .fetch("projects/42", &credential, None)
                    .unwrap()
                    .bytes,
                b"the picture"
            );
            assert!(asked.join().unwrap()[0].contains("fixture-token"));
            let request = stored.join().unwrap().remove(0);
            assert!(request.starts_with("GET /bucket/a.png?signed=1 "));
            assert!(!request.contains("fixture-token"), "{request}");
        }
    }

    #[test]
    fn a_file_is_not_followed_from_https_to_http() {
        let from = "https://gitlab.example.com/api/v4/projects/42";
        let to = |location: &str| moved_to(from, location);
        assert_eq!(
            to("https://storage.example.com/a?b=c").as_deref(),
            Some("https://storage.example.com/a?b=c")
        );
        assert_eq!(to("/a").as_deref(), Some("https://gitlab.example.com/a"));
        assert_eq!(to("http://storage.example.com/a"), None);
        assert_eq!(to("file:///etc/passwd"), None);
    }

    #[test]
    fn glab_is_asked_for_the_sign_in_it_keeps_for_the_pages_host() {
        let client = Client::for_host("gitlab.example.com", true, true, None);
        let call = client.glab_token();
        let args: Vec<_> = call.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args,
            ["config", "get", "token", "--host", "gitlab.example.com"]
        );
        assert_eq!(
            bearer(b"fixture-token\n"),
            Some(("authorization", "Bearer fixture-token".to_owned()))
        );
        assert_eq!(bearer(b"\n"), None);
    }

    #[test]
    fn uploads_get_the_address_gitlab_serves_them_from() {
        let path = "/uploads/0123456789abcdef0123456789abcdef";
        let mut shown = page();
        shown["description"] = json!(format!(
            "![a]({path}/a.png)\n<img src=\"{path}/b.png\">\n\
             ![c](https://example.com{path}/c.png) and `{path}/d.png`"
        ));
        let mut line = note(
            2,
            "bo",
            "2026-12-01T11:00:00Z",
            &format!("![f]({path}/f.png)"),
        );
        line["position"] = json!({"newPath": "a.rs", "newLine": 1});
        let comment = note(
            1,
            "bo",
            "2026-12-01T10:00:00Z",
            &format!("[e]({path}/e.txt)"),
        );
        let mut said: Value = serde_json::from_str(&answer(
            shown,
            vec![thread(false, vec![comment, line])],
            None,
        ))
        .unwrap();
        said["data"]["project"]["id"] = json!("gid://gitlab/Project/42");
        let (base, server) = mock(vec![("200 OK", said.to_string())]);
        let client = client(base, None);
        let d = view_with(&client, &merge_request()).unwrap();
        server.join().unwrap();

        assert_eq!(d.uploads, Some(uploads()));
        let at = format!("https://{}/-/project/42{path}", client.host);
        assert_eq!(
            d.body,
            format!(
                "![a]({at}/a.png)\n<img src=\"{at}/b.png\">\n\
                 ![c](https://example.com{path}/c.png) and `{path}/d.png`"
            )
        );
        let bodies: Vec<_> = d
            .timeline
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::Comment { body } | EventKind::Inline { body, .. } => Some(body.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            bodies,
            [format!("[e]({at}/e.txt)"), format!("![f]({at}/f.png)")]
        );
    }

    #[test]
    fn a_long_merge_request_says_it_is_partial() {
        let more = || ("200 OK", answer(page(), Vec::new(), Some("MORE")));
        let (base, server) = mock(vec![more(), more(), more()]);
        let d = view_with(&client(base, None), &merge_request()).unwrap();
        assert_eq!(d.inline_comments, pr::InlineComments::Partial);
        server.join().unwrap();
    }

    #[test]
    fn a_later_page_that_fails_keeps_what_was_read() {
        let first = thread(false, vec![note(1, "bo", "2026-12-01T10:00:00Z", "One")]);
        let (base, server) = mock(vec![
            ("200 OK", answer(page(), vec![first], Some("MORE"))),
            ("502 Bad Gateway", String::new()),
        ]);
        let d = view_with(&client(base, None), &merge_request()).unwrap();
        assert_eq!(d.inline_comments, pr::InlineComments::Partial);
        assert_eq!(d.timeline.len(), 3);
        server.join().unwrap();
    }

    #[test]
    fn a_missing_merge_request_names_it_and_how_to_sign_in() {
        for project in [Value::Null, json!({"mergeRequest": null})] {
            let body = json!({"data": {"currentUser": null, "project": project}}).to_string();
            let (base, server) = mock(vec![("200 OK", body)]);
            let failed = view_with(&client(base, None), &merge_request()).unwrap_err();
            let text = failed.to_string();
            assert!(text.contains("group/app!7"), "{text}");
            assert!(text.contains("glab auth login"), "{text}");
            server.join().unwrap();
        }
    }

    fn viewed(answers: Vec<String>) -> Detail {
        let (base, server) = mock(answers.into_iter().map(|a| ("200 OK", a)).collect());
        let d = view_with(&client(base, None), &merge_request()).unwrap();
        server.join().unwrap();
        d
    }

    fn one_thread() -> Value {
        thread(false, vec![note(1, "bo", "2026-12-01T10:00:00Z", "One")])
    }

    #[test]
    fn a_later_page_without_a_merge_request_is_partial() {
        for project in [
            Value::Null,
            json!({"mergeRequest": null}),
            json!({"mergeRequest": {"discussions": null}}),
        ] {
            let lost = json!({"data": {"currentUser": null, "project": project}}).to_string();
            let d = viewed(vec![answer(page(), vec![one_thread()], Some("MORE")), lost]);
            assert_eq!(d.inline_comments, pr::InlineComments::Partial);
            assert_eq!(d.timeline.len(), 3);
        }
    }

    #[test]
    fn more_threads_without_a_place_to_continue_are_partial() {
        let mut first = page();
        first["discussions"] = json!({
            "pageInfo": {"hasNextPage": true, "endCursor": null},
            "nodes": [one_thread()]
        });
        let body = json!({"data": {"currentUser": null, "project": {"mergeRequest": first}}});
        let d = viewed(vec![body.to_string()]);
        assert_eq!(d.inline_comments, pr::InlineComments::Partial);
        assert_eq!(d.timeline.len(), 3);
    }

    #[test]
    fn another_page_of_commits_or_of_one_threads_notes_is_partial() {
        let mut commits = page();
        commits["commits"]["pageInfo"]["hasNextPage"] = json!(true);
        let d = viewed(vec![answer(commits, Vec::new(), None)]);
        assert_eq!(d.inline_comments, pr::InlineComments::Partial);

        let mut long = one_thread();
        long["notes"]["pageInfo"]["hasNextPage"] = json!(true);
        let d = viewed(vec![answer(page(), vec![long], None)]);
        assert_eq!(d.inline_comments, pr::InlineComments::Partial);
    }

    #[test]
    fn commits_made_in_the_same_second_read_oldest_first() {
        // GitLab lists commits newest first.
        let commit = |title: &str| {
            json!({
                "sha": title, "shortId": title, "title": title,
                "committedDate": "2026-12-01T09:30:00Z", "author": null, "authorName": "Ann"
            })
        };
        let mut rebased = page();
        rebased["commits"]["nodes"] = json!([commit("second"), commit("first")]);
        let d = read(rebased, Vec::new());
        let headlines: Vec<_> = d.timeline[1..]
            .iter()
            .map(|event| match &event.kind {
                EventKind::Commit { headline, .. } => headline.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(headlines, ["first", "second"]);
    }

    #[test]
    fn a_null_in_a_list_is_skipped() {
        let mut gappy = page();
        gappy["labels"]["nodes"] = json!([null, {"title": "bug"}]);
        gappy["reviewers"]["nodes"] = json!([null]);
        gappy["approvedBy"]["nodes"] = json!([null]);
        let commit = gappy["commits"]["nodes"][0].clone();
        gappy["commits"]["nodes"] = json!([null, commit]);
        let mut half = one_thread();
        half["notes"]["nodes"] = json!([null, note(2, "bo", "2026-12-01T10:00:00Z", "Two")]);
        let d = read(gappy, vec![Value::Null, half]);
        assert_eq!(d.labels, ["bug"]);
        assert!(d.reviewers.is_empty());
        assert_eq!(d.timeline.len(), 3);
    }

    fn row(number: u64, project: &str) -> Value {
        json!({
            "iid": number.to_string(), "title": format!("row {number}"), "draft": number == 2,
            "updatedAt": "2026-12-02T08:00:00Z", "mergedAt": null,
            "author": {"username": "ann"}, "project": {"fullPath": project}
        })
    }

    fn rows(rows: Vec<Value>, next: Option<&str>) -> Value {
        json!({"pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}, "nodes": rows})
    }

    fn project_rows(list: Value) -> String {
        json!({"data": {"currentUser": null, "project": {"rows": list}}}).to_string()
    }

    #[test]
    fn the_list_leads_with_the_branch_and_ends_with_yours() {
        let project = || "group/app".to_owned();
        assert_eq!(
            searches("group/app", Some("cache")),
            [
                Search::Branch {
                    project: project(),
                    branch: "cache".into()
                },
                Search::Project(project()),
                Search::Authored,
                Search::Reviewing,
                Search::Assigned,
            ]
        );
        for branch in [None, Some("main"), Some("master")] {
            assert_eq!(searches("group/app", branch)[0], Search::Project(project()));
        }
    }

    #[test]
    fn an_answered_review_leaves_the_open_list_only() {
        let open = Search::Reviewing.query(Status::Open);
        assert!(open.contains("state: opened"));
        assert!(open.contains("reviewStates: [UNREVIEWED, REVIEW_STARTED, UNAPPROVED]"));
        let done = Search::Reviewing.query(Status::Done);
        assert!(done.contains("state: merged") && done.contains("MERGED_AT_DESC"));
        assert!(!done.contains("reviewStates"));
    }

    #[test]
    fn every_search_asks_who_you_are() {
        for search in every_search() {
            for status in [Status::Open, Status::Done] {
                assert!(search.query(status).contains("currentUser { username"));
            }
        }
    }

    fn every_search() -> [Search; 5] {
        [
            Search::Branch {
                project: "g/p".into(),
                branch: "b".into(),
            },
            Search::Project("g/p".into()),
            Search::Authored,
            Search::Reviewing,
            Search::Assigned,
        ]
    }

    #[test]
    fn open_lists_sort_by_update_and_done_ones_by_merge() {
        for search in every_search() {
            let open = search.query(Status::Open);
            assert!(
                open.contains("state: opened, sort: UPDATED_DESC,"),
                "{open}"
            );
            let done = search.query(Status::Done);
            assert!(
                done.contains("state: merged, sort: MERGED_AT_DESC,"),
                "{done}"
            );
        }
    }

    #[test]
    fn a_branch_search_sends_its_names_as_variables() {
        let branch = r#"fix/"quote" }{ brace"#;
        let search = Search::Branch {
            project: "group/app".into(),
            branch: branch.into(),
        };
        let query = search.query(Status::Open);
        assert!(query.contains("sourceBranches: [$branch]"), "{query}");
        assert!(!query.contains("quote"), "{query}");
        let (base, server) = mock(vec![(
            "200 OK",
            project_rows(rows(vec![row(1, "group/app")], None)),
        )]);
        search_with(&client(base, None), &search, Status::Open).unwrap();
        let sent = server.join().unwrap().remove(0);
        let body: Value = serde_json::from_str(sent.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["variables"]["project"], "group/app");
        assert_eq!(body["variables"]["branch"], branch);
    }

    #[test]
    fn rows_from_nested_projects_keep_their_own_path() {
        let list = rows(vec![row(1, "group/app"), row(2, "group/deep/er/lib")], None);
        let (base, server) = mock(vec![("200 OK", project_rows(list))]);
        let found = search_with(
            &client(base, None),
            &Search::Project("group/app".into()),
            Status::Open,
        )
        .unwrap();
        assert!(!found.truncated);
        assert_eq!(found.entries[1].pr.label(), "group/deep/er/lib!2");
        assert!(found.entries[1].draft && !found.entries[0].draft);
        assert!(server.join().unwrap()[0].contains(r#""project":"group/app""#));
    }

    #[test]
    fn an_open_list_reads_one_page_and_says_when_there_is_more() {
        let (base, server) = mock(vec![(
            "200 OK",
            project_rows(rows(vec![row(1, "g/p")], Some("MORE"))),
        )]);
        let found = search_with(
            &client(base, None),
            &Search::Project("g/p".into()),
            Status::Open,
        )
        .unwrap();
        assert!(found.truncated);
        assert_eq!(server.join().unwrap().len(), 1);
    }

    fn merged(number: u64) -> Value {
        let mut merged = row(number, "g/p");
        merged["mergedAt"] = json!("2026-12-03T08:00:00Z");
        merged
    }

    /// A merged list read from `answers`, and the requests it took.
    fn done(answers: Vec<(&'static str, String)>) -> (SearchResults, Vec<String>) {
        let (base, server) = mock(answers);
        let found = search_with(
            &client(base, None),
            &Search::Project("g/p".into()),
            Status::Done,
        )
        .unwrap();
        (found, server.join().unwrap())
    }

    #[test]
    fn a_merged_list_keeps_its_rows_when_a_later_page_fails() {
        let (found, _) = done(vec![
            ("200 OK", project_rows(rows(vec![merged(1)], Some("MORE")))),
            ("502 Bad Gateway", String::new()),
        ]);
        assert!(found.truncated);
        assert_eq!(
            found.entries[0].ended,
            Some(Ended {
                how: Ending::Merged,
                at: "2026-12-03T08:00:00Z".into()
            })
        );
    }

    #[test]
    fn a_merged_list_keeps_its_rows_when_a_later_page_has_no_project() {
        let lost = json!({"data": {"currentUser": null, "project": null}}).to_string();
        let (found, _) = done(vec![
            ("200 OK", project_rows(rows(vec![merged(1)], Some("MORE")))),
            ("200 OK", lost),
        ]);
        assert!(found.truncated);
        assert_eq!(found.entries.len(), 1);
    }

    #[test]
    fn a_merged_list_keeps_its_rows_when_a_later_page_has_no_rows() {
        let (found, _) = done(vec![
            ("200 OK", project_rows(rows(vec![merged(1)], Some("MORE")))),
            ("200 OK", project_rows(Value::Null)),
        ]);
        assert!(found.truncated);
        assert_eq!(found.entries.len(), 1);
    }

    #[test]
    fn a_merged_list_reads_each_page_from_where_the_last_ended() {
        let (found, requests) = done(vec![
            (
                "200 OK",
                project_rows(rows(vec![merged(1)], Some("CURSOR"))),
            ),
            ("200 OK", project_rows(rows(vec![merged(2)], None))),
        ]);
        assert!(!found.truncated);
        assert_eq!(found.entries.len(), 2);
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].contains(r#""after""#), "{}", requests[0]);
        assert!(
            requests[1].contains(r#""after":"CURSOR""#),
            "{}",
            requests[1]
        );
    }

    #[test]
    fn a_merged_list_reads_three_pages_at_most() {
        let page = |number, next| {
            (
                "200 OK",
                project_rows(rows(vec![merged(number)], Some(next))),
            )
        };
        let (base, listener, server) =
            mock_open(vec![page(1, "ONE"), page(2, "TWO"), page(3, "THREE")]);
        let found = search_with(
            &client(base, None),
            &Search::Project("g/p".into()),
            Status::Done,
        )
        .unwrap();
        assert_eq!(server.join().unwrap().len(), 3);
        assert!(found.truncated);
        assert_eq!(found.entries.len(), 3);
        // A fourth request would be waiting to be accepted.
        let fourth = listener.accept().err().map(|e| e.kind());
        assert_eq!(fourth, Some(std::io::ErrorKind::WouldBlock));
    }

    #[test]
    fn more_rows_without_a_place_to_continue_are_truncated() {
        let mut list = rows(vec![merged(1)], None);
        list["pageInfo"]["hasNextPage"] = json!(true);
        let (found, _) = done(vec![("200 OK", project_rows(list))]);
        assert!(found.truncated);
        assert_eq!(found.entries.len(), 1);
    }

    #[test]
    fn a_first_page_without_rows_is_an_error_not_an_empty_list() {
        let (base, server) = mock(vec![("200 OK", project_rows(Value::Null))]);
        let failed = search_with(
            &client(base, None),
            &Search::Project("g/p".into()),
            Status::Open,
        )
        .err()
        .expect("no rows");
        assert!(
            matches!(failed, GitLabFailed::Unreadable { .. }),
            "{failed}"
        );
        server.join().unwrap();
    }

    #[test]
    fn your_own_lists_ask_you_to_sign_in() {
        let signed_out = json!({"data": {"currentUser": null}}).to_string();
        let (base, server) = mock(vec![("200 OK", signed_out)]);
        let failed = search_with(&client(base, None), &Search::Authored, Status::Open)
            .err()
            .expect("signed out");
        assert!(matches!(failed, GitLabFailed::SignIn { .. }), "{failed}");
        server.join().unwrap();
    }

    #[test]
    fn a_project_you_cannot_see_is_named() {
        let none = json!({"data": {"currentUser": {"username": "ann"}, "project": null}});
        let (base, server) = mock(vec![("200 OK", none.to_string())]);
        let failed = search_with(
            &client(base, None),
            &Search::Project("group/app".into()),
            Status::Open,
        )
        .err()
        .expect("missing");
        let text = failed.to_string();
        assert!(text.contains("group/app") && text.contains("ann"), "{text}");
        server.join().unwrap();
    }

    #[test]
    fn an_answer_with_errors_is_not_called_signed_out() {
        let errors = json!({"errors": [{"message": "Timeout on validation"}], "data": null});
        assert_eq!(
            after_glab(Ok(errors), true),
            Next::AskApi("Timeout on validation".into())
        );
    }

    #[test]
    fn an_answer_over_the_limit_is_said_to_be_too_big() {
        let big = "x".repeat(MAX_JSON_BYTES as usize + 1024);
        let (base, thread) = mock(vec![("200 OK", big)]);
        let failed = client(base, Some("fixture-token"))
            .ask("{ x }", &[])
            .err()
            .expect("too big");
        let _ = thread.join();
        let text = failed.to_string();
        assert!(text.contains("8 MiB"), "{text}");
        assert!(!text.contains("Could not reach"), "{text}");
    }

    fn glab_said(me: Option<&str>, said: &str, glab_down: bool) -> Answer {
        Answer {
            data: json!({}),
            me: me.map(str::to_owned),
            said: format!(" `glab` said: {said}"),
            glab_down,
        }
    }

    #[test]
    fn a_glab_failure_leads_when_a_private_project_looks_missing() {
        let host = client("https://gitlab.example.com".into(), None);
        let answer = glab_said(None, "timed out after 12 seconds", true);
        let text = host.missing("g/p".into(), &answer).to_string();
        let lead = text.find("timed out after 12 seconds").expect(&text);
        assert!(lead < text.find("sign in").expect(&text), "{text}");
        assert!(
            text.contains("look missing") && text.contains("Try again"),
            "{text}"
        );
        assert!(text.matches("timed out").count() == 1, "{text}");
        // Signed in through the API, the answer is the API's, with the note after.
        let answer = glab_said(Some("ann"), "timed out after 12 seconds", true);
        let text = host.missing("g/p".into(), &answer).to_string();
        assert!(
            text.contains("ann") && text.ends_with("12 seconds"),
            "{text}"
        );
    }

    #[test]
    fn try_again_is_said_only_when_glab_did_not_run() {
        let host = client("https://gitlab.example.com".into(), None);
        let refused = glab_said(None, "401 Unauthorized", false);
        let text = host.missing("g/p".into(), &refused).to_string();
        assert!(text.contains("401 Unauthorized"), "{text}");
        assert!(!text.contains("Try again"), "{text}");
        let text = host.signed_out(&refused).to_string();
        assert!(!text.contains("Try again"), "{text}");
    }

    #[test]
    fn the_sign_in_message_is_about_your_lists_not_a_missing_project() {
        let host = client("https://gitlab.example.com".into(), None);
        let down = glab_said(None, "timed out after 12 seconds", true);
        let text = host.signed_out(&down).to_string();
        assert!(text.contains("timed out after 12 seconds"), "{text}");
        assert!(text.contains("Try again"), "{text}");
        assert!(!text.contains("look missing"), "{text}");
        assert!(text.matches("timed out").count() == 1, "{text}");
    }

    #[test]
    fn the_end_of_a_file_is_asked_for_and_told_from_the_whole() {
        let read = |status: &'static str, body: &str| {
            let (base, thread) = mock(vec![(status, body.to_owned())]);
            let read = client(base, Some("fixture-token")).tail("projects/42/jobs/7/trace", 8);
            (read, thread.join().unwrap().remove(0).to_ascii_lowercase())
        };
        let (part, request) = read(
            "206 Partial Content\r\nContent-Range: bytes 12-19/20",
            "the end.",
        );
        assert!(request.contains("range: bytes=-8\r\n"), "{request}");
        assert!(request.contains("private-token: fixture-token\r\n"));
        let part = part.unwrap();
        assert_eq!((&part.bytes[..], part.cut), (&b"the end."[..], true));
        // The whole file fits, or the server has no ranges.
        for status in [
            "206 Partial Content\r\nContent-Range: bytes 0-3/4",
            "200 OK",
        ] {
            let part = read(status, "all.").0.unwrap();
            assert_eq!((&part.bytes[..], part.cut), (&b"all."[..], false));
        }
        assert!(
            read("416 Range Not Satisfiable", "")
                .0
                .unwrap()
                .bytes
                .is_empty()
        );
    }

    #[test]
    fn a_tail_that_cannot_be_read_says_why() {
        let read = |status: &'static str, body: &str| {
            let (base, thread) = mock(vec![(status, body.to_owned())]);
            let read = client(base, Some("fixture-token")).tail("projects/42", 8);
            thread.join().unwrap();
            read.err().unwrap()
        };
        assert!(matches!(
            read("403 Forbidden", ""),
            FileFailed::Refused(403)
        ));
        assert!(matches!(read("200 OK", "just nine"), FileFailed::TooBig));
        // Signed out, nothing is asked.
        assert!(matches!(
            client("http://127.0.0.1:1".into(), None).tail("projects/42", 8),
            Err(FileFailed::SignedOut)
        ));
        assert!(matches!(
            client("http://127.0.0.1:1".into(), Some("fixture-token")).tail("projects/42", 8),
            Err(FileFailed::Read(_))
        ));
    }

    #[test]
    fn a_server_asked_too_often_says_how_long_to_wait() {
        for (status, wait) in [
            ("429 Too Many Requests\r\nRetry-After: 30", Some(30)),
            ("429 Too Many Requests\r\nRetry-After: soon", None),
            ("429 Too Many Requests", None),
        ] {
            let (base, thread) = mock(vec![(status, String::new())]);
            let read = client(base, Some("fixture-token")).tail("projects/42", 8);
            thread.join().unwrap();
            let Err(FileFailed::Throttled(said)) = read else {
                panic!("{status}: {:?}", read.err());
            };
            assert_eq!(said, wait.map(Duration::from_secs), "{status}");
        }
    }

    #[test]
    fn a_second_sign_in_is_tried_and_a_wait_is_not_forgotten() {
        let sign_ins = || ["one", "two"].map(|token| ("private-token", token.to_owned()));
        let wait = Some(Duration::from_secs(30));
        let read = first_read(sign_ins().into_iter(), |(_, token)| match token.as_str() {
            "one" => Err(FileFailed::Throttled(wait)),
            _ => Ok(Part {
                bytes: b"log".to_vec(),
                cut: false,
            }),
        });
        assert_eq!(read.unwrap().bytes, b"log");
        for throttled in ["one", "two"] {
            let read = first_read(sign_ins().into_iter(), |(_, token)| {
                Err(match token == throttled {
                    true => FileFailed::Throttled(wait),
                    false => FileFailed::Refused(401),
                })
            });
            assert!(
                matches!(read, Err(FileFailed::Throttled(said)) if said == wait),
                "{throttled}"
            );
        }
        // The longest wait counts when both were asked too often.
        let short = Some(Duration::from_secs(1));
        for waits in [[None, wait], [wait, None], [short, wait], [wait, short]] {
            let read = first_read(sign_ins().into_iter(), |(_, token)| {
                Err(FileFailed::Throttled(waits[usize::from(token == "two")]))
            });
            assert!(
                matches!(read, Err(FileFailed::Throttled(said)) if said == wait),
                "{waits:?}"
            );
        }
    }

    #[test]
    fn the_wait_storage_asks_for_is_not_gitlabs() {
        let throttled = "429 Too Many Requests\r\nRetry-After: 30";
        let (storage, stored) = mock(vec![(throttled, String::new())]);
        let moved = format!("302 Found\r\nLocation: {storage}/bucket/log?signed=1");
        let (base, asked) = mock(vec![(moved.leak(), String::new())]);
        let read = client(base, Some("fixture-token")).tail("projects/42", 8);
        asked.join().unwrap();
        stored.join().unwrap();
        assert!(matches!(read, Err(FileFailed::Throttled(None))));
    }

    #[test]
    fn the_storage_a_tail_moved_to_gets_the_range_and_not_the_token() {
        let (storage, stored) = mock(vec![("200 OK", "log".into())]);
        let moved = format!("302 Found\r\nLocation: {storage}/bucket/log?signed=1");
        let (base, asked) = mock(vec![(moved.leak(), String::new())]);
        let part = client(base, Some("fixture-token")).tail("projects/42", 8);
        assert_eq!(part.unwrap().bytes, b"log");
        assert!(asked.join().unwrap()[0].contains("fixture-token"));
        let request = stored.join().unwrap().remove(0);
        assert!(!request.contains("fixture-token"), "{request}");
        assert!(request.to_ascii_lowercase().contains("range: bytes=-8\r\n"));
    }
}
