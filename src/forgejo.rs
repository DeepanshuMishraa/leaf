//! Forgejo PR and issue reads through `/api/v1`, with an optional `fj` for patches.

use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use url::{Position, Url};

use crate::pr::{
    self, Detail, Ended, Ending, Entry, Event, EventKind, Host, Kind, Mergeability, PrRef,
    Reviewer, SearchResults, State, Status, Verdict,
};

const CODEBERG: &str = "codeberg.org";
const PAGE_LIMIT: usize = 50;
const MAX_PAGES: usize = 3;
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
const FJ_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const FJ_DIFF_TIMEOUT: Duration = Duration::from_secs(12);
const FJ_DIAGNOSTIC_BYTES: u64 = 64 * 1024;
pub(crate) const READ_ONLY: &str =
    "Forgejo is read-only in leaf. Open this page in your browser to make changes.";

static FJ: LazyLock<bool> = LazyLock::new(|| {
    let mut command = fj();
    command.arg("version");
    run_cli(command, FJ_PROBE_TIMEOUT, FJ_DIAGNOSTIC_BYTES).is_ok_and(|out| out.status.success())
});

static CONFIGURED: LazyLock<Option<Instance>> =
    LazyLock::new(|| Instance::configured(std::env::var("FORGEJO_HOST").ok()?.trim()));

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};

    // Self-hosted instances can use a CA installed on the local system.
    let native = rustls_native_certs::load_native_certs().certs;
    let tls = if native.is_empty() {
        TlsConfig::default()
    } else {
        let roots = native
            .iter()
            .map(|cert| Certificate::from_der(cert.as_ref()).to_owned());
        TlsConfig::builder()
            .root_certs(RootCerts::from(roots))
            .build()
    };
    ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into()
});

/// An HTTPS authority, including the port when it isn't the default.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Instance(String);

impl Instance {
    fn configured(input: &str) -> Option<Self> {
        let input = if input.contains("://") {
            input.to_owned()
        } else {
            format!("https://{input}")
        };
        let url = Url::parse(&input).ok()?;
        if url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || matches!(url.host_str()?, "github.com" | "gitlab.com")
        {
            return None;
        }
        Self::of_url(&url)
    }

    fn of_url(url: &Url) -> Option<Self> {
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        Some(Self(
            url[Position::BeforeHost..Position::AfterPort].to_owned(),
        ))
    }

    fn known(url: &Url, configured: Option<&Self>) -> Option<Self> {
        let host = Self::of_url(url)?;
        (host.0 == CODEBERG || Some(&host) == configured).then_some(host)
    }

    pub(crate) fn authority(&self) -> &str {
        &self.0
    }

    pub(crate) fn origin(&self) -> String {
        format!("https://{}", self.0)
    }

    fn accepts_token(&self, configured: Option<&Self>, host_is_set: bool) -> bool {
        // A misspelled setting must not send a self-hosted token to Codeberg.
        if host_is_set {
            configured == Some(self)
        } else {
            self.0 == CODEBERG
        }
    }

    fn token(&self) -> Option<String> {
        if !self.accepts_token(
            CONFIGURED.as_ref(),
            std::env::var_os("FORGEJO_HOST").is_some(),
        ) {
            return None;
        }
        std::env::var("FORGEJO_TOKEN")
            .ok()
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
    }
}

pub(crate) fn parse_link(input: &str) -> Option<(PrRef, Kind)> {
    link(input, CONFIGURED.as_ref())
}

fn link(input: &str, configured: Option<&Instance>) -> Option<(PrRef, Kind)> {
    let url = Url::parse(input).ok()?;
    let instance = Instance::known(&url, configured)?;
    let mut path = url.path_segments()?;
    let repo = project(path.next()?, path.next()?)?;
    let kind = match path.next()? {
        "pulls" => Kind::Pull,
        "issues" => Kind::Issue,
        _ => return None,
    };
    let number = path.next()?;
    let number = match kind {
        Kind::Pull => number
            .strip_suffix(".diff")
            .or_else(|| number.strip_suffix(".patch"))
            .unwrap_or(number),
        Kind::Issue => number,
    }
    .parse()
    .ok()
    .filter(|&number| number > 0)?;
    Some((
        PrRef {
            repo,
            number,
            host: Host::Forgejo(instance),
        },
        kind,
    ))
}

/// Git uses its own SSH port. Use the configured web origin for SSH remotes
/// on that hostname; an HTTPS remote must match the actual web origin.
pub(crate) fn remote(input: &str) -> Option<(Instance, String)> {
    remote_on(input, CONFIGURED.as_ref())
}

fn remote_on(input: &str, configured: Option<&Instance>) -> Option<(Instance, String)> {
    let parsed = if input.contains("://") {
        Url::parse(input).ok()?
    } else {
        let (authority, path) = input.split_once(':')?;
        if !authority.contains('@') {
            return None;
        }
        Url::parse(&format!(
            "ssh://{authority}/{}",
            path.trim_start_matches('/')
        ))
        .ok()?
    };
    let host = match parsed.scheme() {
        "https" => {
            let mut url = parsed.clone();
            url.set_password(None).ok()?;
            url.set_username("").ok()?;
            Instance::known(&url, configured)?
        }
        "ssh" | "git" => {
            let name = parsed.host_str()?;
            configured
                .filter(|instance| {
                    Url::parse(&instance.origin())
                        .ok()
                        .and_then(|u| u.host_str().map(|host| host.eq_ignore_ascii_case(name)))
                        .unwrap_or(false)
                })
                .cloned()
                .or_else(|| {
                    name.eq_ignore_ascii_case(CODEBERG)
                        .then(|| Instance(CODEBERG.into()))
                })?
        }
        _ => return None,
    };
    let path = parsed.path().trim_matches('/');
    let (owner, repo) = path.split_once('/')?;
    Some((
        host,
        project(owner, repo.strip_suffix(".git").unwrap_or(repo))?,
    ))
}

pub(crate) fn parse_short(target: &str, instance: &Instance, here: &str) -> Option<PrRef> {
    let (repo, number) =
        if let Some((repo, number)) = target.split_once('#').filter(|(repo, _)| !repo.is_empty()) {
            let (owner, name) = repo.split_once('/')?;
            (project(owner, name)?, number)
        } else {
            (here.to_owned(), target.trim_start_matches('#'))
        };
    let number = number.parse().ok().filter(|&number| number > 0)?;
    Some(PrRef {
        repo,
        number,
        host: Host::Forgejo(instance.clone()),
    })
}

fn project(owner: &str, name: &str) -> Option<String> {
    let valid = |s: &str| {
        !s.is_empty()
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (valid(owner) && valid(name)).then(|| format!("{owner}/{name}"))
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ForgejoFailed {
    #[error(
        "Leaf reads Forgejo diffs but doesn't post line comments. Post them on the pull request in your browser."
    )]
    LineComment,
    #[error("{api} `fj` also failed ({cli}).")]
    DiffFallback {
        api: Box<ForgejoFailed>,
        cli: String,
    },
    #[error("Forgejo at {host} returned HTTP {status} for `{path}`. {hint}")]
    Http {
        host: String,
        path: String,
        status: u16,
        hint: &'static str,
    },
    #[error(
        "Could not read `{path}` from Forgejo at {host} ({cause}). Check the connection and try `leaf pr` or `leaf diff` again."
    )]
    Read {
        host: String,
        path: String,
        cause: String,
    },
    #[error(
        "Forgejo at {host} returned an unexpected answer for `{path}` ({cause}). Open the item in your browser to check it."
    )]
    Invalid {
        host: String,
        path: String,
        cause: String,
    },
}

struct Api {
    base: String,
    token: Option<String>,
}

struct PageHeaders {
    linked: bool,
    next: bool,
    total: Option<usize>,
}

#[derive(PartialEq, Eq)]
enum Pagination {
    Links,
    Timeline,
    Reviews,
}

struct Pages {
    items: Vec<Value>,
    truncated: bool,
}

impl Api {
    fn new(instance: &Instance) -> Self {
        Self {
            base: instance.origin(),
            token: instance.token(),
        }
    }

    fn invalid(&self, path: &str, cause: impl ToString) -> ForgejoFailed {
        ForgejoFailed::Invalid {
            host: self.base.clone(),
            path: path.to_owned(),
            cause: cause.to_string(),
        }
    }

    fn get(
        &self,
        path: &str,
        accept: &str,
        limit: u64,
    ) -> Result<(String, PageHeaders), ForgejoFailed> {
        let read = |cause: ureq::Error| ForgejoFailed::Read {
            host: self.base.clone(),
            path: path.to_owned(),
            cause: cause.to_string(),
        };
        let url = format!("{}/api/v1/{path}", self.base);
        let mut request = AGENT
            .get(&url)
            .header("user-agent", "leaf-reader")
            .header("accept", accept);
        if let Some(token) = &self.token {
            request = request.header("authorization", format!("token {token}"));
        }
        let mut response = request.call().map_err(read)?;
        if response.status() != 200 {
            let status = response.status().as_u16();
            let hint = match status {
                300..=399 => {
                    "Use the server's final HTTPS address in FORGEJO_HOST and in the link; leaf does not follow API redirects."
                }
                401 | 403 | 404 => {
                    "Check the link and repository access. For a private repository, set FORGEJO_HOST to its HTTPS origin and FORGEJO_TOKEN to a token with read access."
                }
                429 => "Wait a minute, then reload.",
                _ => "Check the server before trying again.",
            };
            return Err(ForgejoFailed::Http {
                host: self.base.clone(),
                path: path.to_owned(),
                status,
                hint,
            });
        }
        // Use the pagination relation, never a URL supplied by the server.
        let headers = response.headers();
        let next = headers
            .get_all("link")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|links| {
                links.split(',').any(|link| {
                    link.split(';')
                        .skip(1)
                        .any(|param| param.trim() == "rel=\"next\"")
                })
            });
        let page = PageHeaders {
            linked: headers.contains_key("link"),
            next,
            total: headers
                .get("x-total-count")
                .and_then(|v| v.to_str().ok()?.parse().ok()),
        };
        let bytes = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(read)?;
        let body = String::from_utf8_lossy(&bytes).into_owned();
        Ok((body, page))
    }

    fn json(&self, path: &str) -> Result<(Value, PageHeaders), ForgejoFailed> {
        let (body, page) = self.get(path, "application/json", MAX_JSON_BYTES)?;
        let json = serde_json::from_str(&body).map_err(|e| self.invalid(path, e))?;
        Ok((json, page))
    }

    fn pages(
        &self,
        path: &str,
        query: &str,
        max_pages: usize,
        pagination: Pagination,
    ) -> Result<Pages, ForgejoFailed> {
        let mut items = Vec::new();
        let mut more = false;
        for page in 1..=max_pages {
            let request = format!("{path}?{query}limit={PAGE_LIMIT}&page={page}");
            let (json, headers) = self.json(&request)?;
            let batch = match json {
                Value::Array(batch) => batch,
                Value::Null if pagination == Pagination::Timeline => Vec::new(),
                _ => return Err(self.invalid(path, "expected a list")),
            };
            items.extend(batch);
            more = if headers.linked {
                headers.next
            } else {
                match pagination {
                    Pagination::Links => false,
                    // Forgejo can filter timeline rows after paging, including
                    // every row on a page. Older servers count only that page.
                    Pagination::Timeline => true,
                    // Older servers can omit other users' pending reviews
                    // after paging, leaving an empty page before visible reviews.
                    Pagination::Reviews => headers.total.is_none_or(|total| items.len() < total),
                }
            };
            if !more {
                break;
            }
        }
        Ok(Pages {
            items,
            truncated: more,
        })
    }

    fn patch(&self, repo: &str, number: u64, limit: u64) -> Result<String, ForgejoFailed> {
        let path = format!("repos/{repo}/pulls/{number}.diff");
        let (patch, _) = self.get(&path, "text/plain", limit)?;
        if is_patch(&patch) {
            Ok(patch)
        } else {
            Err(self.invalid(&path, "expected a Git patch"))
        }
    }
}

fn is_patch(patch: &str) -> bool {
    patch.trim().is_empty() || patch.starts_with("diff --git ")
}

pub(crate) fn fetch_patch(
    host: &str,
    repo: &str,
    number: u64,
    limit: u64,
) -> Result<String, ForgejoFailed> {
    let instance = Instance(host.to_owned());
    let cli = if *FJ {
        match cli_patch(&instance, repo, number, limit) {
            Ok(patch) => return Ok(patch),
            Err(cause) => Some(cause),
        }
    } else {
        None
    };
    Api::new(&instance)
        .patch(repo, number, limit)
        .map_err(|api| match cli {
            Some(cli) => ForgejoFailed::DiffFallback {
                api: Box::new(api),
                cli,
            },
            None => api,
        })
}

fn fj() -> Command {
    let mut command = Command::new("fj");
    // The API token is for leaf's requests. The CLI uses its own login.
    command.env_remove("FORGEJO_TOKEN").stdin(Stdio::null());
    command
}

fn fj_diff_args(instance: &Instance, repo: &str, number: u64) -> [String; 6] {
    [
        "-H".into(),
        instance.origin(),
        "pr".into(),
        "view".into(),
        format!("{repo}#{number}"),
        "diff".into(),
    ]
}

fn run_cli(command: Command, timeout: Duration, limit: u64) -> Result<Output, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        use futures_util::future::try_join;
        let mut child = tokio::process::Command::from(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // Drain both pipes while waiting. Dropping the timed-out future also
        // drops its pipes, even if a wrapper left them open in a subprocess.
        let done = async {
            let read = try_join(
                read_cli(stdout, limit, "stdout"),
                read_cli(stderr, FJ_DIAGNOSTIC_BYTES, "stderr"),
            );
            let wait = async { child.wait().await.map_err(|e| e.to_string()) };
            let ((stdout, stderr), status) = try_join(read, wait).await?;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        };
        let failure = match tokio::time::timeout(timeout, done).await {
            Ok(Ok(output)) => return Ok(output),
            Ok(Err(cause)) => cause,
            Err(_) => format!("timed out after {} seconds", timeout.as_secs_f64()),
        };
        let _ = child.start_kill();
        let _ = child.wait().await;
        Err(failure)
    })
}

async fn read_cli(
    pipe: Option<impl AsyncRead + Unpin>,
    limit: u64,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let pipe = pipe.ok_or_else(|| format!("could not capture {name}"))?;
    pipe.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!("{name} exceeded the {limit}-byte limit"));
    }
    Ok(bytes)
}

fn cli_patch(instance: &Instance, repo: &str, number: u64, limit: u64) -> Result<String, String> {
    let mut command = fj();
    command.args(fj_diff_args(instance, repo, number));
    let output = run_cli(command, FJ_DIFF_TIMEOUT, limit)?;
    decode_patch(output)
}

fn decode_patch(output: Output) -> Result<String, String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let cause = stderr.trim();
        return Err(if cause.is_empty() {
            format!("exited with {}", output.status)
        } else {
            cause.to_owned()
        });
    }
    let patch = String::from_utf8(output.stdout)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    if !is_patch(&patch) {
        return Err("expected a Git patch".to_owned());
    }
    Ok(patch)
}

fn segment(kind: Kind) -> &'static str {
    match kind {
        Kind::Pull => "pulls",
        Kind::Issue => "issues",
    }
}

pub(crate) fn search(
    instance: &Instance,
    repo: &str,
    kind: Kind,
    status: Status,
) -> Result<SearchResults, ForgejoFailed> {
    search_at(&Api::new(instance), instance, repo, kind, status)
}

fn search_at(
    api: &Api,
    instance: &Instance,
    repo: &str,
    kind: Kind,
    status: Status,
) -> Result<SearchResults, ForgejoFailed> {
    let path = format!("repos/{repo}/{}", segment(kind));
    let query = match (kind, status) {
        (Kind::Pull, Status::Open) => "state=open&sort=recentupdate&",
        (Kind::Pull, Status::Done) => "state=closed&sort=recentclose&",
        (Kind::Issue, Status::Open) => "type=issues&state=open&sort=recentupdate&",
        (Kind::Issue, Status::Done) => "type=issues&state=closed&sort=recentupdate&",
    };
    // The open lists poll while visible. Ask only for the first page;
    // the merged list needs more room because it filters out unmerged PRs.
    let pages = if status == Status::Open { 1 } else { MAX_PAGES };
    let scanned = api.pages(&path, query, pages, Pagination::Links)?;
    let entries = scanned
        .items
        .iter()
        .filter_map(|item| entry(instance, repo, kind, status, item))
        .collect();
    Ok(SearchResults {
        entries,
        truncated: scanned.truncated,
    })
}

fn entry(
    instance: &Instance,
    repo: &str,
    kind: Kind,
    status: Status,
    item: &Value,
) -> Option<Entry> {
    let number = item["number"].as_u64().filter(|&number| number > 0)?;
    if kind == Kind::Issue && !item["pull_request"].is_null() {
        return None;
    }
    let state = state(item, kind)?;
    let ended = match (status, state) {
        (Status::Open, State::Open | State::Draft) => None,
        (Status::Done, State::Merged) => Some(Ended {
            how: Ending::Merged,
            at: date(item, "merged_at"),
        }),
        (Status::Done, State::Completed) => Some(Ended {
            how: Ending::Completed,
            at: date(item, "closed_at"),
        }),
        _ => return None,
    };
    Some(Entry {
        pr: PrRef {
            repo: repo.to_owned(),
            number,
            host: Host::Forgejo(instance.clone()),
        },
        title: pr::text(item, "title"),
        author: pr::login(item, "user"),
        updated: date(item, "updated_at"),
        draft: state == State::Draft,
        ended,
    })
}

fn state(page: &Value, kind: Kind) -> Option<State> {
    match (kind, page["state"].as_str()?) {
        (Kind::Pull, _) if page["merged"] == true => Some(State::Merged),
        (Kind::Pull, "closed") => Some(State::Closed),
        (Kind::Pull, "open")
            if page["draft"].as_bool().unwrap_or_else(|| {
                page["title"]
                    .as_str()
                    .is_some_and(|title| title.starts_with("WIP:") || title.starts_with("Draft:"))
            }) =>
        {
            Some(State::Draft)
        }
        (Kind::Issue, "closed") => Some(State::Completed),
        (_, "open") => Some(State::Open),
        _ => None,
    }
}

pub(crate) fn view(pr: &PrRef, instance: &Instance, kind: Kind) -> Result<Detail, ForgejoFailed> {
    view_at(&Api::new(instance), pr, kind)
}

fn view_at(api: &Api, pr: &PrRef, kind: Kind) -> Result<Detail, ForgejoFailed> {
    let path = format!("repos/{}/{}/{}", pr.repo, segment(kind), pr.number);
    let (page, _) = api.json(&path)?;
    let state = state(&page, kind)
        .filter(|_| page["number"].as_u64() == Some(pr.number))
        .ok_or_else(|| api.invalid(&path, "expected the requested PR or issue"))?;
    if kind == Kind::Issue && !page["pull_request"].is_null() {
        return Err(api.invalid(
            &path,
            format!("this is a pull request; run `leaf pr {}`", pr.url()),
        ));
    }
    let timeline = api.pages(
        &format!("repos/{}/issues/{}/timeline", pr.repo, pr.number),
        "",
        MAX_PAGES,
        Pagination::Timeline,
    )?;
    let (commits, reviews) = if kind == Kind::Pull {
        (
            api.pages(
                &format!("{path}/commits"),
                "files=false&verification=false&",
                MAX_PAGES,
                Pagination::Links,
            )?
            .items,
            api.pages(
                &format!("{path}/reviews"),
                "",
                MAX_PAGES,
                Pagination::Reviews,
            )?
            .items,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(detail(
        pr.clone(),
        kind,
        state,
        &page,
        &timeline.items,
        &commits,
        &reviews,
    ))
}

fn detail(
    pr: PrRef,
    kind: Kind,
    state: State,
    page: &Value,
    timeline: &[Value],
    commits: &[Value],
    reviews: &[Value],
) -> Detail {
    let author = pr::login(page, "user");
    let mut events = vec![Event {
        id: None,
        at: date(page, "created_at"),
        actor: author.clone(),
        kind: EventKind::Opened,
    }];
    events.extend(timeline.iter().filter_map(|item| {
        let kind = match item["type"].as_str()? {
            "comment" => EventKind::Comment {
                body: pr::text(item, "body"),
            },
            "close" => EventKind::Closed,
            "merge_pull" => EventKind::Merged,
            _ => return None,
        };
        Some(Event {
            id: item["id"].as_u64().map(|id| format!("comment-{id}")),
            at: date(item, "created_at"),
            actor: pr::login(item, "user"),
            kind,
        })
    }));
    if !state.is_open() {
        let (stamp, actor, kind) = if state == State::Merged {
            ("merged_at", pr::login(page, "merged_by"), EventKind::Merged)
        } else {
            ("closed_at", String::new(), EventKind::Closed)
        };
        let at = date(page, stamp);
        if !at.is_empty()
            && !events
                .iter()
                .any(|event| event.kind == kind && pr::seconds(&event.at) == pr::seconds(&at))
        {
            events.push(Event {
                id: None,
                at,
                actor,
                kind,
            });
        }
    }
    events.extend(commits.iter().filter_map(|item| {
        let sha = item["sha"].as_str()?.to_owned();
        let headline = item["commit"]["message"]
            .as_str()?
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned();
        let actor = item["author"]["login"]
            .as_str()
            .or_else(|| item["commit"]["author"]["name"].as_str())
            .unwrap_or("ghost")
            .to_owned();
        let at = item["commit"]["committer"]["date"]
            .as_str()
            .unwrap_or_else(|| item["created"].as_str().unwrap_or_default());
        let at = utc(at);
        Some(Event {
            id: Some(sha.clone()),
            at,
            actor,
            kind: EventKind::Commit { sha, headline },
        })
    }));
    let mut reviewers: Vec<Reviewer> = pr::array(page, "requested_reviewers")
        .iter()
        .filter_map(|user| {
            Some(Reviewer {
                login: user["login"].as_str()?.to_owned(),
                verdict: Verdict::Requested,
            })
        })
        .collect();
    let mut latest = std::collections::BTreeMap::new();
    for item in reviews {
        let raw = pr::text(item, "state");
        let verdict = match raw.as_str() {
            "REQUEST_CHANGES" => Verdict::ChangesRequested,
            "COMMENT" => Verdict::Commented,
            _ => match Verdict::parse(&raw) {
                Some(verdict) => verdict,
                None => continue,
            },
        };
        let actor = pr::login(item, "user");
        let at = date(item, "submitted_at");
        if item["stale"] != true
            && item["dismissed"] != true
            && !matches!(verdict, Verdict::Commented | Verdict::Dismissed)
        {
            let time = pr::seconds(&at);
            let previous = latest.entry(actor.clone()).or_insert((time, verdict));
            if time >= previous.0 {
                *previous = (time, verdict);
            }
        }
        events.push(Event {
            id: item["id"].as_u64().map(|id| format!("review-{id}")),
            at,
            actor,
            kind: EventKind::Review {
                verdict,
                body: pr::text(item, "body"),
            },
        });
    }
    for (login, (_, verdict)) in latest {
        if !reviewers.iter().any(|reviewer| reviewer.login == login) {
            reviewers.push(Reviewer { login, verdict });
        }
    }
    events[1..].sort_by_key(|event| pr::seconds(&event.at));
    let names = |key: &str, field: &str| {
        pr::array(page, key)
            .iter()
            .filter_map(|item| item[field].as_str().map(str::to_owned))
            .collect()
    };
    Detail {
        pr,
        kind,
        state,
        author,
        assignees: names("assignees", "login"),
        title: pr::text(page, "title"),
        body: pr::text(page, "body"),
        updated: date(page, "updated_at"),
        base: pr::text(&page["base"], "ref"),
        head: pr::text(&page["head"], "ref"),
        head_sha: pr::text(&page["head"], "sha"),
        additions: pr::number(page, "additions"),
        deletions: pr::number(page, "deletions"),
        labels: names("labels", "name"),
        reviewers,
        checks: Vec::new(),
        mergeability: if state.is_open() && page["mergeable"] == true {
            Mergeability::Ready
        } else {
            Mergeability::Unknown
        },
        methods: Vec::new(),
        can_write: false,
        media: Default::default(),
        timeline: events,
        inline_comments: pr::InlineComments::Complete,
    }
}

fn date(value: &Value, key: &str) -> String {
    utc(value[key].as_str().unwrap_or_default())
}

fn utc(stamp: &str) -> String {
    // The viewer reads UTC dates. Forgejo can send the server's local offset.
    let Some(instant) = stamp.get(19..).and_then(|zone| {
        let zone = zone.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
        let [sign @ (b'+' | b'-'), _, _, b':', _, _] = zone.as_bytes() else {
            return None;
        };
        let hours = zone[1..3].parse::<i64>().ok()?;
        let minutes = zone[4..6].parse::<i64>().ok()?;
        let offset = if *sign == b'+' {
            hours * 3600 + minutes * 60
        } else {
            -(hours * 3600 + minutes * 60)
        };
        Some(pr::seconds(stamp)? - offset)
    }) else {
        return stamp.to_owned();
    };
    // Invert the viewer's civil date calculation after applying the offset.
    let days = instant.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let seconds = instant.rem_euclid(86_400);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn fj_is_passed_the_pull_requests_host_and_repo() {
        let host = Instance::configured("forge.example.org:8443").unwrap();
        assert_eq!(
            fj_diff_args(&host, "a/b", 7),
            [
                "-H",
                "https://forge.example.org:8443",
                "pr",
                "view",
                "a/b#7",
                "diff"
            ]
        );
    }

    #[test]
    fn server_dates_are_converted_to_utc_even_when_the_day_changes() {
        assert_eq!(utc("2026-01-01T00:38:46.25+01:00"), "2025-12-31T23:38:46Z");
        assert_eq!(utc("2024-02-29T22:08:46-05:30"), "2024-03-01T03:38:46Z");
        assert_eq!(utc("2026-12-02T15:38:46Z"), "2026-12-02T15:38:46Z");
    }

    #[test]
    fn self_hosted_links_and_remotes_keep_the_web_port() {
        let host = Instance::configured("https://forge.example.org:8443/").unwrap();
        let (pr, kind) = link(
            "https://forge.example.org:8443/Org/project/pulls/5.diff",
            Some(&host),
        )
        .unwrap();
        assert_eq!(kind, Kind::Pull);
        assert_eq!(
            pr.url(),
            "https://forge.example.org:8443/Org/project/pulls/5"
        );
        assert_eq!(
            remote_on(
                "ssh://git@FORGE.example.org:2222/Org/project.git",
                Some(&host)
            ),
            Some((host.clone(), "Org/project".into()))
        );
        assert_eq!(
            remote_on(
                "https://forge.example.org:8443/Org/project.git",
                Some(&host)
            ),
            Some((host.clone(), "Org/project".into()))
        );
        assert!(remote_on("https://forge.example.org/Org/project.git", Some(&host)).is_none());
        for url in [
            "http://forge.example.org:8443/Org/project/pulls/5",
            "https://forge.example.org/Org/project/pulls/5",
            "https://forge.example.org:8443@elsewhere.test/Org/project/pulls/5",
            "https://forge.example.org:8443/Org/project%2Fextra/pulls/5",
        ] {
            assert!(link(url, Some(&host)).is_none(), "{url}");
        }
        assert!(link(&pr.url(), None).is_none());
    }

    #[test]
    fn a_private_token_belongs_only_to_its_configured_authority() {
        let codeberg = Instance::configured(CODEBERG).unwrap();
        let host = Instance::configured("forge.example.org:8443").unwrap();
        let another_port = Instance::configured("forge.example.org:9443").unwrap();
        assert!(codeberg.accepts_token(None, false));
        assert!(!codeberg.accepts_token(None, true));
        assert!(!codeberg.accepts_token(Some(&host), true));
        assert!(host.accepts_token(Some(&host), true));
        assert!(!another_port.accepts_token(Some(&host), true));
        assert!(!host.accepts_token(None, false));
        for bad in [
            "http://forge.example.org",
            "https://forge.example.org/forgejo",
            "https://user:pw@forge.example.org",
            "https://github.com",
        ] {
            assert!(Instance::configured(bad).is_none());
        }
    }

    #[test]
    fn the_lists_keep_drafts_and_merged_pulls_but_not_unmerged_closed_pulls() {
        let host = Instance::configured(CODEBERG).unwrap();
        let open = json!({"number": 1, "state": "open", "draft": true});
        assert!(
            entry(&host, "a/b", Kind::Pull, Status::Open, &open)
                .unwrap()
                .draft
        );
        let closed = json!({"number": 2, "state": "closed", "merged": false, "closed_at": "2026-12-02T15:38:46Z"});
        assert!(entry(&host, "a/b", Kind::Pull, Status::Done, &closed).is_none());
        assert_eq!(
            entry(&host, "a/b", Kind::Issue, Status::Done, &closed)
                .unwrap()
                .ended
                .unwrap()
                .how,
            Ending::Completed
        );
        let merged = json!({"number": 3, "state": "closed", "merged": true, "merged_at": "2026-12-02T15:38:46Z"});
        assert_eq!(
            entry(&host, "a/b", Kind::Pull, Status::Done, &merged)
                .unwrap()
                .ended
                .unwrap()
                .how,
            Ending::Merged
        );
        let pull_as_issue =
            json!({"number": 3, "state": "closed", "pull_request": {"merged": true}});
        assert!(entry(&host, "a/b", Kind::Issue, Status::Done, &pull_as_issue).is_none());
    }

    #[test]
    fn details_show_comments_reviews_and_commits_in_time_order() {
        let (pr, kind) = link("https://codeberg.org/a/b/pulls/4", None).unwrap();
        let page = json!({"title":"Fix", "state":"closed", "merged":true, "user":{"login":"author"},
            "created_at":"2026-12-02T11:00:00Z", "merged_at":"2026-12-02T15:02:00+02:00",
            "base":{"ref":"main"}, "head":{"ref":"fix", "sha":"abc"},
            "labels":[{"name":"bug"}], "requested_reviewers":[{"login":"new-reviewer"}]});
        let events = [
            json!({"id":5, "type":"comment", "body":"Thanks", "user":{"login":"author"}, "created_at":"2026-12-02T14:01:00+01:00"}),
            json!({"id":6,"type":"merge_pull","user":{"login":"owner"},"created_at":"2026-12-02T13:02:00Z"}),
        ];
        let commits = [
            json!({"sha":"abc", "created":"2026-12-02T12:30:00Z", "commit":{"message":"Fix\n\nDetails"}}),
        ];
        let reviews = [
            json!({"id":5,"state":"APPROVED","body":"Looks good","user":{"login":"reviewer"},"submitted_at":"2026-12-02T12:40:00Z"}),
        ];
        let d = detail(pr, kind, State::Merged, &page, &events, &commits, &reviews);
        assert_eq!(
            (&d.base[..], &d.head[..], &d.head_sha[..]),
            ("main", "fix", "abc")
        );
        assert_eq!(d.labels, ["bug"]);
        assert_eq!(
            d.reviewers.iter().map(|r| r.verdict).collect::<Vec<_>>(),
            [Verdict::Requested, Verdict::Approved]
        );
        assert_eq!(
            d.timeline
                .iter()
                .map(|e| e.id.as_deref())
                .collect::<Vec<_>>(),
            [
                None,
                Some("abc"),
                Some("review-5"),
                Some("comment-5"),
                Some("comment-6")
            ]
        );
        assert!(!d.can_write);
    }

    fn mock(
        responses: &[(&'static str, &'static str, &'static str, &'static str)],
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let responses = responses.to_vec();
        let thread = std::thread::spawn(move || {
            responses.into_iter().map(|(expected_line, status, headers, body)| {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    request.push_str(&line);
                    if line == "\r\n" || line.is_empty() { break; }
                }
                assert_eq!(request.lines().next().unwrap(), expected_line);
                write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len()).unwrap();
                request
            }).collect()
        });
        (base, thread)
    }

    #[test]
    fn pagination_stays_on_the_same_origin_and_uses_its_token() {
        let (base, thread) = mock(&[
            (
                "GET /api/v1/repos/a/b/issues?type=issues&limit=50&page=1 HTTP/1.1",
                "200 OK",
                "Link: <https://somewhere.invalid/next>; rel=\"next\"\r\n",
                "[1]",
            ),
            (
                "GET /api/v1/repos/a/b/issues?type=issues&limit=50&page=2 HTTP/1.1",
                "200 OK",
                "",
                "[2]",
            ),
        ]);
        let api = Api {
            base,
            token: Some("fixture-token".to_owned()),
        };
        assert_eq!(
            api.pages("repos/a/b/issues", "type=issues&", 3, Pagination::Links)
                .unwrap()
                .items,
            vec![json!(1), json!(2)]
        );
        assert!(thread.join().unwrap().iter().all(|req| {
            req.to_ascii_lowercase()
                .contains("authorization: token fixture-token\r\n")
        }));
    }

    #[test]
    fn an_issue_can_open_with_no_timeline_activity() {
        let (base, thread) = mock(&[
            (
                "GET /api/v1/repos/a/b/issues/4 HTTP/1.1",
                "200 OK",
                "",
                r#"{"number":4,"state":"open","title":"Still visible"}"#,
            ),
            (
                "GET /api/v1/repos/a/b/issues/4/timeline?limit=50&page=1 HTTP/1.1",
                "200 OK",
                "X-Total-Count: 0\r\n",
                "null",
            ),
            (
                "GET /api/v1/repos/a/b/issues/4/timeline?limit=50&page=2 HTTP/1.1",
                "200 OK",
                "",
                "null",
            ),
            (
                "GET /api/v1/repos/a/b/issues/4/timeline?limit=50&page=3 HTTP/1.1",
                "200 OK",
                "",
                "null",
            ),
        ]);
        let (issue, kind) = link("https://codeberg.org/a/b/issues/4", None).unwrap();
        let detail = view_at(&Api { base, token: None }, &issue, kind).unwrap();
        assert_eq!(detail.title, "Still visible");
        assert_eq!(detail.timeline.len(), 1);
        assert_eq!(detail.timeline[0].kind, EventKind::Opened);
        thread.join().unwrap();
    }

    #[test]
    fn a_filtered_timeline_page_does_not_hide_later_comments() {
        let (base, thread) = mock(&[
            (
                "GET /api/v1/timeline?limit=50&page=1 HTTP/1.1",
                "200 OK",
                "X-Total-Count: 1\r\n",
                "[1]",
            ),
            (
                "GET /api/v1/timeline?limit=50&page=2 HTTP/1.1",
                "200 OK",
                "X-Total-Count: 0\r\n",
                "null",
            ),
            (
                "GET /api/v1/timeline?limit=50&page=3 HTTP/1.1",
                "200 OK",
                "X-Total-Count: 1\r\n",
                "[3]",
            ),
        ]);
        let pages = Api { base, token: None }
            .pages("timeline", "", MAX_PAGES, Pagination::Timeline)
            .unwrap();
        assert_eq!(pages.items, [json!(1), json!(3)]);
        thread.join().unwrap();
    }

    #[test]
    fn pull_reviews_use_the_total_when_there_is_no_link() {
        let (base, thread) = mock(&[
            (
                "GET /api/v1/reviews?limit=50&page=1 HTTP/1.1",
                "200 OK",
                "X-Total-Count: 2\r\n",
                "[1]",
            ),
            (
                "GET /api/v1/reviews?limit=50&page=2 HTTP/1.1",
                "200 OK",
                "X-Total-Count: 2\r\n",
                "[2]",
            ),
        ]);
        let pages = Api { base, token: None }
            .pages("reviews", "", MAX_PAGES, Pagination::Reviews)
            .unwrap();
        assert_eq!(pages.items, [json!(1), json!(2)]);
        assert!(!pages.truncated);
        thread.join().unwrap();
    }

    #[test]
    fn a_filtered_empty_review_page_does_not_hide_later_approvals() {
        const TOTAL: &str = "X-Total-Count: 51\r\n";
        let (base, thread) = mock(&[
            (
                "GET /api/v1/reviews?limit=50&page=1 HTTP/1.1",
                "200 OK",
                TOTAL,
                "[]",
            ),
            (
                "GET /api/v1/reviews?limit=50&page=2 HTTP/1.1",
                "200 OK",
                TOTAL,
                r#"[{"state":"APPROVED","user":{"login":"reviewer"}}]"#,
            ),
            (
                "GET /api/v1/reviews?limit=50&page=3 HTTP/1.1",
                "200 OK",
                TOTAL,
                "[]",
            ),
        ]);
        let pages = Api { base, token: None }
            .pages("reviews", "", MAX_PAGES, Pagination::Reviews)
            .unwrap();
        assert_eq!(
            pages.items,
            [json!({"state":"APPROVED","user":{"login":"reviewer"}})]
        );
        thread.join().unwrap();
    }

    #[test]
    fn regular_lists_still_reject_null() {
        let (base, thread) = mock(&[(
            "GET /api/v1/repos/a/b/pulls?limit=50&page=1 HTTP/1.1",
            "200 OK",
            "",
            "null",
        )]);
        let api = Api { base, token: None };
        assert!(matches!(
            api.pages("repos/a/b/pulls", "", 1, Pagination::Links),
            Err(ForgejoFailed::Invalid { .. })
        ));
        thread.join().unwrap();
    }

    #[test]
    fn the_merged_list_reports_a_cap_even_if_every_scanned_pr_was_closed_unmerged() {
        let link = "Link: <https://elsewhere.invalid/next>; rel=\"next\"\r\n";
        let (base, thread) = mock(&[
            (
                "GET /api/v1/repos/a/b/pulls?state=closed&sort=recentclose&limit=50&page=1 HTTP/1.1",
                "200 OK",
                link,
                r#"[{"number":4,"state":"closed"}]"#,
            ),
            (
                "GET /api/v1/repos/a/b/pulls?state=closed&sort=recentclose&limit=50&page=2 HTTP/1.1",
                "200 OK",
                link,
                r#"[{"number":3,"state":"closed"}]"#,
            ),
            (
                "GET /api/v1/repos/a/b/pulls?state=closed&sort=recentclose&limit=50&page=3 HTTP/1.1",
                "200 OK",
                link,
                r#"[{"number":2,"state":"closed"}]"#,
            ),
        ]);
        let instance = Instance::configured(CODEBERG).unwrap();
        let results = search_at(
            &Api { base, token: None },
            &instance,
            "a/b",
            Kind::Pull,
            Status::Done,
        )
        .unwrap();
        assert!(results.entries.is_empty());
        assert!(results.truncated);
        thread.join().unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn the_cli_deadline_stops_a_stalled_process() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 30"]);
        let err = run_cli(command, Duration::from_millis(50), 100).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }

    #[test]
    #[cfg(unix)]
    fn the_cli_stops_when_either_pipe_exceeds_its_limit() {
        for (script, stream) in [
            ("while :; do printf '1234567890'; done", "stdout"),
            ("while :; do printf '1234567890' >&2; done", "stderr"),
        ] {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let err = run_cli(command, Duration::from_secs(5), 64).unwrap_err();
            assert!(err.starts_with(stream), "{err}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn the_cli_diff_keeps_the_last_context_line_and_trailing_spaces() {
        let patch = "diff --git a/demo.txt b/demo.txt\n@@ -1,2 +1,2 @@\n-old\n+new  \n \n";
        let mut command = Command::new("printf");
        command.args(["%s", patch]);
        let output = run_cli(command, Duration::from_secs(2), 1024).unwrap();
        assert_eq!(decode_patch(output).unwrap(), patch);
    }

    #[test]
    fn a_redirect_is_reported_instead_of_followed() {
        let (base, thread) = mock(&[(
            "GET /api/v1/repos/a/b/pulls/4.diff HTTP/1.1",
            "302 Found",
            "Location: https://somewhere.invalid/sign-in\r\n",
            "",
        )]);
        let api = Api {
            base,
            token: Some("fixture-token".to_owned()),
        };
        assert!(matches!(
            api.patch("a/b", 4, 1024),
            Err(ForgejoFailed::Http { status: 302, .. })
        ));
        thread.join().unwrap();
    }
}
