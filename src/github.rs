//! Fetches remote diffs in the patch format used by the reviewer.
//! Posting line comments is GitHub-only.

use std::fmt::Write as _;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use crate::comment::{Anchor, Side};
use crate::diff::Repo;
use crate::forgejo;
use crate::forgenet::{SYSTEM_TLS, past_renewal};

/// A diff larger than this is refused rather than held in memory.
const MAX_BYTES: u64 = 96 * 1024 * 1024;

/// Whether a command answers `--version`, asked once per run.
fn installed(command: &str) -> bool {
    Command::new(command)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

static GH: LazyLock<bool> = LazyLock::new(|| installed("gh"));

/// The GitLab CLI, asked first for a merge request's patch. It carries the
/// credentials it was signed in with, so a private project needs no token in
/// leaf's own environment; without it the page answers instead.
static GLAB: LazyLock<bool> = LazyLock::new(|| installed("glab"));

/// Which forge serves a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    GitHub,
    GitLab,
    Forgejo,
}

impl Forge {
    /// How the forge is written in a storage key.
    pub fn name(self) -> &'static str {
        match self {
            Forge::GitHub => "github",
            Forge::GitLab => "gitlab",
            Forge::Forgejo => "forgejo",
        }
    }

    /// How the forge writes its own name, for messages and labels.
    pub fn title(self) -> &'static str {
        match self {
            Forge::GitHub => "GitHub",
            Forge::GitLab => "GitLab",
            Forge::Forgejo => "Forgejo",
        }
    }

    /// The sign before a pull request's number.
    pub fn sign(self) -> char {
        match self {
            Forge::GitHub | Forge::Forgejo => '#',
            Forge::GitLab => '!',
        }
    }

    pub fn pull_noun(self) -> &'static str {
        match self {
            Forge::GitHub | Forge::Forgejo => "pull request",
            Forge::GitLab => "merge request",
        }
    }

    /// Whether leaf only reads this forge: it changes nothing on GitLab or Forgejo.
    pub fn read_only(self) -> bool {
        self != Forge::GitHub
    }

    pub fn pulls_title(self) -> &'static str {
        match self {
            Forge::GitHub | Forge::Forgejo => "Pull requests",
            Forge::GitLab => "Merge requests",
        }
    }

    /// The path segment that names a pull request.
    fn pull_segment(self) -> &'static str {
        match self {
            Forge::GitHub => "pull",
            Forge::GitLab => "merge_requests",
            Forge::Forgejo => "pulls",
        }
    }

    /// The forge a host names, when its name says so: `github.com`, or
    /// `gitlab.com` and the self-hosted instances that keep `gitlab` in their
    /// name. [`forge_of`] also asks `GITLAB_HOST`, for the rest.
    pub fn of_host(host: &str) -> Option<Forge> {
        let host = bare_host(host)?;
        if host == "github.com" {
            Some(Forge::GitHub)
        } else if host.split('.').any(|label| label == "gitlab") {
            Some(Forge::GitLab)
        } else {
            None
        }
    }
}

/// The forge a host serves: the one its name says, or the GitLab that
/// `GITLAB_HOST` names. A self-hosted instance on a name of its own is known
/// this way. [`takes_gitlab_token`] says which of them get a token.
pub fn forge_of(host: &str) -> Option<Forge> {
    forge_of_hosts(host, &configured_gitlab_hosts())
}

fn forge_of_hosts(host: &str, configured: &[String]) -> Option<Forge> {
    Forge::of_host(host).or_else(|| is_gitlab_host(host, configured).then_some(Forge::GitLab))
}

/// The GitLab hosts `GITLAB_HOST` names, comma or space separated, each a URL
/// or a bare host, so that more than one self-hosted instance can be named.
fn configured_gitlab_hosts() -> Vec<String> {
    std::env::var("GITLAB_HOST")
        .map(|list| parse_hosts(&list))
        .unwrap_or_default()
}

fn parse_hosts(list: &str) -> Vec<String> {
    list.split([',', ';', ' ']).filter_map(bare_host).collect()
}

/// A host on its own: lower case, without a scheme, credentials, a port or a
/// path. `user:password@host` names `host`, and `gitlab.com@evil.test` names
/// `evil.test`, which is where the request would actually go. A host that
/// isn't a plain name is `None`: see [`plain_authority`].
fn bare_host(host: &str) -> Option<String> {
    let host = host.trim().to_ascii_lowercase();
    // The authority ends at the first `/`; an `@` in the path isn't its own.
    let authority = strip_scheme(&host).split('/').next().unwrap_or("");
    plain_authority(after_credentials(authority)?).map(str::to_owned)
}

/// The text after a `scheme://`, if it starts with one. A `://` further in,
/// such as in a path, isn't a scheme and is left alone.
fn strip_scheme(text: &str) -> &str {
    match text.split_once("://") {
        Some((scheme, rest))
            if !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            rest
        }
        _ => text,
    }
}

/// The host and port of an authority, after its credentials: the last `@`
/// wins. Credentials that hold `?`, `#` or `\` make it `None`, because a URL
/// parser ends the authority there and goes to the host before the `@`.
fn after_credentials(authority: &str) -> Option<&str> {
    match authority.rsplit_once('@') {
        Some((credentials, _)) if credentials.contains(['?', '#', '\\']) => None,
        Some((_, host)) => Some(host),
        None => Some(authority),
    }
}

/// The host name of an authority, `host[:port]`, if every URL parser reads
/// it the same way: a name of ASCII letters, digits, `-`, `.` and `_`, or an
/// IPv6 address in brackets, then an optional port that fits a `u16` (empty
/// is none). Anything else (`?`, `#`, `\`, `%`, a space, an empty name) is
/// refused, because parsers end the host at some of those and a check that
/// doesn't would approve one host and reach another.
fn plain_authority(text: &str) -> Option<&str> {
    let (name, port) = if let Some(rest) = text.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        let address = inner.contains(':')
            && inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'));
        if !address {
            return None;
        }
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':')?),
        };
        (&text[..inner.len() + 2], port)
    } else {
        let (name, port) = text
            .split_once(':')
            .map_or((text, None), |(n, p)| (n, Some(p)));
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
        if name.is_empty() || !name.chars().all(plain) {
            return None;
        }
        (name, port)
    };
    // An empty port, as in `host:`, is no port.
    let port_fits = port.is_none_or(|digits| {
        digits.is_empty()
            || (digits.bytes().all(|b| b.is_ascii_digit()) && digits.parse::<u16>().is_ok())
    });
    port_fits.then_some(name)
}

/// The authority a link names, as written and lower case, without credentials
/// but with the port it listens on: that is where the request goes. The name
/// without the port is what decides the forge, in [`bare_host`].
fn authority_with_port(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    plain_authority(&text)?;
    Some(text.strip_suffix(':').unwrap_or(&text).to_owned())
}

/// The host and the path below it, from a remote over any of git's schemes:
/// `scheme://[user@]host[:port]/path`, or `git@host:path`.
pub fn host_and_path(url: &str) -> Option<(String, String)> {
    let (authority, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        // Without a scheme, git writes `git@host:path`.
        None => url.split_once(':')?,
    };
    let host = bare_host(authority)?;
    let path = path.trim_matches('/');
    (!path.is_empty()).then(|| (host, path.to_owned()))
}

/// Whether a host is a GitLab: by its name, or one `GITLAB_HOST` names. A
/// host that names itself GitHub never is, however `GITLAB_HOST` is written,
/// so a typo there can't send a GitLab token to GitHub.
fn is_gitlab_host(host: &str, configured: &[String]) -> bool {
    match Forge::of_host(host) {
        Some(Forge::GitLab) => true,
        Some(Forge::GitHub | Forge::Forgejo) => false,
        None => bare_host(host).is_some_and(|host| configured.contains(&host)),
    }
}

/// Whether a GitLab token from the environment may go to this host:
/// gitlab.com, or one `GITLAB_HOST` names. A `gitlab` in a host's name says
/// what it serves, but not that it is yours.
fn takes_gitlab_token(host: &str, configured: &[String]) -> bool {
    is_gitlab_host(host, configured)
        && bare_host(host).is_some_and(|host| host == "gitlab.com" || configured.contains(&host))
}

#[derive(Debug, thiserror::Error)]
pub enum GithubFailed {
    #[error(transparent)]
    Forgejo(#[from] forgejo::ForgejoFailed),
    #[error(
        "That link isn't a pull request, merge request, commit or comparison: {url}. Use a link like https://github.com/owner/repo/pull/12 or https://gitlab.com/group/project/-/merge_requests/12."
    )]
    NotForge { url: String },
    #[error(
        "Could not reach {forge} ({cause}). Check your connection and the link, then try again."
    )]
    Network { forge: &'static str, cause: String },
    #[error(
        "{forge} answered HTTP {status} and sent the request to another address. Leaf didn't send your token on to it. If the project was renamed or moved, open its current link."
    )]
    Redirected { forge: &'static str, status: u16 },
    #[error("{forge} returned HTTP {status} while {what}. {hint}")]
    Http {
        forge: &'static str,
        status: u16,
        what: String,
        hint: String,
    },
    #[error(
        "{forge} returned a page rather than a diff for {url}. The project may be private, or the link may name something other than a merge request, a commit or a comparison."
    )]
    NotDiff { forge: &'static str, url: String },
    #[error(
        "Leaf opens {forge} diffs to read, and posting a comment to {forge} isn't supported yet. Post it on the merge request in your browser."
    )]
    Unsupported { forge: &'static str },
    #[error(
        "{forge} sent only part of the patch ({detail}), so leaf stopped rather than show a review that is missing files. {advice}"
    )]
    Partial {
        forge: &'static str,
        detail: String,
        advice: &'static str,
    },
    #[error("{cause}")]
    Folded { cause: String },
    #[error(
        "GitHub rejected the comment: {detail} Check that the line is still part of the pull request, then try again."
    )]
    Post { detail: String },
    #[error(
        "No pull request found for {branch}. Open one on GitHub first, or comment on a pull request link directly."
    )]
    NoPullRequest { branch: String },
    #[error(
        "Posting to GitHub needs the GitHub CLI (`gh`) or a GH_TOKEN/GITHUB_TOKEN environment variable. Install it from https://cli.github.com, run `gh auth login`, then try again."
    )]
    NoAuth,
    #[error("`{tool} {command}` failed: {cause}")]
    Cli {
        tool: &'static str,
        command: String,
        cause: String,
    },
}

/// The repository page a diff comes from. `project` is GitHub's `owner/name`
/// or GitLab's `group/subgroup/project`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Pull {
        project: String,
        number: u64,
    },
    Commit {
        project: String,
        sha: String,
    },
    Compare {
        project: String,
        base: String,
        head: String,
    },
}

/// A page that holds a diff, and the forge and host serving it. The host is
/// carried rather than assumed so that a self-hosted GitLab works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub forge: Forge,
    pub host: String,
    pub page: Page,
}

impl Resource {
    /// A page of a GitHub repository.
    pub fn github(page: Page) -> Self {
        Resource {
            forge: Forge::GitHub,
            host: "github.com".to_owned(),
            page,
        }
    }

    pub fn parse_url(url: &str) -> Option<Self> {
        let url = url.trim();
        if let Some((pr, kind)) = forgejo::parse_link(url) {
            return (kind == crate::pr::Kind::Pull).then(|| pr.resource());
        }
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let (authority, rest) = rest.split_once('/')?;
        // A link that carries credentials names one host and reaches another:
        // `gitlab.com@evil.test` connects to `evil.test`. It isn't a forge
        // page link, whatever the part before the `@` says, so it is refused.
        if authority.contains('@') {
            return None;
        }
        let host = authority_with_port(authority)?;
        let rest = rest.split(['?', '#']).next().unwrap_or(rest);
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        // A host that names its forge decides how the path is read, so a
        // GitHub ref that happens to contain `/-/` is still a GitHub ref.
        // Only a host that says nothing needs `/-/` to be told apart. A host
        // `GITLAB_HOST` names is read the way a host naming itself GitLab is.
        let named = forge_of(&host);
        let page = match named {
            Some(Forge::GitHub) => {
                let (owner, rest) = rest.split_once('/')?;
                let (name, tail) = rest.split_once('/')?;
                let project = format!("{}/{}", clean(owner)?, clean(name)?);
                page_of(Forge::GitHub, project, tail)?
            }
            Some(Forge::GitLab) => gitlab_page(rest)?,
            Some(Forge::Forgejo) => return None,
            None => {
                // Nothing says which forge this is, so `/-/` does: it is the
                // separator GitLab alone has, and a page to read is all that
                // is wanted here -- no credential is offered to a host that
                // hasn't named itself.
                let (project, tail) = rest.split_once("/-/")?;
                page_of(Forge::GitLab, clean_project(project)?, tail)?
            }
        };
        Some(Resource {
            forge: named.unwrap_or(Forge::GitLab),
            host,
            page,
        })
    }

    /// The repository's path within the forge.
    pub fn project(&self) -> &str {
        match &self.page {
            Page::Pull { project, .. }
            | Page::Commit { project, .. }
            | Page::Compare { project, .. } => project,
        }
    }

    pub fn label(&self) -> String {
        let project = self.project();
        match &self.page {
            Page::Pull { number, .. } => {
                // Each forge writes a pull request's number its own way.
                let sign = self.forge.sign();
                format!("{project}{sign}{number}")
            }
            Page::Commit { sha, .. } => {
                format!("{project}@{}", &sha[..sha.len().min(7)])
            }
            Page::Compare { base, head, .. } => format!("{project} {base}...{head}"),
        }
    }

    pub fn key(&self) -> String {
        let project = self.project();
        let page = match &self.page {
            Page::Pull { number, .. } => format!("{}/{number}", self.forge.pull_segment()),
            Page::Commit { sha, .. } => format!("commit/{sha}"),
            Page::Compare { base, head, .. } => format!("compare/{base}...{head}"),
        };
        match self.forge {
            // Unchanged from when GitLab wasn't read, so saved diffs still load.
            Forge::GitHub => format!("{project}/{page}"),
            // Two GitLab hosts can serve one project, so the host is part of
            // the key.
            Forge::GitLab => format!("{}/{project}/-/{page}", self.host),
            Forge::Forgejo => format!("forgejo/{}/{project}/{page}", self.host),
        }
    }

    /// The GitHub API path that holds the diff.
    fn api_path(&self) -> String {
        let project = self.project();
        match &self.page {
            Page::Pull { number, .. } => format!("repos/{project}/pulls/{number}"),
            Page::Commit { sha, .. } => format!("repos/{project}/commits/{sha}"),
            Page::Compare { base, head, .. } => {
                format!("repos/{project}/compare/{base}...{head}")
            }
        }
    }

    pub(crate) fn web_url(&self) -> String {
        let project = self.project();
        let page = match &self.page {
            Page::Pull { number, .. } => {
                format!("{}/{number}", self.forge.pull_segment())
            }
            Page::Commit { sha, .. } => format!("commit/{sha}"),
            Page::Compare { base, head, .. } => format!("compare/{base}...{head}"),
        };
        match self.forge {
            Forge::GitHub | Forge::Forgejo => format!("https://{}/{project}/{page}", self.host),
            Forge::GitLab => format!("https://{}/{project}/-/{page}", self.host),
        }
    }

    fn diff_url(&self) -> String {
        // GitLab serves a merge request's and a commit's patch at `.diff`, but
        // a comparison's only at `?format=diff`; `.diff` there is the page.
        match (&self.forge, &self.page) {
            (Forge::GitLab, Page::Compare { .. }) => format!("{}?format=diff", self.web_url()),
            _ => format!("{}.diff", self.web_url()),
        }
    }
}

fn clean(part: &str) -> Option<String> {
    let part = part.trim();
    (!part.is_empty()).then(|| part.to_owned())
}

/// A GitLab path split into its project and the page below it. GitLab puts
/// `/-/` before every repository page, and still redirects the older form
/// without it (`group/project/merge_requests/12`), which people link to in
/// older issues and mail.
/// The page a GitLab path names, both as GitLab writes links now and as it
/// wrote them before `/-/`: `/group/project/merge_requests/1` still redirects
/// to `/-/merge_requests/1`, and people paste the older form from older
/// issues and mail.
fn gitlab_page(rest: &str) -> Option<Page> {
    if let Some((project, tail)) = rest.split_once("/-/") {
        return page_of(Forge::GitLab, clean_project(project)?, tail);
    }
    // Without `/-/` the project has to be found by trying each place a page
    // could start: a group may be called `commit`, and a branch may contain
    // `/merge_requests/`, so only the way the rest reads says which it is.
    let mut at: Vec<usize> = [
        "merge_requests",
        "merge_request",
        "commit",
        "commits",
        "compare",
    ]
    .into_iter()
    .flat_map(|kind| {
        let needle = format!("/{kind}/");
        rest.match_indices(&needle)
            .map(|(at, _)| at + 1)
            .collect::<Vec<_>>()
    })
    .collect();
    at.sort_unstable();
    at.into_iter().find_map(|at| {
        let (project, tail) = rest.split_at(at);
        page_of(Forge::GitLab, clean_project(project)?, tail)
    })
}

/// The page a path names below a project it is already known to sit in.
fn page_of(forge: Forge, project: String, tail: &str) -> Option<Page> {
    let mut parts = tail.split('/');
    let kind = parts.next()?;
    let pull = match forge {
        Forge::GitHub => kind == "pull" || kind == "pulls",
        Forge::GitLab => kind == "merge_requests" || kind == "merge_request",
        Forge::Forgejo => return None,
    };
    if pull {
        return Some(Page::Pull {
            project,
            number: parts.next()?.trim_end_matches(".diff").parse().ok()?,
        });
    }
    if kind == "commit" || kind == "commits" {
        let sha = parts.next()?.trim_end_matches(".diff");
        if !is_sha(sha) {
            return None;
        }
        return Some(Page::Commit {
            project,
            sha: sha.to_owned(),
        });
    }
    if kind == "compare" {
        let range = parts.collect::<Vec<_>>().join("/");
        let (base, head) = range.trim_end_matches(".diff").split_once("...")?;
        return Some(Page::Compare {
            project,
            base: clean(base)?,
            head: clean(head)?,
        });
    }
    None
}

/// A repository path such as `owner/name` or `group/subgroup/project`, with no
/// empty segment. GitLab nests a project as deep as its groups are.
pub(crate) fn clean_project(project: &str) -> Option<String> {
    let project = project.trim().trim_matches('/');
    let whole = !project.is_empty() && project.split('/').all(|part| !part.is_empty());
    whole.then(|| project.to_owned())
}

/// The two halves of a GitHub project path, which is always `owner/name`.
fn halves(project: &str) -> (&str, &str) {
    project.split_once('/').unwrap_or(("", project))
}

fn is_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.chars().all(|c| c.is_ascii_hexdigit())
}

/// Whether a link is to a GitLab issue, which `leaf pr` doesn't read.
pub(crate) fn is_gitlab_issue_link(url: &str) -> bool {
    is_gitlab_issue_link_in(url, &configured_gitlab_hosts())
}

fn is_gitlab_issue_link_in(url: &str, configured: &[String]) -> bool {
    let url = url.trim();
    let rest = strip_scheme(url);
    // Without a scheme, text is a link only when its first part is a host
    // with a dot or a port: `group/issues/app!3` is a target.
    let first = rest.split('/').next().unwrap_or("");
    if rest.len() == url.len() && !first.contains(['.', ':']) {
        return false;
    }
    // The host is read as a link's is, so credentials can't name another.
    let Some(host) = bare_host(url) else {
        return false;
    };
    let path = rest.find('/').map_or("", |at| &rest[at..]);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    match forge_of_hosts(&host, configured) {
        Some(Forge::GitHub) => false,
        // A host that is GitLab by name or by setting also has the older form.
        Some(Forge::GitLab) => is_issue_path(path, true),
        Some(Forge::Forgejo) | None => is_issue_path(path, false),
    }
}

/// Whether a path is a project (a group and a name, nested as deep as its
/// groups are) followed by `issues/<number>` or `work_items/<number>`, and
/// maybe more. `/-/` comes before it, and `older` allows it to be left out.
fn is_issue_path(path: &str, older: bool) -> bool {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    parts.windows(2).enumerate().any(|(at, pair)| {
        let [page, number] = pair else { return false };
        let dashed = at > 0 && parts[at - 1] == "-";
        let project = &parts[..at - usize::from(dashed)];
        matches!(*page, "issues" | "work_items")
            && !number.is_empty()
            && number.chars().all(|c| c.is_ascii_digit())
            && (dashed || older)
            && project.len() >= 2
            && project.iter().all(|part| !part.is_empty() && *part != "-")
    })
}

/// A diff fetched from a forge, and where it came from.
pub struct Fetched {
    pub patch: String,
    pub resource: Resource,
}

/// Downloads the diff for a pull request, merge request, commit or comparison.
pub fn fetch(url: &str) -> Result<Fetched, GithubFailed> {
    let resource = Resource::parse_url(url).ok_or_else(|| GithubFailed::NotForge {
        url: url.to_owned(),
    })?;
    let patch = match resource.forge {
        Forge::GitHub => github_diff(&resource)?,
        Forge::GitLab => gitlab_diff(&resource)?,
        Forge::Forgejo => forgejo_diff(&resource)?,
    };
    Ok(Fetched { patch, resource })
}

fn forgejo_diff(resource: &Resource) -> Result<String, GithubFailed> {
    let Page::Pull { project, number } = &resource.page else {
        return Err(GithubFailed::NotForge {
            url: resource.web_url(),
        });
    };
    Ok(forgejo::fetch_patch(
        &resource.host,
        project,
        *number,
        MAX_BYTES,
    )?)
}

/// A GitHub diff, asked for through `gh` first and then the API, so that a
/// signed-in `gh` answers for private repositories.
fn github_diff(resource: &Resource) -> Result<String, GithubFailed> {
    let path = resource.api_path();

    let mut gh_error = None;
    if *GH {
        let request = [
            "api",
            "--method",
            "GET",
            "-H",
            "Accept: application/vnd.github.v3.diff",
            &path,
        ];
        match gh_raw(&request, gh) {
            Ok(patch)
                if patch.trim().is_empty()
                    || patch.starts_with("diff --git")
                    || patch.starts_with("From ") =>
            {
                return Ok(patch);
            }
            Ok(other) => {
                gh_error = Some(format!(
                    "gh returned something that isn't a diff: {}",
                    first_line(&other)
                ));
            }
            Err(e) => gh_error = Some(e.to_string()),
        }
    }

    http_get(&resource.diff_url(), "application/vnd.github.v3.diff").map_err(|e| match gh_error {
        Some(gh) => GithubFailed::Network {
            forge: Forge::GitHub.title(),
            cause: format!("{}; gh said: {gh}", short_cause(&e)),
        },
        None => e,
    })
}

/// The `glab` command that prints a merge request's patch, when it can help:
/// the CLI is installed, the page is a merge request (`glab mr diff` is the
/// only command of its that prints a raw patch), and the host is a GitLab by
/// its name or by `GITLAB_HOST`, so a link pasted from anywhere else starts no
/// conversation at all. `None` means "ask the page instead".
fn glab_command(
    resource: &Resource,
    installed: bool,
    configured: &[String],
) -> Option<Vec<String>> {
    if !installed || !is_gitlab_host(&resource.host, configured) {
        return None;
    }
    let Page::Pull { project, number } = &resource.page else {
        return None;
    };
    Some(vec![
        "mr".to_owned(),
        "diff".to_owned(),
        number.to_string(),
        // As a URL, so a self-hosted instance is asked on its own host and not
        // on whichever one `glab` happens to default to.
        "--repo".to_owned(),
        format!("https://{}/{project}", resource.host),
        // An unmodified patch, and no colour whether or not it's a terminal.
        "--raw".to_owned(),
        "--color".to_owned(),
        "never".to_owned(),
    ])
}

/// A GitLab diff: `glab` first when it's there, then the patch the page itself
/// serves, with `GITLAB_TOKEN` when the project is private. Both print the
/// same patch; the first is the one that already knows your sign-in.
fn gitlab_diff(resource: &Resource) -> Result<String, GithubFailed> {
    let mut said: Vec<(&str, String)> = Vec::new();
    if let Some(args) = glab_command(resource, *GLAB, &configured_gitlab_hosts()) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match glab_in(&resource.host, &args) {
            Ok(patch) if patch.trim().is_empty() || patch.starts_with("diff --git") => {
                return Ok(patch);
            }
            Ok(other) => said.push((
                "glab",
                format!(
                    "it returned something that isn't a diff: {}",
                    first_line(&other)
                ),
            )),
            Err(e) => said.push(("glab", short_cause(&e))),
        }
    }

    if let Some(withheld) = token_withheld(
        &resource.host,
        environment_token().is_some(),
        &configured_gitlab_hosts(),
    ) {
        said.push(("leaf", withheld));
    }

    // A token is only ever offered to gitlab.com or a host that
    // `GITLAB_HOST` names, and it is spent on the API: the web routes that
    // serve a patch refuse a personal access token, answering with the sign-in
    // page, so a private project is read here instead.
    let refused = match gitlab_token(&resource.host) {
        Some(_) => match gitlab_api_diff(resource) {
            Ok(patch) => return Ok(patch),
            // A patch GitLab said was cut short stays cut short: the page
            // routes don't say whether theirs is whole, so falling through to
            // one would only make an incomplete answer look complete.
            Err(e @ GithubFailed::Partial { .. }) => return Err(said_so(e, &[], &said)),
            Err(e) => Some(e),
        },
        None => None,
    };

    let url = resource.diff_url();
    let page = http_get_with(&url, "text/plain", Forge::GitLab, None).and_then(|patch| {
        // GitLab answers a project it won't show with a page rather than an
        // error, and a token doesn't change that: the sign-in page comes back.
        // So the page request sends none, and follows redirects as before.
        if patch.trim().is_empty() || patch.starts_with("diff --git") {
            Ok(patch)
        } else {
            Err(GithubFailed::NotDiff {
                forge: Forge::GitLab.title(),
                url,
            })
        }
    });

    match (refused, page) {
        // With a token the API is the one that knows why, so it leads.
        (Some(api), Err(page)) => Err(said_so(api, &[("the page", page)], &said)),
        (Some(_), Ok(patch)) => Ok(patch),
        (None, Err(page)) => Err(said_so(page, &[], &said)),
        (None, Ok(patch)) => Ok(patch),
    }
}

/// The API request that carries `resource`'s patch, and what it answers with:
/// a merge request's raw patch is text, and every other page is JSON.
fn gitlab_api_request(resource: &Resource) -> (String, &'static str) {
    let project = encode(resource.project());
    let base = format!("https://{}/api/v4/projects/{project}", resource.host);
    match &resource.page {
        Page::Pull { number, .. } => (
            format!("{base}/merge_requests/{number}/raw_diffs"),
            "text/plain",
        ),
        Page::Commit { sha, .. } => (
            format!("{base}/repository/commits/{sha}/diff"),
            "application/json",
        ),
        Page::Compare {
            base: from,
            head: to,
            ..
        } => (
            format!(
                "{base}/repository/compare?from={}&to={}",
                encode(from),
                encode(to)
            ),
            "application/json",
        ),
    }
}

/// The patch GitLab's API serves for `resource`, which is the only way in when
/// the project is private and no `glab` is signed in to it.
fn gitlab_api_diff(resource: &Resource) -> Result<String, GithubFailed> {
    let (url, accept) = gitlab_api_request(resource);
    match http_get_forge(&url, accept, Forge::GitLab, &resource.host) {
        // GitLab 16.9 gave a merge request's raw patch a route of its own;
        // before that, the list of changes says the same in JSON.
        Err(GithubFailed::Http { status: 404, .. }) if accept == "text/plain" => {
            let project = encode(resource.project());
            let base = format!("https://{}/api/v4/projects/{project}", resource.host);
            let Page::Pull { number, .. } = &resource.page else {
                return Err(GithubFailed::NotDiff {
                    forge: Forge::GitLab.title(),
                    url,
                });
            };
            let url = format!("{base}/merge_requests/{number}/changes");
            gitlab_diff_json(&url, resource)
        }
        Ok(patch) if accept == "text/plain" => Ok(patch),
        Ok(body) => patch_from_json(&body, &url, matches!(resource.page, Page::Pull { .. })),
        Err(e) => Err(e),
    }
}

/// A patch rebuilt from the JSON that lists a page's changed files, which is
/// how the API answers every page but a merge request.
fn gitlab_diff_json(url: &str, resource: &Resource) -> Result<String, GithubFailed> {
    let body = http_get_forge(url, "application/json", Forge::GitLab, &resource.host)?;
    patch_from_json(&body, url, matches!(resource.page, Page::Pull { .. }))
}

/// A patch from the JSON the API answered with, or a refusal to read it as
/// one: an error page can come back as a 200 too.
fn patch_from_json(body: &str, url: &str, merge_request: bool) -> Result<String, GithubFailed> {
    let Changed { changes, cut } = changes_of(body).ok_or_else(|| GithubFailed::NotDiff {
        forge: Forge::GitLab.title(),
        url: url.to_owned(),
    })?;
    // A review of part of a patch is worse than none: what isn't shown is
    // indistinguishable from what isn't there.
    if let Some(detail) = cut {
        return Err(GithubFailed::Partial {
            forge: Forge::GitLab.title(),
            detail,
            // `glab` has no command for a commit or a comparison, so naming it
            // would send the reader at something that can't help.
            advice: if merge_request {
                "Open it on the page in your browser, or install `glab` and sign in to that host."
            } else {
                "Open it on the page in your browser."
            },
        });
    }
    Ok(patch_from_changes(&changes))
}

/// The changed files out of whichever shape GitLab answered in: a commit's
/// diff is the list itself, a comparison's is under `diffs`, and a merge
/// request's under `changes`.
///
/// A big page comes back cut: GitLab caps a merge request at 1000 changed
/// files and says so with `overflow`, and a comparison that runs out of time
/// says `compare_timeout`. Reading either as complete would show a review
/// with files quietly missing, so what the answer admits is passed on.
fn changes_of(body: &str) -> Option<Changed> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let flag = |key: &str| value.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    let sent = value
        .get("changes")
        .or_else(|| value.get("diffs"))
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let cut = if flag("compare_timeout") {
        // A comparison that runs out of time doesn't say how many files it
        // would have listed, only that it stopped early.
        Some(format!(
            "it stopped after {sent}, with more it didn't reach"
        ))
    } else if flag("overflow") {
        // Past the cap `changes_count` is the string `1000+`.
        let total = match value.get("changes_count").and_then(|v| v.as_str()) {
            Some(count) if count.ends_with('+') => format!("at least {count} files"),
            Some(count) => format!("{count} files"),
            None => "a page too big to send whole".to_owned(),
        };
        Some(format!("it sent {sent} of {total}"))
    } else {
        None
    };
    let changes = if let Some(list) = value.as_array() {
        list.clone()
    } else {
        ["changes", "diffs"]
            .into_iter()
            .find_map(|key| value.get(key)?.as_array().cloned())?
    };
    Some(Changed { changes, cut })
}

/// The changed files an answer listed, and what it admitted was left out.
struct Changed {
    changes: Vec<serde_json::Value>,
    cut: Option<String>,
}

/// A patch built the way Git writes one, from the files the API listed. The
/// hunks are already a patch minus its headers, so only those are written.
fn patch_from_changes(changes: &[serde_json::Value]) -> String {
    let mut patch = String::new();
    for change in changes {
        let text = |key: &str| {
            change
                .get(key)
                .and_then(|value| value.as_str())
                .unwrap_or("")
        };
        let flag = |key: &str| {
            change
                .get(key)
                .and_then(|value| value.as_bool())
                .unwrap_or(false)
        };
        let old = text("old_path");
        let new = text("new_path");
        let added = flag("new_file");
        let deleted = flag("deleted_file");
        let _ = writeln!(
            patch,
            "diff --git {} {}",
            crate::diff::quote_path(&format!("a/{old}")),
            crate::diff::quote_path(&format!("b/{new}"))
        );
        let mode = |key: &str| {
            let mode = text(key);
            if mode.is_empty() {
                "100644".to_owned()
            } else {
                mode.to_owned()
            }
        };
        if added {
            let _ = writeln!(patch, "new file mode {}", mode("b_mode"));
        } else if deleted {
            let _ = writeln!(patch, "deleted file mode {}", mode("a_mode"));
        } else {
            // A file made executable changes no lines at all: the two modes
            // are the whole change, and without them it reads as an untouched
            // file. Git writes them before the rename for the same reason.
            let (before, after) = (text("a_mode"), text("b_mode"));
            if !before.is_empty() && !after.is_empty() && before != after {
                let _ = writeln!(patch, "old mode {before}");
                let _ = writeln!(patch, "new mode {after}");
            }
            if flag("renamed_file") {
                let _ = writeln!(patch, "rename from {old}");
                let _ = writeln!(patch, "rename to {new}");
            }
        }
        let _ = writeln!(
            patch,
            "--- {}",
            if added {
                "/dev/null".to_owned()
            } else {
                crate::diff::quote_path(&format!("a/{old}"))
            }
        );
        let _ = writeln!(
            patch,
            "+++ {}",
            if deleted {
                "/dev/null".to_owned()
            } else {
                crate::diff::quote_path(&format!("b/{new}"))
            }
        );
        let diff = text("diff");
        if diff.trim().is_empty() {
            // A rename or a mode change carries its whole meaning in the lines
            // above. Anything else emptied here is a file GitLab couldn't show,
            // and it says so rather than look untouched.
            let moved =
                flag("renamed_file") || (text("a_mode") != text("b_mode") && !added && !deleted);
            if !moved {
                let why = if flag("too_large") {
                    "leaf: too large for GitLab to send its changes"
                } else {
                    "leaf: GitLab sent no changes for this file"
                };
                let _ = writeln!(patch, "{why}");
            }
        } else {
            patch.push_str(diff);
            if !diff.ends_with('\n') {
                patch.push('\n');
            }
        }
    }
    patch
}

/// Percent-encodes a project's path or a ref, `/` included: GitLab wants the
/// project as one segment, `group%2Fproject`.
fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// Folds what the other routes said into the failure that ended the attempt,
/// so one message carries every place the patch was looked for. The failure
/// keeps its kind: an HTTP status mustn't come back as a connection problem
/// with advice about cables.
fn said_so(
    failed: GithubFailed,
    others: &[(&str, GithubFailed)],
    said: &[(&str, String)],
) -> GithubFailed {
    let mut tail = String::new();
    for (who, other) in others {
        tail.push_str(&format!("; {who} said: {}", short_cause(other)));
    }
    for (who, other) in said {
        tail.push_str(&format!("; {who} said: {other}"));
    }
    if tail.is_empty() {
        return failed;
    }
    match failed {
        GithubFailed::Http {
            forge,
            status,
            what,
            hint,
        } => GithubFailed::Http {
            forge,
            status,
            what,
            hint: format!("{hint}{tail}"),
        },
        GithubFailed::Network { forge, cause } => GithubFailed::Network {
            forge,
            cause: format!("{cause}{tail}"),
        },
        // Everything else has no place to put a tail, so it is carried whole:
        // dropping what the other routes said is how a `glab` failure turns
        // into an unrelated complaint about the page.
        other => GithubFailed::Folded {
            cause: format!("{}{tail}", short_cause(&other)),
        },
    }
}

struct Target {
    owner: String,
    repo: String,
    number: u64,
    head: String,
    label: String,
}

/// Posts a review comment on the pull request behind `resource`, or on the
/// current branch's pull request when `resource` isn't a pull request itself.
pub fn post_review(
    resource: Option<&Resource>,
    repo: Option<&Repo>,
    branch: Option<&str>,
    anchor: &Anchor,
    body: &str,
) -> Result<String, GithubFailed> {
    if let Some(resource) = resource
        && resource.forge != Forge::GitHub
    {
        if resource.forge == Forge::Forgejo {
            return Err(forgejo::ForgejoFailed::LineComment.into());
        }
        return Err(GithubFailed::Unsupported {
            forge: resource.forge.title(),
        });
    }
    let target = target(resource, repo, branch)?;
    let side = match anchor.side {
        Side::Old => "LEFT",
        Side::New => "RIGHT",
    };
    let path = format!(
        "repos/{}/{}/pulls/{}/comments",
        target.owner, target.repo, target.number
    );

    let mut args: Vec<String> = vec![
        "api".to_owned(),
        "--method".to_owned(),
        "POST".to_owned(),
        path,
        "-f".to_owned(),
        format!("body={body}"),
        "-f".to_owned(),
        format!("commit_id={}", target.head),
        "-f".to_owned(),
        format!("path={}", anchor.file),
        "-f".to_owned(),
        format!("side={side}"),
        "-F".to_owned(),
        format!("line={}", anchor.end_line),
    ];
    if anchor.start_line != anchor.end_line {
        args.push("-F".to_owned());
        args.push(format!("start_line={}", anchor.start_line));
        args.push("-f".to_owned());
        args.push(format!("start_side={side}"));
    }

    let mut gh_error = None;
    if *GH {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match gh(&refs) {
            Ok(_) => return Ok(target.label),
            Err(e) => gh_error = Some(e),
        }
    }
    if token().is_some() {
        http_post_comment(&target, anchor, body, side)?;
        return Ok(target.label);
    }
    Err(gh_error.unwrap_or(GithubFailed::NoAuth))
}

fn target(
    resource: Option<&Resource>,
    repo: Option<&Repo>,
    branch: Option<&str>,
) -> Result<Target, GithubFailed> {
    match resource {
        Some(Resource {
            page: Page::Pull { project, number },
            ..
        }) => {
            let (owner, name) = halves(project);
            pull_target(owner, name, *number)
        }
        Some(Resource {
            page: Page::Commit { project, sha },
            ..
        }) => {
            let (owner, name) = halves(project);
            match commit_pull_request(owner, name, sha)? {
                Some(number) => pull_target(owner, name, number),
                None => branch_target(repo, branch),
            }
        }
        Some(Resource {
            page: Page::Compare { .. },
            ..
        })
        | None => branch_target(repo, branch),
    }
}

fn pull_target(owner: &str, repo: &str, number: u64) -> Result<Target, GithubFailed> {
    let path = format!("repos/{owner}/{repo}/pulls/{number}");
    let mut head = None;
    if *GH && let Ok(json) = gh(&["api", &path]) {
        head = json_head_sha(&json);
    }
    let head = match head {
        Some(head) => head,
        None => {
            let json = http_get(&format!("https://api.github.com/{path}"), JSON_ACCEPT)?;
            json_head_sha(&json).ok_or_else(|| GithubFailed::NoPullRequest {
                branch: format!("{owner}/{repo}#{number}"),
            })?
        }
    };
    Ok(Target {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        number,
        head,
        label: format!("{owner}/{repo}#{number}"),
    })
}

fn commit_pull_request(owner: &str, repo: &str, sha: &str) -> Result<Option<u64>, GithubFailed> {
    let path = format!("repos/{owner}/{repo}/commits/{sha}/pulls");
    if *GH && let Ok(json) = gh(&["api", &path]) {
        return Ok(json_number_after(&json, "number"));
    }
    let json = http_get(&format!("https://api.github.com/{path}"), JSON_ACCEPT)?;
    Ok(json_number_after(&json, "number"))
}

fn branch_target(repo: Option<&Repo>, branch: Option<&str>) -> Result<Target, GithubFailed> {
    let Some(repo) = repo else {
        return Err(GithubFailed::NoPullRequest {
            branch: branch.unwrap_or("this diff").to_owned(),
        });
    };
    if !*GH {
        return Err(GithubFailed::NoAuth);
    }
    let text = gh_in(
        Some(&repo.root),
        &[
            "pr",
            "view",
            "--json",
            "url,headRefOid",
            "--jq",
            ".url + \" \" + .headRefOid",
        ],
    )
    .map_err(|e| {
        let cause = e.to_string();
        if cause.contains("no pull request") {
            GithubFailed::NoPullRequest {
                branch: branch.unwrap_or("this branch").to_owned(),
            }
        } else {
            e
        }
    })?;
    let (url, head) = text.split_once(' ').ok_or(GithubFailed::NoPullRequest {
        branch: branch.unwrap_or("this branch").to_owned(),
    })?;
    let Some(Resource {
        page: Page::Pull { project, number },
        ..
    }) = Resource::parse_url(url)
    else {
        return Err(GithubFailed::NoPullRequest {
            branch: branch.unwrap_or("this branch").to_owned(),
        });
    };
    let (owner, name) = halves(&project);
    Ok(Target {
        owner: owner.to_owned(),
        repo: name.to_owned(),
        number,
        head: head.trim().to_owned(),
        label: format!("{project}#{number}"),
    })
}

const JSON_ACCEPT: &str = "application/vnd.github+json";

/// A GitHub request, authenticated with the GitHub CLI's token when there is
/// one.
fn http_get(url: &str, accept: &str) -> Result<String, GithubFailed> {
    http_get_forge(url, accept, Forge::GitHub, "github.com")
}

/// A request to `forge`, carrying that forge's token and no other: a GitHub
/// token must never be offered to a host the user only pasted a link from.
fn http_get_forge(
    url: &str,
    accept: &str,
    forge: Forge,
    host: &str,
) -> Result<String, GithubFailed> {
    let credential = match forge {
        Forge::GitHub => token().map(|token| ("authorization", format!("Bearer {token}"))),
        Forge::GitLab => gitlab_token(host).map(|token| ("private-token", token)),
        Forge::Forgejo => unreachable!("Forgejo uses its own API client"),
    };
    http_get_with(url, accept, forge, credential)
}

/// A request to `forge` that sends `credential`, a header name and its value.
/// It is a plain `ureq::get`, with two differences for GitLab. For a
/// self-hosted one it trusts the system's certificates, as leaf's other
/// requests there do. And with a token it doesn't follow redirects, because the new address may be
/// another host and the header would go with it.
fn http_get_with(
    url: &str,
    accept: &str,
    forge: Forge,
    credential: Option<(&'static str, String)>,
) -> Result<String, GithubFailed> {
    let guarded = forge == Forge::GitLab && credential.is_some();
    let mut request = ureq::get(url)
        .header("user-agent", "leaf-reader (diff)")
        .header("accept", accept);
    if forge == Forge::GitLab && !url.starts_with("https://gitlab.com/") {
        request = request.config().tls_config(SYSTEM_TLS.clone()).build();
    }
    if guarded {
        request = request.config().max_redirects(0).build();
    }
    if let Some((name, value)) = &credential {
        request = request.header(*name, value);
    }
    let response = request
        .call()
        .map_err(|e| http_failure(e, "fetching the diff", forge))?;
    let status = response.status().as_u16();
    if guarded && matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(GithubFailed::Redirected {
            forge: forge.title(),
            status,
        });
    }
    let bytes = response
        .into_body()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_vec()
        .map_err(|e| GithubFailed::Network {
            forge: forge.title(),
            cause: e.to_string(),
        })?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn http_post_comment(
    target: &Target,
    anchor: &Anchor,
    body: &str,
    side: &str,
) -> Result<(), GithubFailed> {
    let token = token().ok_or(GithubFailed::NoAuth)?;
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls/{}/comments",
        target.owner, target.repo, target.number
    );
    let mut json = format!(
        "{{\"body\":\"{}\",\"commit_id\":\"{}\",\"path\":\"{}\",\"line\":{},\"side\":\"{side}\"",
        json_escape(body),
        json_escape(&target.head),
        json_escape(&anchor.file),
        anchor.end_line
    );
    if anchor.start_line != anchor.end_line {
        let _ = std::fmt::Write::write_fmt(
            &mut json,
            format_args!(
                ",\"start_line\":{},\"start_side\":\"{side}\"",
                anchor.start_line
            ),
        );
    }
    json.push('}');

    let response = ureq::post(&url)
        .header("user-agent", "leaf-reader (diff)")
        .header("accept", JSON_ACCEPT)
        .header("x-github-api-version", "2022-11-28")
        .header("authorization", &format!("Bearer {token}"))
        .header("content-type", "application/json")
        .send(json.as_str());
    match response {
        Ok(_) => Ok(()),
        Err(ureq::Error::StatusCode(status)) => Err(GithubFailed::Post {
            detail: format!("HTTP {status}. {}", hint(status, Forge::GitHub)),
        }),
        Err(other) => Err(GithubFailed::Network {
            forge: Forge::GitHub.title(),
            cause: other.to_string(),
        }),
    }
}

fn gh(args: &[&str]) -> Result<String, GithubFailed> {
    gh_in(None, args)
}

/// Runs a `gh api` request for something other than JSON, such as a diff or a
/// job's log. Since 2.97, `gh` refuses to pass on the colors in one unless
/// it's told to, with a flag that older versions don't know.
pub(crate) fn gh_raw<E: std::fmt::Display>(
    args: &[&str],
    run: impl Fn(&[&str]) -> Result<String, E>,
) -> Result<String, E> {
    const FLAG: &str = "--allow-escape-sequences";
    match run(&[args, &[FLAG]].concat()) {
        Err(e) if e.to_string().contains(&format!("unknown flag: {FLAG}")) => run(args),
        read => read,
    }
}

fn gh_in(dir: Option<&std::path::Path>, args: &[&str]) -> Result<String, GithubFailed> {
    tool_in("gh", dir, args)
}

fn glab_in(host: &str, args: &[&str]) -> Result<String, GithubFailed> {
    past_renewal(
        || run_tool("glab", glab_for(host), args),
        |failed| failed.to_string(),
    )
}

/// `glab`, for a request to `host`. It reads tokens from the environment
/// itself, so they are taken out unless they may go there. A sign-in it has
/// stored for the host still works.
pub(crate) fn glab_for(host: &str) -> Command {
    glab_for_in(host, &configured_gitlab_hosts())
}

fn glab_for_in(host: &str, configured: &[String]) -> Command {
    let mut command = Command::new("glab");
    if !takes_gitlab_token(host, configured) {
        for name in [
            "GITLAB_TOKEN",
            "GITLAB_ACCESS_TOKEN",
            "OAUTH_TOKEN",
            "CI_JOB_TOKEN",
            "JOB_TOKEN",
        ] {
            command.env_remove(name);
        }
    }
    // `glab` sends every request, and any sign-in, to the API host this
    // names, whichever host it was asked for.
    if !bare_host(host).is_some_and(|host| configured.contains(&host)) {
        command.env_remove("GITLAB_API_HOST");
    }
    command
}

/// Runs a forge's CLI. Its own words are kept, so a signed-out `glab` explains
/// itself in the message the fallback carries.
fn tool_in(
    tool: &'static str,
    dir: Option<&std::path::Path>,
    args: &[&str],
) -> Result<String, GithubFailed> {
    let mut command = Command::new(tool);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    run_tool(tool, command, args)
}

fn run_tool(
    tool: &'static str,
    mut command: Command,
    args: &[&str],
) -> Result<String, GithubFailed> {
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.output().map_err(|e| GithubFailed::Cli {
        tool,
        command: args.join(" "),
        cause: e.to_string(),
    })?;
    if !output.status.success() {
        let cause = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(GithubFailed::Cli {
            tool,
            command: args.join(" "),
            cause: if cause.is_empty() {
                format!("exited with {}", output.status)
            } else {
                cause
            },
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn http_failure(error: ureq::Error, what: &str, forge: Forge) -> GithubFailed {
    match error {
        ureq::Error::StatusCode(status) => GithubFailed::Http {
            forge: forge.title(),
            status,
            what: what.to_owned(),
            hint: hint(status, forge),
        },
        other => GithubFailed::Network {
            forge: forge.title(),
            cause: other.to_string(),
        },
    }
}

fn hint(status: u16, forge: Forge) -> String {
    let auth = match forge {
        Forge::GitHub => "Run `gh auth login`, or set GH_TOKEN",
        Forge::Forgejo => "Set FORGEJO_HOST and FORGEJO_TOKEN",
        Forge::GitLab => {
            "Set GITLAB_TOKEN to a personal access token with `read_api` -- and GITLAB_HOST to a self-hosted instance's name -- or check the one that's set"
        }
    };
    match status {
        401 | 403 => format!(
            "The project may be private or {} may be rate limiting. {auth}, then try again.",
            forge.title()
        ),
        404 => {
            format!("The link may be wrong, or the project may be private. {auth}, then try again.")
        }
        422 => "The line may no longer be part of the pull request's diff.".to_owned(),
        429 => format!(
            "{} is rate limiting requests. Wait a minute, then try again.",
            forge.title()
        ),
        _ => "Try again in a moment.".to_owned(),
    }
}

fn token() -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"].into_iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

/// Whether this host is a GitLab, where `glab`'s own sign-in may be used.
pub(crate) fn gitlab_trusts(host: &str) -> bool {
    is_gitlab_host(host, &configured_gitlab_hosts())
}

/// Whether a GitLab token from the environment may be used on this host.
pub(crate) fn gitlab_token_allowed(host: &str) -> bool {
    takes_gitlab_token(host, &configured_gitlab_hosts())
}

pub(crate) fn glab_installed() -> bool {
    *GLAB
}

/// The host, with its port, that serves the pages of a GitLab remote.
pub(crate) fn gitlab_web_host(remote: &str) -> Option<String> {
    web_host_in(remote, &std::env::var("GITLAB_HOST").unwrap_or_default())
}

fn web_host_in(remote: &str, setting: &str) -> Option<String> {
    let authority = |text: &str| {
        let text = text.trim();
        let text = strip_scheme(text).split('/').next()?;
        let text = after_credentials(text)?;
        authority_with_port(text.trim_end_matches(":443"))
    };
    if remote
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    {
        return authority(remote);
    }
    // Any other scheme's port isn't the web's.
    let (host, _) = host_and_path(remote)?;
    setting
        .split([',', ';', ' '])
        .filter_map(authority)
        .find(|named| bare_host(named).as_deref() == Some(host.as_str()))
        .or(Some(host))
}

pub(crate) fn gitlab_token(host: &str) -> Option<String> {
    gitlab_token_in(host, environment_token(), &configured_gitlab_hosts())
}

fn gitlab_token_in(host: &str, token: Option<String>, configured: &[String]) -> Option<String> {
    token.filter(|_| takes_gitlab_token(host, configured))
}

fn environment_token() -> Option<String> {
    ["GITLAB_TOKEN", "GL_TOKEN"].into_iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

/// What to say when there is a token and it was kept from this host.
fn token_withheld(host: &str, has_token: bool, configured: &[String]) -> Option<String> {
    (has_token && is_gitlab_host(host, configured) && !takes_gitlab_token(host, configured))
        .then(|| {
            format!("your GitLab token wasn't sent to {host}. If that is your GitLab, name {host} in GITLAB_HOST")
        })
}

/// What a failure said, without the forge it already named and without the
/// advice: a message that folds this in carries one piece of advice already,
/// and repeating it reads as two different instructions.
fn short_cause(failed: &GithubFailed) -> String {
    match failed {
        GithubFailed::Network { cause, .. } => cause.clone(),
        GithubFailed::Http { status, what, .. } => format!("HTTP {status} while {what}"),
        other => other.to_string(),
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

fn json_head_sha(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value.get("head")?.get("sha")?.as_str().map(str::to_owned)
}

fn json_number_after(text: &str, key: &str) -> Option<u64> {
    let quoted = format!("\"{key}\"");
    let at = text.find(&quoted)?;
    let rest = &text[at + quoted.len()..];
    let colon = rest.find(':')?;
    let digits: String = rest[colon + 1..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

pub(crate) fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(project: &str, number: u64) -> Page {
        Page::Pull {
            project: project.into(),
            number,
        }
    }

    fn github(page: Page) -> Option<Resource> {
        Some(Resource::github(page))
    }

    fn gitlab(host: &str, page: Page) -> Option<Resource> {
        Some(Resource {
            forge: Forge::GitLab,
            host: host.into(),
            page,
        })
    }

    #[test]
    fn a_raw_answer_with_colors_is_read_from_any_gh() {
        let args = ["api", "repos/o/r/actions/jobs/7/logs"];
        let flag = "--allow-escape-sequences";
        // 2.97 and later want the flag.
        let new = |args: &[&str]| match args.contains(&flag) {
            true => Ok("\x1b[32mgreen".to_owned()),
            false => Err(format!(
                "the response contains terminal escape sequences; pass {flag} to output it anyway"
            )),
        };
        assert_eq!(gh_raw(&args, new).unwrap(), "\x1b[32mgreen");
        // Older ones refuse it.
        let old = |args: &[&str]| match args.contains(&flag) {
            true => Err(format!("unknown flag: {flag}")),
            false => Ok("\x1b[32mgreen".to_owned()),
        };
        assert_eq!(gh_raw(&args, old).unwrap(), "\x1b[32mgreen");
        // Any other failure is the answer, and isn't asked for twice.
        let asked = std::cell::Cell::new(0);
        let gone = |args: &[&str]| {
            asked.set(asked.get() + 1);
            Err(format!("`gh {}` failed: HTTP 404", args.join(" ")))
        };
        assert!(gh_raw(&args, gone).unwrap_err().contains("HTTP 404"));
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn github_pages_parse() {
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/pull/12"),
            github(pull("o/r", 12))
        );
        assert_eq!(
            Resource::parse_url("http://github.com/o/r/pull/12/files#diff-abc"),
            github(pull("o/r", 12))
        );
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/pull/12.diff"),
            github(pull("o/r", 12))
        );
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/commit/0123456789abcdef"),
            github(Page::Commit {
                project: "o/r".into(),
                sha: "0123456789abcdef".into()
            })
        );
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/compare/main...feat?expand=1"),
            github(Page::Compare {
                project: "o/r".into(),
                base: "main".into(),
                head: "feat".into()
            })
        );
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/compare/main...feat/pr-viewer"),
            github(Page::Compare {
                project: "o/r".into(),
                base: "main".into(),
                head: "feat/pr-viewer".into()
            })
        );
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/compare/release/1.0...fix/x?expand=1"),
            github(Page::Compare {
                project: "o/r".into(),
                base: "release/1.0".into(),
                head: "fix/x".into()
            })
        );
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/compare/main...feat/x.diff"),
            github(Page::Compare {
                project: "o/r".into(),
                base: "main".into(),
                head: "feat/x".into()
            })
        );
        assert_eq!(Resource::parse_url("https://github.com/o/r/issues/1"), None);
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/commit/not-a-sha"),
            None
        );
    }

    #[test]
    fn gitlab_merge_requests_parse() {
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/-/merge_requests/12"),
            gitlab("gitlab.com", pull("o/r", 12))
        );
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/-/merge_requests/12.diff"),
            gitlab("gitlab.com", pull("o/r", 12))
        );
        assert_eq!(
            Resource::parse_url("http://gitlab.com/o/r/-/merge_requests/12/diffs#note_1"),
            gitlab("gitlab.com", pull("o/r", 12))
        );
        // A self-hosted GitLab is named by its own host, and its links say
        // which forge they belong to by their `/-/`.
        assert_eq!(
            Resource::parse_url("https://git.example.com/team/api/-/merge_requests/7"),
            gitlab("git.example.com", pull("team/api", 7))
        );
        // GitLab projects nest as deep as their groups do.
        assert_eq!(
            Resource::parse_url("https://gitlab.com/a/b/c/-/merge_requests/3"),
            gitlab("gitlab.com", pull("a/b/c", 3))
        );
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/-/commit/0123456789abcdef"),
            gitlab(
                "gitlab.com",
                Page::Commit {
                    project: "o/r".into(),
                    sha: "0123456789abcdef".into()
                }
            )
        );
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/-/compare/main...feat"),
            gitlab(
                "gitlab.com",
                Page::Compare {
                    project: "o/r".into(),
                    base: "main".into(),
                    head: "feat".into()
                }
            )
        );
        // GitLab has no `/pull/`, and only GitHub serves the plain paths.
        assert_eq!(Resource::parse_url("https://gitlab.com/o/r/pull/1"), None);
        assert_eq!(Resource::parse_url("https://example.com/o/r/pull/1"), None);
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/-/issues/1"),
            None
        );
    }

    #[test]
    fn labels_and_diff_urls_are_built_from_the_page() {
        let pull = Resource::github(Page::Pull {
            project: "o/r".into(),
            number: 12,
        });
        assert_eq!(pull.label(), "o/r#12");
        assert_eq!(pull.key(), "o/r/pull/12");
        assert_eq!(pull.diff_url(), "https://github.com/o/r/pull/12.diff");
        let commit = Resource::github(Page::Commit {
            project: "o/r".into(),
            sha: "0123456789abcdef".into(),
        });
        assert_eq!(commit.label(), "o/r@0123456");
    }

    #[test]
    fn gitlab_asks_for_the_patch_the_way_each_page_serves_it() {
        let mr = Resource {
            forge: Forge::GitLab,
            host: "gitlab.com".into(),
            page: pull("o/r", 12),
        };
        assert_eq!(
            mr.diff_url(),
            "https://gitlab.com/o/r/-/merge_requests/12.diff"
        );
        let commit = Resource {
            forge: Forge::GitLab,
            host: "gitlab.com".into(),
            page: Page::Commit {
                project: "o/r".into(),
                sha: "0123456789abcdef".into(),
            },
        };
        assert_eq!(
            commit.diff_url(),
            "https://gitlab.com/o/r/-/commit/0123456789abcdef.diff"
        );
        // A comparison's `.diff` is the page itself; its patch is the format.
        let compare = Resource {
            forge: Forge::GitLab,
            host: "gitlab.com".into(),
            page: Page::Compare {
                project: "o/r".into(),
                base: "main".into(),
                head: "feat".into(),
            },
        };
        assert_eq!(
            compare.diff_url(),
            "https://gitlab.com/o/r/-/compare/main...feat?format=diff"
        );
        // A link's `http://` is upgraded, so a token never travels in the clear.
        assert_eq!(
            Resource::parse_url("http://gitlab.com/o/r/-/merge_requests/12")
                .unwrap()
                .diff_url(),
            "https://gitlab.com/o/r/-/merge_requests/12.diff"
        );
        // GitHub's comparison still reads its patch from `.diff`.
        assert_eq!(
            Resource::github(Page::Compare {
                project: "o/r".into(),
                base: "main".into(),
                head: "feat".into()
            })
            .diff_url(),
            "https://github.com/o/r/compare/main...feat.diff"
        );
    }

    #[test]
    fn a_branch_that_names_a_page_does_not_steal_the_comparison() {
        // The project ends where the page begins, and a branch may itself
        // contain `/merge_requests/` or `/commit/`; the range is what decides.
        let resource =
            Resource::parse_url("https://gitlab.com/o/r/compare/main...feature/merge_requests/1")
                .expect("a comparison of two branches");
        assert_eq!(
            resource.page,
            Page::Compare {
                project: "o/r".to_owned(),
                base: "main".to_owned(),
                head: "feature/merge_requests/1".to_owned(),
            }
        );
        let resource =
            Resource::parse_url("https://gitlab.com/o/r/compare/main...feature/commit/1")
                .expect("a comparison of two branches, the second one named commit");
        assert_eq!(
            resource.page,
            Page::Compare {
                project: "o/r".to_owned(),
                base: "main".to_owned(),
                head: "feature/commit/1".to_owned(),
            }
        );
        // A group called `commit` is still found, since a commit is a sha and
        // `b` is not one.
        let resource = Resource::parse_url("https://gitlab.com/a/commit/b/merge_requests/3")
            .expect("a group named commit");
        assert_eq!(
            resource.page,
            Page::Pull {
                project: "a/commit/b".to_owned(),
                number: 3,
            }
        );
    }

    #[test]
    fn a_host_named_gitlab_reads_the_older_link_form() {
        // GitLab still redirects `/-/`-less links, and a name that says GitLab
        // is enough to read one, whether it says so itself or by `GITLAB_HOST`.
        let resource = Resource::parse_url("https://gitlab.example.com/o/r/merge_requests/7")
            .expect("an older merge request link on a named host");
        assert_eq!(resource.forge, Forge::GitLab);
        assert_eq!(
            resource.page,
            Page::Pull {
                project: "o/r".to_owned(),
                number: 7,
            }
        );
        // The link is asked for as GitLab writes it now, whatever form it came in.
        assert_eq!(
            resource.web_url(),
            "https://gitlab.example.com/o/r/-/merge_requests/7"
        );
        // A host that names no forge still needs `/-/` to be read at all.
        assert_eq!(
            Resource::parse_url("https://code.example.com/o/r/merge_requests/7"),
            None
        );
    }

    #[test]
    fn a_link_that_carries_credentials_is_refused() {
        // `gitlab.com@evil.test` reaches evil.test, so a link that says
        // gitlab.com must not be read as one -- nor be handed a token.
        for url in [
            "https://gitlab.com@evil.test/x/-/merge_requests/1",
            "https://github.com@evil.test/o/r/pull/1",
            "https://user:password@gitlab.com/a/b/-/merge_requests/1",
            "https://oauth2:token@gitlab.com/a/b/-/merge_requests/1",
        ] {
            assert_eq!(Resource::parse_url(url), None, "{url}");
        }
        // The host is what a link would reach, with or without credentials.
        assert_eq!(bare_host("gitlab.com@evil.test"), Some("evil.test".into()));
        assert_eq!(
            bare_host("user:password@gitlab.com"),
            Some("gitlab.com".into())
        );
        // A remote may keep its credentials; the project is still named.
        assert_eq!(
            host_and_path("https://user:secret@gitlab.example.com/o/r.git"),
            Some(("gitlab.example.com".into(), "o/r.git".into()))
        );
        assert_eq!(
            host_and_path("ssh://git@gitlab.example.com:2222/group/p.git"),
            Some(("gitlab.example.com".into(), "group/p.git".into()))
        );
        assert_eq!(host_and_path("https://"), None);
        assert_eq!(host_and_path(""), None);
    }

    #[test]
    fn a_host_that_names_its_forge_decides_before_the_path() {
        // A GitHub ref may contain `/-/`, and that doesn't make it a GitLab.
        assert_eq!(
            Resource::parse_url("https://github.com/o/r/compare/main...feature/-/start"),
            github(Page::Compare {
                project: "o/r".into(),
                base: "main".into(),
                head: "feature/-/start".into(),
            })
        );
        // A GitLab page is still read as one, and never as GitHub's shape.
        assert_eq!(
            Resource::parse_url("https://gitlab.com/a/b/-/merge_requests/9"),
            gitlab("gitlab.com", pull("a/b", 9))
        );
        assert_eq!(Resource::parse_url("https://gitlab.com/o/r/pull/1"), None);
    }

    #[test]
    fn an_older_gitlab_link_is_read_without_its_dash() {
        // GitLab 301s these to the `/-/` form, so the same page opens.
        assert_eq!(
            Resource::parse_url("https://gitlab.com/group/project/merge_requests/12"),
            gitlab("gitlab.com", pull("group/project", 12))
        );
        assert_eq!(
            Resource::parse_url("https://gitlab.example.com/group/sub/project/merge_requests/3"),
            gitlab("gitlab.example.com", pull("group/sub/project", 3))
        );
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/commit/abcdef1"),
            gitlab(
                "gitlab.com",
                Page::Commit {
                    project: "o/r".into(),
                    sha: "abcdef1".into(),
                }
            )
        );
        assert_eq!(
            Resource::parse_url("https://gitlab.com/o/r/compare/v1...v2"),
            gitlab(
                "gitlab.com",
                Page::Compare {
                    project: "o/r".into(),
                    base: "v1".into(),
                    head: "v2".into(),
                }
            )
        );
        // A group named for a page kind doesn't hide where the project ends.
        assert_eq!(
            Resource::parse_url("https://gitlab.com/a/commit/b/merge_requests/3"),
            gitlab("gitlab.com", pull("a/commit/b", 3))
        );
        // Without `/-/` and without a kind, there's no page to open.
        assert_eq!(Resource::parse_url("https://gitlab.com/o/r"), None);
    }

    #[test]
    fn a_self_hosted_instance_keeps_its_port() {
        // A port is where the request goes, so it stays in the URL asked for,
        // while the name without it decides the forge and the token.
        let resource =
            Resource::parse_url("https://gitlab.example.com:8443/g/p/-/merge_requests/3")
                .expect("a merge request on its own port");
        assert_eq!(resource.host, "gitlab.example.com:8443");
        assert_eq!(
            resource.web_url(),
            "https://gitlab.example.com:8443/g/p/-/merge_requests/3"
        );
        assert_eq!(
            resource.diff_url(),
            "https://gitlab.example.com:8443/g/p/-/merge_requests/3.diff"
        );
        assert!(is_gitlab_host(
            &resource.host,
            &parse_hosts("gitlab.example.com")
        ));
        // Two instances of one project on different ports keep their own notes.
        let other = Resource::parse_url("https://gitlab.example.com/g/p/-/merge_requests/3")
            .expect("the same project on the default port");
        assert_ne!(resource.key(), other.key());
        // A link that says only a port names no host.
        assert_eq!(
            Resource::parse_url("https://:8443/g/p/-/merge_requests/3"),
            None
        );
        assert_eq!(
            Resource::parse_url("https:// /g/p/-/merge_requests/3"),
            None
        );
    }

    #[test]
    fn a_fallback_does_not_say_reach_twice() {
        // The fallback folds in what the CLI said, and the CLI's own failure
        // already reads as a sentence; repeating the forge around it reads
        // as "Could not reach GitLab (Could not reach GitLab (..))".
        let inner = GithubFailed::Network {
            forge: Forge::GitLab.title(),
            cause: "io: timeout".to_owned(),
        };
        assert_eq!(short_cause(&inner), "io: timeout");
        let http = GithubFailed::Http {
            forge: Forge::GitLab.title(),
            status: 403,
            what: "fetching the diff".to_owned(),
            hint: "Set GITLAB_TOKEN".to_owned(),
        };
        // No advice travels in a folded cause: the failure that ends the
        // attempt carries one, and two would read as two instructions.
        assert_eq!(short_cause(&http), "HTTP 403 while fetching the diff");
        // Folding keeps the kind of failure, so an HTTP status never comes back
        // as a connection problem with advice about cables.
        let said = [("glab", "it failed".to_owned())];
        let folded = said_so(http, &[], &said);
        match &folded {
            GithubFailed::Http { hint, .. } => {
                assert_eq!(hint, "Set GITLAB_TOKEN; glab said: it failed");
            }
            other => panic!("expected an HTTP failure, got {other}"),
        }
        // Two routes that both failed are both named, and the failure that
        // knows why leads.
        let folded = said_so(
            GithubFailed::Http {
                forge: Forge::GitLab.title(),
                status: 401,
                what: "fetching the diff".to_owned(),
                hint: "Check the token".to_owned(),
            },
            &[(
                "the page",
                GithubFailed::Http {
                    forge: Forge::GitLab.title(),
                    status: 404,
                    what: "fetching the diff".to_owned(),
                    hint: "".to_owned(),
                },
            )],
            &said,
        );
        assert_eq!(
            folded.to_string(),
            "GitLab returned HTTP 401 while fetching the diff. Check the token; the page said: HTTP 404 while fetching the diff; glab said: it failed"
        );
        // A failure with no room for a tail keeps what the other routes said
        // instead of dropping it: a `glab` failure must not turn into an
        // unrelated complaint about the page.
        let not_diff = GithubFailed::NotDiff {
            forge: Forge::GitLab.title(),
            url: "https://gitlab.com/a/b/-/merge_requests/1".to_owned(),
        };
        let folded = said_so(not_diff, &[], &said);
        assert!(matches!(folded, GithubFailed::Folded { .. }));
        assert!(folded.to_string().ends_with("glab said: it failed"));

        // Nothing folded means the failure is handed back untouched.
        assert_eq!(
            said_so(
                GithubFailed::Network {
                    forge: Forge::GitLab.title(),
                    cause: "io: timeout".to_owned(),
                },
                &[],
                &[],
            )
            .to_string(),
            "Could not reach GitLab (io: timeout). Check your connection and the link, then try again."
        );
        // Anything else keeps its own message.
        assert_eq!(
            short_cause(&GithubFailed::NotDiff {
                forge: Forge::GitLab.title(),
                url: "https://gitlab.com/a/b/-/merge_requests/1".to_owned(),
            }),
            "GitLab returned a page rather than a diff for https://gitlab.com/a/b/-/merge_requests/1. The project may be private, or the link may name something other than a merge request, a commit or a comparison."
        );
    }

    #[test]
    fn a_token_is_spent_on_the_api_path_of_each_page() {
        let mr = gitlab("code.example.com", pull("g/p", 7)).unwrap();
        assert_eq!(
            gitlab_api_request(&mr),
            (
                "https://code.example.com/api/v4/projects/g%2Fp/merge_requests/7/raw_diffs"
                    .to_owned(),
                "text/plain"
            )
        );
        let commit = gitlab(
            "code.example.com",
            Page::Commit {
                project: "g/p".into(),
                sha: "abcdef1".into(),
            },
        )
        .unwrap();
        assert_eq!(
            gitlab_api_request(&commit).0,
            "https://code.example.com/api/v4/projects/g%2Fp/repository/commits/abcdef1/diff"
        );
        // A ref keeps its slashes encoded, so a branch named `feature/x` is one
        // value and not two path segments.
        let compare = gitlab(
            "code.example.com",
            Page::Compare {
                project: "g/p".into(),
                base: "main".into(),
                head: "feature/x".into(),
            },
        )
        .unwrap();
        assert_eq!(
            gitlab_api_request(&compare).0,
            "https://code.example.com/api/v4/projects/g%2Fp/repository/compare?from=main&to=feature%2Fx"
        );
    }

    #[test]
    fn a_patch_is_rebuilt_from_the_changes_gitlab_lists() {
        // The API answers a commit with the list itself, a comparison under
        // `diffs`, and a merge request under `changes`.
        let drawn = r#"{"changes":[{"old_path":"a/x.txt","new_path":"a/x.txt","new_file":false,"deleted_file":false,"renamed_file":false,"a_mode":"100644","b_mode":"100644","diff":"@@ -1,2 +1,2 @@\n one\n-two\n+three"}]}"#;
        let changes = changes_of(drawn)
            .expect("a merge request's changes")
            .changes;
        let patch = patch_from_changes(&changes);
        assert_eq!(
            patch,
            "diff --git a/a/x.txt b/a/x.txt\n--- a/a/x.txt\n+++ b/a/x.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+three\n"
        );
        // Read as a diff, that patch is one file with one added and one removed
        // line, which is what makes the side-by-side view work.
        let parsed = crate::diff::Diff::parse(patch);
        assert_eq!(parsed.files().len(), 1);
        assert_eq!(parsed.files()[0].added, 1);
        assert_eq!(parsed.files()[0].removed, 1);

        let list = r#"[{"old_path":"gone.md","new_path":"gone.md","deleted_file":true,"a_mode":"100644","diff":"@@ -1,1 +0,0 @@\n-bye"},{"old_path":"new.md","new_path":"new.md","new_file":true,"b_mode":"100644","diff":"@@ -0,0 +1,1 @@\n+hello"}]"#;
        let patch = patch_from_changes(&changes_of(list).expect("a commit's diff").changes);
        assert!(patch.contains("diff --git a/gone.md b/gone.md\ndeleted file mode 100644\n--- a/gone.md\n+++ /dev/null\n"));
        assert!(patch.contains(
            "diff --git a/new.md b/new.md\nnew file mode 100644\n--- /dev/null\n+++ b/new.md\n"
        ));

        // A rename says so, and carries no hunks; a file GitLab sent nothing
        // for says that instead of looking unchanged.
        let renamed = r#"[{"old_path":"was.md","new_path":"is.md","renamed_file":true,"diff":""}]"#;
        let patch = patch_from_changes(&changes_of(renamed).expect("a renamed file").changes);
        assert_eq!(
            patch,
            "diff --git a/was.md b/is.md\nrename from was.md\nrename to is.md\n--- a/was.md\n+++ b/is.md\n"
        );
        let empty = r#"[{"old_path":"logo.png","new_path":"logo.png","diff":""}]"#;
        let patch = patch_from_changes(&changes_of(empty).expect("a file with no text").changes);
        assert!(patch.contains("leaf: GitLab sent no changes for this file"));

        // A path with a space is quoted the way git quotes one, or the header
        // would end the path at the space.
        let spaced =
            r#"[{"old_path":"a b/x.txt","new_path":"a b/x.txt","diff":"@@ -1,1 +1,1 @@\n-a\n+b"}]"#;
        let patch = patch_from_changes(&changes_of(spaced).expect("a path with a space").changes);
        assert!(patch.starts_with("diff --git \"a/a b/x.txt\" \"b/a b/x.txt\"\n"));
        assert_eq!(crate::diff::Diff::parse(patch).files().len(), 1);

        // A file made executable changes no lines, so its two modes are the
        // whole change and have to survive.
        let chmod = r#"[{"old_path":"run.sh","new_path":"run.sh","a_mode":"100644","b_mode":"100755","diff":""}]"#;
        let patch = patch_from_changes(&changes_of(chmod).expect("a chmod").changes);
        assert_eq!(
            patch,
            "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n--- a/run.sh\n+++ b/run.sh\n"
        );
        // A rename that also changes the mode says both.
        let both = r#"[{"old_path":"was.sh","new_path":"is.sh","a_mode":"100644","b_mode":"100755","renamed_file":true,"diff":""}]"#;
        let patch = patch_from_changes(&changes_of(both).expect("a rename and a chmod").changes);
        assert!(
            patch.contains(
                "old mode 100644\nnew mode 100755\nrename from was.sh\nrename to is.sh\n"
            )
        );

        // A page GitLab cuts short is refused rather than shown as whole: a
        // review that is missing files looks exactly like one that isn't.
        let capped = r#"{"changes":[],"overflow":true,"changes_count":"1000+"}"#;
        let changed = changes_of(capped).expect("an overflowed merge request");
        assert_eq!(
            changed.cut.as_deref(),
            Some("it sent 0 of at least 1000+ files")
        );
        let timed_out = r#"{"diffs":[],"compare_timeout":true}"#;
        assert_eq!(
            changes_of(timed_out)
                .expect("a comparison that timed out")
                .cut
                .as_deref(),
            Some("it stopped after 0, with more it didn't reach")
        );
        let whole = r#"{"changes":[],"overflow":false,"changes_count":"3"}"#;
        assert!(changes_of(whole).expect("a whole page").cut.is_none());
        match patch_from_json(
            capped,
            "https://gitlab.com/a/b/-/merge_requests/1/changes",
            true,
        ) {
            Err(GithubFailed::Partial { detail, advice, .. }) => {
                assert_eq!(detail, "it sent 0 of at least 1000+ files");
                // `glab` has no commit or comparison command, so only a merge
                // request is pointed at it.
                assert!(advice.contains("glab"));
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        match patch_from_json(timed_out, "https://gitlab.com/a/b/-/compare/x...y", false) {
            Err(GithubFailed::Partial { advice, .. }) => {
                assert!(!advice.contains("glab"), "advice named glab: {advice}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }

        // An error page is not a list of changes, however it arrived.
        assert!(changes_of("<html>Not Found</html>").is_none());
        assert!(changes_of(r#"{"message":"404 Ref Not Found"}"#).is_none());
    }

    #[test]
    fn forgejo_pull_request_diffs_use_their_own_key() {
        let url = "https://codeberg.org/o/r/pulls/7/files";
        let pull = Resource::parse_url(url).unwrap();
        assert_eq!(pull.forge, Forge::Forgejo);
        assert_eq!(pull.key(), "forgejo/codeberg.org/o/r/pulls/7");
        assert!(Resource::parse_url("https://codeberg.org/o/r/issues/7").is_none());
        assert!(Resource::parse_url("https://somewhere.test/o/r/pulls/7").is_none());
    }

    #[test]
    fn a_forgejo_patch_is_not_sent_to_github_when_posting() {
        let pull = Resource::parse_url("https://codeberg.org/o/r/pulls/7").unwrap();
        let anchor = Anchor {
            file: "demo.txt".to_owned(),
            side: Side::New,
            start_line: 1,
            end_line: 1,
        };
        assert!(matches!(
            post_review(Some(&pull), None, None, &anchor, "See this line"),
            Err(GithubFailed::Forgejo(forgejo::ForgejoFailed::LineComment))
        ));
    }

    #[test]
    fn glab_is_asked_only_where_it_can_answer() {
        let none: &[String] = &[];
        let mr = gitlab("gitlab.com", pull("a/b", 12)).unwrap();
        assert_eq!(
            glab_command(&mr, true, none),
            Some(
                [
                    "mr",
                    "diff",
                    "12",
                    "--repo",
                    "https://gitlab.com/a/b",
                    "--raw",
                    "--color",
                    "never"
                ]
                .map(str::to_owned)
                .to_vec()
            )
        );
        // A self-hosted merge request is asked on its own host, never on
        // whichever one `glab` defaults to.
        let configured = parse_hosts("code.example.com");
        let hosted = gitlab("code.example.com", pull("g/p", 7)).unwrap();
        let args = glab_command(&hosted, true, &configured).expect("a named instance");
        assert_eq!(args[3..5], ["--repo", "https://code.example.com/g/p"]);
        // Nothing runs when the CLI is absent, when the page has no `glab`
        // command of its own, or when the host isn't one leaf trusts.
        assert_eq!(glab_command(&mr, false, none), None);
        let commit = gitlab(
            "gitlab.com",
            Page::Commit {
                project: "a/b".into(),
                sha: "abcdef1".into(),
            },
        )
        .unwrap();
        assert_eq!(glab_command(&commit, true, none), None);
        let compare = gitlab(
            "gitlab.com",
            Page::Compare {
                project: "a/b".into(),
                base: "v1".into(),
                head: "v2".into(),
            },
        )
        .unwrap();
        assert_eq!(glab_command(&compare, true, none), None);
        assert_eq!(
            glab_command(
                &gitlab("code.example.com", pull("g/p", 7)).unwrap(),
                true,
                none
            ),
            None
        );
    }

    #[test]
    fn a_self_hosted_instance_is_named_by_its_host_or_by_gitlab_host() {
        let none: &[String] = &[];
        assert_eq!(forge_of_hosts("github.com", none), Some(Forge::GitHub));
        assert_eq!(forge_of_hosts("gitlab.com", none), Some(Forge::GitLab));
        assert_eq!(
            forge_of_hosts("gitlab.example.com", none),
            Some(Forge::GitLab)
        );
        // A name that says nothing is a GitLab once GITLAB_HOST names it.
        assert_eq!(forge_of_hosts("code.example.com", none), None);
        let configured = parse_hosts("code.example.com, https://git2.example.com:8443/");
        assert_eq!(configured, ["code.example.com", "git2.example.com"]);
        assert!(is_gitlab_host("code.example.com", &configured));
        assert!(is_gitlab_host("Code.Example.com:8443", &configured));
        assert!(is_gitlab_host("git2.example.com", &configured));
        assert_eq!(
            forge_of_hosts("code.example.com", &configured),
            Some(Forge::GitLab)
        );
        assert_eq!(
            forge_of_hosts("Code.Example.com", &configured),
            Some(Forge::GitLab)
        );
        // A host that only shares a prefix, or isn't named at all, gets nothing.
        assert!(!is_gitlab_host("code.example.com.evil.test", &configured));
        assert!(!is_gitlab_host("other.example.com", &configured));
        assert!(!is_gitlab_host("", &configured));
        // Naming GitHub as a GitLab by mistake must not send a token there.
        let oops = parse_hosts("github.com");
        assert!(!is_gitlab_host("github.com", &oops));
        assert_eq!(forge_of_hosts("github.com", &oops), Some(Forge::GitHub));
        assert_eq!(
            forge_of_hosts("code.example.com.evil.test", &configured),
            None
        );
    }

    #[test]
    fn gitlab_labels_urls_and_keys_name_their_host() {
        let pull = Resource {
            forge: Forge::GitLab,
            host: "gitlab.com".into(),
            page: Page::Pull {
                project: "a/b/c".into(),
                number: 12,
            },
        };
        assert_eq!(pull.label(), "a/b/c!12");
        assert_eq!(
            pull.diff_url(),
            "https://gitlab.com/a/b/c/-/merge_requests/12.diff"
        );
        // Two hosts can serve one project, and a merge request and a pull
        // request can share a number, so neither shares a saved diff.
        assert_eq!(pull.key(), "gitlab.com/a/b/c/-/merge_requests/12");
        let elsewhere = Resource {
            host: "git.example.com".into(),
            ..pull.clone()
        };
        assert_ne!(elsewhere.key(), pull.key());
        let commit = Resource {
            forge: Forge::GitLab,
            host: "gitlab.com".into(),
            page: Page::Commit {
                project: "o/r".into(),
                sha: "0123456789abcdef".into(),
            },
        };
        assert_eq!(
            commit.diff_url(),
            "https://gitlab.com/o/r/-/commit/0123456789abcdef.diff"
        );
    }

    #[test]
    fn hosts_name_their_forge() {
        assert_eq!(Forge::of_host("github.com"), Some(Forge::GitHub));
        assert_eq!(Forge::of_host("GitLab.com"), Some(Forge::GitLab));
        assert_eq!(Forge::of_host("gitlab.example.com"), Some(Forge::GitLab));
        assert_eq!(
            Forge::of_host("gitlab.example.com:8443"),
            Some(Forge::GitLab)
        );
        assert_eq!(Forge::of_host("code.example.com"), None);
    }

    #[test]
    fn pull_metadata_yields_the_head_sha() {
        let json = r#"{"url":"https://github.com/o/r/pull/2","head":{"ref":"feat","sha":"abc1234def"},"base":{"sha":"0000000"}}"#;
        assert_eq!(json_head_sha(json).as_deref(), Some("abc1234def"));
        let pulls = r#"[{"number":42,"title":"x"},{"number":7}]"#;
        assert_eq!(json_number_after(pulls, "number"), Some(42));
        assert_eq!(json_number_after("[]", "number"), None);
    }

    #[test]
    fn pull_head_sha_does_not_read_other_objects() {
        for json in [
            r#"{"head":null,"base":{"sha":"base"}}"#,
            r#"{"head":{},"base":{"sha":"base"}}"#,
            r#"{"base":{"sha":"base"}}"#,
            r#"{"head":{"sha":42}}"#,
            r#"{"head":{"sha":"truncated"}"#,
        ] {
            assert_eq!(json_head_sha(json), None, "{json}");
        }
        let json = r#"{"head":{"repo":{"sha":"nested"},"sha":"correct"}}"#;
        assert_eq!(json_head_sha(json).as_deref(), Some("correct"));
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(json_escape("a\"b\nc\\d"), "a\\\"b\\nc\\\\d");
        assert_eq!(json_escape("tab\there"), "tab\\there");
    }

    #[test]
    fn a_gitlab_remote_names_the_host_that_serves_its_pages() {
        let web = |remote| web_host_in(remote, "https://code.example.com:8443, git.example.org");
        // An HTTPS remote's port serves the pages too.
        assert_eq!(
            web("https://user:secret@gitlab.example.com:8443/g/p.git").as_deref(),
            Some("gitlab.example.com:8443")
        );
        assert_eq!(
            web("https://gitlab.com:443/g/p.git").as_deref(),
            Some("gitlab.com")
        );
        // An SSH remote's port is SSH's own, so GITLAB_HOST gives the web port.
        assert_eq!(
            web("ssh://git@code.example.com:2222/g/p.git").as_deref(),
            Some("code.example.com:8443")
        );
        assert_eq!(
            web("git@git.example.org:g/p.git").as_deref(),
            Some("git.example.org")
        );
        assert_eq!(web("git@gitlab.com:g/p.git").as_deref(), Some("gitlab.com"));
    }

    #[test]
    fn a_host_that_is_not_a_plain_name_is_refused_everywhere() {
        // A URL parser ends the host at `?` or `#`, so the first two reach
        // evil.test while a check that stops at `/` sees a gitlab.com name.
        // The rest are malformed, and parsers don't read them alike.
        for url in [
            "https://evil.test?.gitlab.com/g/p/-/merge_requests/1",
            "https://evil.test#.gitlab.com/g/p/-/merge_requests/1",
            "https://evil.test\\.gitlab.com/g/p/-/merge_requests/1",
            "https://github.com?.gitlab.com/o/r/pull/1",
            "https://evil%2etest.gitlab.com/g/p/-/merge_requests/1",
            "https://evil test.gitlab.com/g/p/-/merge_requests/1",
            "https://gitlab.example.com:99999/g/p/-/merge_requests/1",
            "https:///g/p/-/merge_requests/1",
        ] {
            assert_eq!(Resource::parse_url(url), None, "{url}");
            assert_eq!(host_and_path(url), None, "{url}");
            assert_eq!(web_host_in(url, ""), None, "{url}");
        }
        for host in [
            "evil.test?.gitlab.com",
            "evil.test#.gitlab.com",
            "evil.test\\.gitlab.com",
            "gitlab.com:70000",
            "",
        ] {
            assert!(!is_gitlab_host(host, &["evil.test".to_owned()]), "{host}");
        }
        let remote = "git@evil.test#.gitlab.com:g/p";
        assert_eq!(host_and_path(remote), None);
        assert_eq!(web_host_in(remote, ""), None);
        // Well-formed hosts still pass.
        assert_eq!(
            bare_host("https://user@Gitlab.Example.com:8443/g/p"),
            Some("gitlab.example.com".into())
        );
        assert_eq!(
            bare_host("my_host-1.example.com"),
            Some("my_host-1.example.com".into())
        );
    }

    #[test]
    fn an_ipv6_host_is_one_host_with_or_without_a_port() {
        let named = parse_hosts("https://[2001:db8::1]");
        assert_eq!(named, ["[2001:db8::1]"]);
        assert!(is_gitlab_host("[2001:db8::1]", &named));
        assert!(is_gitlab_host("[2001:db8::1]:8443", &named));
        assert!(!is_gitlab_host("[2001:db8::2]", &named));
        assert_eq!(
            bare_host("https://user@[2001:db8::1]:8443/x"),
            Some("[2001:db8::1]".into())
        );
        assert_eq!(
            host_and_path("ssh://git@[2001:db8::1]:2222/g/p.git"),
            Some(("[2001:db8::1]".into(), "g/p.git".into()))
        );
        assert_eq!(
            Resource::parse_url("https://[2001:db8::1]:8443/g/p/-/merge_requests/1"),
            gitlab("[2001:db8::1]:8443", pull("g/p", 1))
        );
        assert_eq!(bare_host("[2001:db8::1"), None);
        assert_eq!(bare_host("[2001:db8::1]x"), None);
    }

    #[test]
    fn a_remote_scheme_is_read_without_case() {
        assert_eq!(
            web_host_in("HTTPS://gitlab.example.com:8443/g/p", "").as_deref(),
            Some("gitlab.example.com:8443")
        );
    }

    #[test]
    fn credentials_that_end_the_host_early_are_refused() {
        // A URL parser ends the authority at `?`, `#` or `\`, even before an
        // `@`, so `evil.test?@gitlab.com` reaches evil.test. `u:p?x` isn't a
        // host at all, and parsers don't read it alike.
        for credentials in ["evil.test?", "evil.test#", "evil.test\\", "u:p?x"] {
            let authority = format!("{credentials}@gitlab.com");
            assert_eq!(bare_host(&authority), None, "{authority}");
            assert!(!is_gitlab_host(&authority, &[]), "{authority}");
            let remote = format!("https://{authority}/g/p");
            assert_eq!(host_and_path(&remote), None, "{remote}");
            assert_eq!(web_host_in(&remote, ""), None, "{remote}");
            // An scp-like remote has no password, and its first `:` ends
            // the host, so only user names are tried there.
            if !credentials.contains(':') {
                let scp = format!("{authority}:g/p");
                assert_eq!(host_and_path(&scp), None, "{scp}");
                assert_eq!(web_host_in(&scp, ""), None, "{scp}");
            }
        }
        // Ordinary credentials, even with an `@` in the password, still work.
        assert_eq!(bare_host("user:p@ss@gitlab.com"), Some("gitlab.com".into()));
        assert_eq!(
            host_and_path("https://user:p@ss@gitlab.example.com/g/p.git"),
            Some(("gitlab.example.com".into(), "g/p.git".into()))
        );
        assert_eq!(
            web_host_in("https://user:p@ss@gitlab.example.com:8443/g/p", "").as_deref(),
            Some("gitlab.example.com:8443")
        );
    }

    #[test]
    fn an_empty_port_is_no_port() {
        assert_eq!(
            Resource::parse_url("https://gitlab.com:/g/p/-/merge_requests/1"),
            gitlab("gitlab.com", pull("g/p", 1))
        );
        assert_eq!(
            host_and_path("ssh://git@gitlab.com:/g/p"),
            Some(("gitlab.com".into(), "g/p".into()))
        );
        assert_eq!(
            authority_with_port("gitlab.com:"),
            Some("gitlab.com".into())
        );
        assert_eq!(
            web_host_in("https://gitlab.com:/g/p", "").as_deref(),
            Some("gitlab.com")
        );
        assert_eq!(bare_host("gitlab.com:"), Some("gitlab.com".into()));
    }

    #[test]
    fn a_configured_host_may_carry_any_scheme() {
        assert_eq!(
            parse_hosts("ssh://git@host.example.com"),
            ["host.example.com"]
        );
        assert_eq!(
            parse_hosts("git+ssh://host.example.com:2222/x"),
            ["host.example.com"]
        );
        // Only a scheme is stripped: a later `://` in a path names nothing.
        assert_eq!(
            bare_host("evil.test/x?u=http://gitlab.com"),
            Some("evil.test".into())
        );
    }

    #[test]
    fn a_gitlab_issue_link_is_told_from_a_merge_request_and_a_github_issue() {
        let configured = ["code.example.com".to_owned()];
        for url in [
            "https://gitlab.com/a/b/-/issues/12",
            "https://gitlab.example.com:8443/a/b/c/-/work_items/3#note_1",
            // Without a scheme, as a merge request link may be written.
            "gitlab.com/a/b/-/issues/12",
            // The older form, on a host that is GitLab by name or by setting.
            "https://gitlab.com/a/b/issues/12",
            "gitlab.com/a/b/issues/12?x=1",
            "https://gitlab.com/a/b/issues/12/designs#x",
            "https://gitlab.com/a/b/-/work_items/12?x=1",
            "localhost:8080/a/b/-/issues/12",
            "https://code.example.com/a/b/issues/12",
            // A host that says nothing is read by its `/-/`, as in a link.
            "https://other.example.com/a/b/-/issues/12",
        ] {
            assert!(is_gitlab_issue_link_in(url, &configured), "{url}");
        }
        for url in [
            "https://gitlab.com/a/b/-/merge_requests/12",
            "https://gitlab.com/a/b/merge_requests/12",
            // An `issues` folder in a repository, or a name that isn't an issue's number.
            "https://gitlab.com/a/b/-/blob/main/issues/x",
            "https://gitlab.com/a/b/-/blob/main/issues/12",
            "https://gitlab.com/a/b/-/tree/main/work_items/3",
            "https://gitlab.com/a/b/issues/x",
            "https://gitlab.com/a/b/-/issues/",
            // A project has a group and a name.
            "https://gitlab.com/issues/12",
            // A target, not a link: its first part has no dot or port.
            "gitlab/issues/app!3",
            "gitlab/issues/12",
            "https://github.com/a/b/issues/12",
            "github.com/a/b/issues/12",
            // GitHub is GitHub, whatever its path says.
            "https://github.com/a/-/issues/12",
            "https://gitlab.com@github.com/a/b/-/issues/12",
            "https://gitlab.com\\@evil.test/a/b/-/issues/12",
            // A host that says nothing, and isn't named, has no older form.
            "https://other.example.com/a/b/issues/12",
            "https://codeberg.org/a/b/issues/12",
            "12",
        ] {
            assert!(!is_gitlab_issue_link_in(url, &configured), "{url}");
        }
    }

    /// Answers one request with `response`, and returns the request it read.
    fn serve_once(response: String) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0; 1024];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).unwrap();
                seen.extend_from_slice(&chunk[..read]);
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(seen).unwrap()
        });
        (address, thread)
    }

    /// A listener that nothing should reach: the redirect's destination. It
    /// answers a request if one comes, so a leak fails the test and doesn't
    /// hang it, and returns the request it saw, if any.
    fn untouched() -> (String, std::thread::JoinHandle<Option<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            for _ in 0..40 {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_nonblocking(false).unwrap();
                    let mut chunk = [0; 2048];
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                    return Some(String::from_utf8_lossy(&chunk[..read]).into_owned());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            None
        });
        (address, thread)
    }

    fn redirect_to(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    #[test]
    fn a_gitlab_token_goes_only_to_gitlab_com_and_named_hosts() {
        let named = parse_hosts("code.example.com, gitlab.example.com:8443, github.com");
        for host in [
            "gitlab.com",
            "GitLab.com",
            "code.example.com",
            "gitlab.example.com:8443",
        ] {
            assert!(takes_gitlab_token(host, &named), "{host}");
        }
        // A GitLab by its name alone is read, but gets no token.
        for host in [
            "gitlab.example.com",
            "gitlab.com.evil.test",
            "gitlab.evil.test",
        ] {
            assert!(is_gitlab_host(host, &[]), "{host}");
            assert!(!takes_gitlab_token(host, &[]), "{host}");
        }
        assert!(!takes_gitlab_token("github.com", &named));
        let token = |host| gitlab_token_in(host, Some("fixture".to_owned()), &named);
        assert_eq!(token("gitlab.com").as_deref(), Some("fixture"));
        assert_eq!(token("gitlab.other.example"), None);
        assert!(!takes_gitlab_token("other.example.com", &named));
    }

    #[test]
    fn glab_keeps_another_api_host_only_for_a_host_you_named() {
        let kept = |host: &str, named: &str| {
            !glab_for_in(host, &parse_hosts(named))
                .get_envs()
                .any(|(name, value)| name == "GITLAB_API_HOST" && value.is_none())
        };
        assert!(!kept("gitlab.com", ""));
        assert!(!kept("gitlab.com", "code.example.com"));
        assert!(!kept("gitlab.example.com", ""));
        assert!(kept("code.example.com:8443", "code.example.com"));
    }

    #[test]
    fn a_withheld_token_is_explained() {
        let host = "gitlab.example.com:8443";
        let said = token_withheld(host, true, &[]).unwrap();
        assert!(
            said.contains(&format!("name {host} in GITLAB_HOST")),
            "{said}"
        );
        assert_eq!(token_withheld(host, false, &[]), None);
        assert_eq!(token_withheld(host, true, &parse_hosts(host)), None);
        assert_eq!(token_withheld("gitlab.com", true, &[]), None);
        assert_eq!(token_withheld("code.example.com", true, &[]), None);
    }

    #[test]
    fn glab_reads_environment_tokens_only_where_they_may_go() {
        let taken_out = |host: &str, named: &str| {
            glab_for_in(host, &parse_hosts(named))
                .get_envs()
                .filter(|(_, value)| value.is_none())
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .filter(|name| name.ends_with("TOKEN"))
                .collect::<Vec<_>>()
        };
        let all = [
            "CI_JOB_TOKEN",
            "GITLAB_ACCESS_TOKEN",
            "GITLAB_TOKEN",
            "JOB_TOKEN",
            "OAUTH_TOKEN",
        ];
        assert_eq!(taken_out("gitlab.example.com", ""), all);
        assert!(taken_out("gitlab.example.com", "gitlab.example.com").is_empty());
        assert!(taken_out("gitlab.com", "").is_empty());
    }

    #[test]
    fn a_gitlab_token_is_not_sent_on_after_a_redirect() {
        let (elsewhere, watcher) = untouched();
        let (address, served) = serve_once(redirect_to(&format!("{elsewhere}/other")));
        let failed = http_get_with(
            &format!("{address}/api/v4/x"),
            "text/plain",
            Forge::GitLab,
            Some(("private-token", "fixture-token".to_owned())),
        )
        .unwrap_err();
        assert!(matches!(
            failed,
            GithubFailed::Redirected { status: 302, .. }
        ));
        let message = failed.to_string();
        assert!(message.contains("didn't send your token on"), "{message}");
        assert!(message.contains("current link"), "{message}");
        assert!(
            served
                .join()
                .unwrap()
                .to_ascii_lowercase()
                .contains("private-token: fixture-token")
        );
        // The second address got no request, so nothing was sent to it.
        assert_eq!(watcher.join().unwrap(), None);
    }

    #[test]
    fn a_request_without_a_gitlab_token_still_follows_a_redirect() {
        let (elsewhere, served_there) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_owned(),
        );
        let (address, served) = serve_once(redirect_to(&format!("{elsewhere}/other")));
        let body = http_get_with(&format!("{address}/x"), "text/plain", Forge::GitLab, None);
        assert_eq!(body.unwrap(), "ok");
        served.join().unwrap();
        served_there.join().unwrap();
    }

    #[test]
    fn a_github_request_follows_a_redirect_with_its_token_as_before() {
        let (elsewhere, served_there) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_owned(),
        );
        let (address, served) = serve_once(redirect_to(&format!("{elsewhere}/other")));
        let credential = Some(("authorization", "Bearer fixture-token".to_owned()));
        let body = http_get_with(
            &format!("{address}/x"),
            "text/plain",
            Forge::GitHub,
            credential,
        );
        assert_eq!(body.unwrap(), "ok");
        served.join().unwrap();
        served_there.join().unwrap();
    }

    #[test]
    fn only_a_request_with_a_gitlab_token_reports_a_redirect() {
        let not_modified =
            "HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (address, served) = serve_once(not_modified.to_owned());
        let credential = Some(("authorization", "Bearer fixture-token".to_owned()));
        let body = http_get_with(
            &format!("{address}/x"),
            "text/plain",
            Forge::GitHub,
            credential,
        );
        assert_eq!(body.unwrap(), "");
        served.join().unwrap();
        let (address, served) = serve_once(not_modified.to_owned());
        let body = http_get_with(&format!("{address}/x"), "text/plain", Forge::GitLab, None);
        assert_eq!(body.unwrap(), "");
        served.join().unwrap();
    }

    #[test]
    fn a_bad_status_with_a_gitlab_token_is_the_usual_http_failure() {
        let missing =
            "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope";
        let (address, served) = serve_once(missing.to_owned());
        let failed = http_get_with(
            &format!("{address}/x"),
            "text/plain",
            Forge::GitLab,
            Some(("private-token", "fixture-token".to_owned())),
        )
        .unwrap_err();
        assert!(
            matches!(failed, GithubFailed::Http { status: 404, .. }),
            "{failed}"
        );
        served.join().unwrap();
    }
}
