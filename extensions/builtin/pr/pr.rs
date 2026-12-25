//! Pull request and issue data, and the operations the viewer can perform.

use std::process::{Command, Stdio};
use std::sync::LazyLock;

use serde_json::Value;

use crate::forgejo::{self, Instance};
use crate::github::{self, Forge, Page, Resource};
use crate::gitlab;
use crate::gitlab::pipeline::{Head, Jobs, PipelineJobs};

static GH: LazyLock<bool> = LazyLock::new(|| {
    Command::new("gh")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
});

#[derive(Debug, Clone, thiserror::Error)]
pub enum PrFailed {
    #[error(transparent)]
    Forgejo(#[from] forgejo::ForgejoFailed),
    #[error("{}", forgejo::READ_ONLY)]
    ReadOnly,
    #[error("Could not open the browser. Copy the link. ({cause})")]
    Browser { cause: String },
    #[error(
        "Pull requests are read through the GitHub CLI (`gh`), which isn't installed. Install it from https://cli.github.com, run `gh auth login`, then try again."
    )]
    NoGh,
    #[error("`gh {command}` failed: {cause}")]
    Gh { command: String, cause: String },
    #[error(
        "`gh {command}` answered with something leaf couldn't read ({cause}). Update gh, then try again."
    )]
    Unreadable { command: String, cause: String },
    #[error(
        "{target} isn't a pull request. Use a number (12), owner/repo#12, or a link like https://github.com/owner/repo/pull/12."
    )]
    BadTarget { target: String },
    #[error(
        "#{number} needs a repository, and this folder isn't a GitHub repository. Use owner/repo#{number} or the pull request's link. For a self-hosted GitLab on a name without `gitlab` between dots, such as gitlab-prod.example.com, set GITLAB_HOST to that name."
    )]
    NoRepo { number: u64 },
    #[error(
        "{target} isn't a merge request. Use a number (12), 'group/project!12', or a link like https://gitlab.com/group/project/-/merge_requests/12."
    )]
    BadMergeRequest { target: String },
    #[error(transparent)]
    GitLab(#[from] gitlab::GitLabFailed),
    #[error("{}", gitlab::READ_ONLY)]
    GitLabReadOnly,
    #[error(
        "`leaf pr` doesn't read GitLab issues. Open the issue in your browser. For a merge request, use its number or link."
    )]
    GitLabIssue,
    #[error(
        "!{number} needs a project, and this folder isn't a GitLab checkout. Use 'group/project!{number}' or the merge request's link. For a self-hosted GitLab on a name without `gitlab` between dots, such as gitlab-prod.example.com, set GITLAB_HOST to that name."
    )]
    NoProject { number: u64 },
}

/// The repository selected by the checkout's remotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    GitHub(String),
    GitLab { host: String, project: String },
    Forgejo(Instance, String),
}

/// Where a pull request lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Host {
    GitHub,
    /// The web authority, with its port when it isn't the default.
    GitLab(String),
    Forgejo(Instance),
}

impl Host {
    pub fn forge(&self) -> Forge {
        match self {
            Host::GitHub => Forge::GitHub,
            Host::GitLab(_) => Forge::GitLab,
            Host::Forgejo(_) => Forge::Forgejo,
        }
    }
}

/// A pull request or issue identified by its repository and number.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PrRef {
    pub repo: String,
    pub number: u64,
    pub host: Host,
}

impl PrRef {
    pub(crate) fn github(repo: impl Into<String>, number: u64) -> Self {
        Self {
            repo: repo.into(),
            number,
            host: Host::GitHub,
        }
    }

    /// A URL names its own instance and kind. A shorthand names a PR on the
    /// checkout's instance, or on GitHub if it names a repo from elsewhere.
    pub fn parse(target: &str, here: Option<&Checkout>) -> Result<(Self, Kind), PrFailed> {
        let target = target.trim();
        let bad = || PrFailed::BadTarget {
            target: target.to_owned(),
        };
        if let Some(target) = forgejo::parse_link(target) {
            return Ok(target);
        }
        if let Some(resource) = Resource::parse_url(target)
            && let Page::Pull { project, number } = resource.page
        {
            let host = match resource.forge {
                Forge::GitHub => Host::GitHub,
                Forge::GitLab => Host::GitLab(resource.host),
                // `forgejo::parse_link` has read these already.
                Forge::Forgejo => return Err(bad()),
            };
            let pr = Self {
                repo: project,
                number,
                host,
            };
            return Ok((pr, Kind::Pull));
        }
        if github::is_gitlab_issue_link(target) {
            return Err(PrFailed::GitLabIssue);
        }
        if let Some(Checkout::Forgejo(instance, repo)) = here {
            return forgejo::parse_short(target, instance, repo)
                .map(|pr| (pr, Kind::Pull))
                .ok_or_else(bad);
        }
        if let Some((project, number)) = target.split_once('!') {
            let bad = || PrFailed::BadMergeRequest {
                target: target.to_owned(),
            };
            let number = number
                .parse()
                .ok()
                .filter(|&n: &u64| n > 0)
                .ok_or_else(bad)?;
            let (host, repo) = match (project, here) {
                ("", Some(Checkout::GitLab { host, project })) => (host.clone(), project.clone()),
                ("", _) => return Err(PrFailed::NoProject { number }),
                (project, here) => {
                    let project = Some(project)
                        .filter(|project| project.chars().all(is_project_char))
                        .and_then(github::clean_project)
                        .filter(|project| project.contains('/'))
                        .ok_or_else(bad)?;
                    let host = match here {
                        Some(Checkout::GitLab { host, .. }) => host.clone(),
                        _ => "gitlab.com".to_owned(),
                    };
                    (host, project)
                }
            };
            let pr = Self {
                repo,
                number,
                host: Host::GitLab(host),
            };
            return Ok((pr, Kind::Pull));
        }
        // GitLab writes an issue's number with `#`.
        if matches!(here, Some(Checkout::GitLab { .. })) && target.starts_with('#') {
            return Err(PrFailed::GitLabIssue);
        }
        if let Some((repo, number)) = target.split_once('#')
            && !repo.is_empty()
        {
            let number = number.parse().map_err(|_| bad())?;
            let mut parts = repo.split('/');
            let valid = matches!(
                (parts.next(), parts.next(), parts.next()),
                (Some(owner), Some(name), None) if !owner.is_empty() && !name.is_empty()
            );
            return valid
                .then(|| (Self::github(repo, number), Kind::Pull))
                .ok_or_else(bad);
        }
        let number: u64 = target.trim_start_matches('#').parse().map_err(|_| bad())?;
        match here {
            Some(Checkout::GitHub(repo)) => Ok((Self::github(repo, number), Kind::Pull)),
            Some(Checkout::GitLab { host, project }) => {
                let pr = Self {
                    repo: project.clone(),
                    number: Some(number).filter(|&n| n > 0).ok_or_else(bad)?,
                    host: Host::GitLab(host.clone()),
                };
                Ok((pr, Kind::Pull))
            }
            _ => Err(PrFailed::NoRepo { number }),
        }
    }

    pub fn label(&self) -> String {
        format!("{}{}", self.repo, self.number_label())
    }

    /// The number as its forge writes it: `#12`, or `!12` on GitLab.
    pub fn number_label(&self) -> String {
        format!("{}{}", self.host.forge().sign(), self.number)
    }

    pub fn url(&self) -> String {
        self.resource().web_url()
    }

    pub fn issue_url(&self) -> String {
        let (repo, number) = (&self.repo, self.number);
        match &self.host {
            Host::GitHub => format!("https://github.com/{repo}/issues/{number}"),
            Host::GitLab(host) => format!("https://{host}/{repo}/-/issues/{number}"),
            Host::Forgejo(instance) => {
                format!("https://{}/{repo}/issues/{number}", instance.authority())
            }
        }
    }

    pub fn read_only(&self) -> bool {
        self.host.forge().read_only()
    }

    /// Whether leaf reads this forge's checks. An empty list says nothing
    /// about a forge whose checks it doesn't read.
    pub fn loads_checks(&self) -> bool {
        self.host == Host::GitHub
    }

    pub fn resource(&self) -> Resource {
        let page = Page::Pull {
            project: self.repo.clone(),
            number: self.number,
        };
        match &self.host {
            Host::GitHub => Resource::github(page),
            Host::GitLab(host) => Resource {
                forge: Forge::GitLab,
                host: host.clone(),
                page,
            },
            Host::Forgejo(instance) => Resource {
                forge: Forge::Forgejo,
                host: instance.authority().to_owned(),
                page,
            },
        }
    }

    pub fn checkout(&self) -> String {
        format!("gh pr checkout {}", self.number)
    }
}

/// A row in the list of pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub pr: PrRef,
    pub title: String,
    pub author: String,
    pub updated: String,
    pub draft: bool,
    /// How and when it ended; `None` while it's open.
    pub ended: Option<Ended>,
}

impl Entry {
    /// When the list orders it by: when it ended, else when it last changed.
    pub fn when(&self) -> &str {
        self.ended.as_ref().map_or(&self.updated, |e| &e.at)
    }
}

/// How a merged pull request or closed issue in the list ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub how: Ending,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Merged,
    Completed,
    NotPlanned,
}

impl Ending {
    /// The verb for the row's line: "merged 3d ago".
    pub fn verb(self) -> &'static str {
        match self {
            Ending::Merged => "merged",
            Ending::Completed => "closed",
            Ending::NotPlanned => "closed as not planned",
        }
    }
}

/// Which rows a list tab shows: those still open, or those done with
/// (merged pull requests, closed issues).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Open,
    Done,
}

impl Status {
    /// The switch's label for `kind`: Open, then Merged or Closed.
    pub fn label(self, kind: Kind) -> &'static str {
        match (self, kind) {
            (Status::Open, _) => "Open",
            (Status::Done, Kind::Pull) => "Merged",
            (Status::Done, Kind::Issue) => "Closed",
        }
    }

    pub fn other(self) -> Status {
        match self {
            Status::Open => Status::Done,
            Status::Done => Status::Open,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Open,
    /// A pull request only.
    Draft,
    /// A pull request only.
    Merged,
    /// A pull request closed without merging.
    Closed,
    /// An issue closed as done.
    Completed,
    /// An issue closed as not planned.
    NotPlanned,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Open => "Open",
            State::Draft => "Draft",
            State::Merged => "Merged",
            State::Closed | State::Completed | State::NotPlanned => "Closed",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, State::Open | State::Draft)
    }
}

/// Why an issue is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Completed,
    NotPlanned,
}

impl CloseReason {
    pub const ALL: [CloseReason; 2] = [CloseReason::Completed, CloseReason::NotPlanned];

    pub fn label(self) -> &'static str {
        match self {
            CloseReason::Completed => "completed",
            CloseReason::NotPlanned => "not planned",
        }
    }

    pub fn key(self) -> char {
        match self {
            CloseReason::Completed => 'c',
            CloseReason::NotPlanned => 'n',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    pub fn label(self) -> &'static str {
        match self {
            MergeMethod::Squash => "Squash and merge",
            MergeMethod::Merge => "Merge",
            MergeMethod::Rebase => "Rebase and merge",
        }
    }

    pub fn key(self) -> char {
        match self {
            MergeMethod::Squash => 's',
            MergeMethod::Merge => 'm',
            MergeMethod::Rebase => 'r',
        }
    }

    fn flag(self) -> &'static str {
        match self {
            MergeMethod::Squash => "--squash",
            MergeMethod::Merge => "--merge",
            MergeMethod::Rebase => "--rebase",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Passed,
    Failed,
    Running,
    Skipped,
    // Only GitLab's jobs have the states below.
    /// Waiting for a runner, or for the jobs before it.
    Queued,
    /// The pipeline waits until a person starts it.
    NeedsStart,
    /// It failed, and the pipeline allows that.
    AllowedFailure,
    Canceled,
    /// A person can start it, and nothing waits for it.
    Manual,
}

impl CheckStatus {
    /// Whether it will still change without anyone's help.
    pub fn going(self) -> bool {
        matches!(self, CheckStatus::Running | CheckStatus::Queued)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The job, or the status context's name.
    pub name: String,
    /// The Actions workflow the job is in; empty for status contexts.
    pub workflow: String,
    pub status: CheckStatus,
    pub url: Option<String>,
    pub started: String,
    pub completed: String,
    /// The Actions run and job, or GitLab's pipeline and job.
    pub run_id: Option<u64>,
    pub job_id: Option<u64>,
    /// The GitLab project the job is in, which can be a fork. `None` for GitHub.
    pub project: Option<String>,
    /// What to say in place of how long it took; empty when there's nothing.
    pub note: String,
    /// Whether a trigger allows the whole GitLab pipeline it's in to fail.
    pub may_fail: bool,
}

impl Check {
    /// The workflow and the job, as GitHub names a check.
    pub fn label(&self) -> String {
        if self.workflow.is_empty() || self.workflow == self.name {
            self.name.clone()
        } else {
            format!("{} / {}", self.workflow, self.name)
        }
    }

    /// How long it ran, or has been running, in seconds.
    pub fn elapsed(&self, now: i64) -> Option<i64> {
        // A queued check's start is GitHub's zero date.
        let started = seconds(&self.started).filter(|s| *s > 0)?;
        let end = match self.status {
            CheckStatus::Running => now,
            _ => seconds(&self.completed)?,
        };
        (end >= started).then_some(end - started)
    }
}

/// A duration shortly: `45s`, `3m 12s`, `1h 4m`.
pub fn duration(seconds: i64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

/// The run and job ids in an Actions details link such as
/// `https://github.com/o/r/actions/runs/12/job/34`.
fn actions_ids(url: &str) -> (Option<u64>, Option<u64>) {
    let after = |marker: &str| {
        let rest = &url[url.find(marker)? + marker.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    (after("/actions/runs/"), after("/job/"))
}

/// What the runner marked a log line as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Plain,
    /// A command the step ran, which the runner echoes.
    Command,
    Warning,
    Error,
    Notice,
    Debug,
}

/// One line of a job's log, without its timestamp; colors stay in as escapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub text: String,
    pub kind: LineKind,
}

/// A line, or a group of them the runner folds under a title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogItem {
    Line(LogLine),
    Group { title: String, lines: Vec<LogLine> },
}

/// One step of an Actions job, with its share of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub status: CheckStatus,
    /// Waiting for the steps before it.
    pub queued: bool,
    pub started: String,
    pub completed: String,
    pub items: Vec<LogItem>,
    /// Lines left out before `items`, past `STEP_LINES`.
    pub earlier: usize,
    /// Items left out before `items`. Counted from here, an item keeps its
    /// number as a log grows and more of it is left out.
    pub gone: usize,
}

impl Step {
    pub fn elapsed(&self, now: i64) -> Option<i64> {
        let started = seconds(&self.started).filter(|s| *s > 0)?;
        let end = match self.status {
            CheckStatus::Running => now,
            _ => seconds(&self.completed)?,
        };
        (end >= started).then_some(end - started)
    }

    pub fn lines(&self) -> usize {
        self.items
            .iter()
            .map(|item| match item {
                LogItem::Line(_) => 1,
                LogItem::Group { lines, .. } => lines.len() + 1,
            })
            .sum()
    }

    /// Drops the oldest lines past `STEP_LINES`, and counts them in `earlier`.
    pub(crate) fn keep_last(&mut self) {
        let over = self.lines().saturating_sub(STEP_LINES);
        let mut left = over;
        let mut whole = 0;
        for item in &mut self.items {
            if left == 0 {
                break;
            }
            match item {
                // A group too long to drop whole loses its oldest lines, keeping its title and end.
                LogItem::Group { lines, .. } if lines.len() >= left => {
                    lines.drain(..left);
                    left = 0;
                }
                LogItem::Group { lines, .. } => {
                    left -= lines.len() + 1;
                    whole += 1;
                }
                LogItem::Line(_) => {
                    left -= 1;
                    whole += 1;
                }
            }
        }
        self.items.drain(..whole);
        self.earlier += over;
        self.gone += whole;
    }
}

/// An Actions job's steps, and its log split among them once it's done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobLog {
    pub steps: Vec<Step>,
    /// Whether the job finished; GitHub has its log only then.
    pub done: bool,
    /// Why there's no log, when the steps were read but the log wasn't.
    pub missing: Option<Missing>,
    /// Whether only the end of the log was read.
    pub cut: bool,
    /// How the job ended, and when. GitLab says it only of a job it's asked about.
    pub ended: Option<(CheckStatus, String)>,
}

/// Why a job that's done has no log here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub why: String,
    /// Whether to ask again without being told to.
    pub again: bool,
}

impl Missing {
    /// The job was just read, so a log GitHub can't find may only be late.
    fn from(failed: &PrFailed) -> Self {
        let late = matches!(failed, PrFailed::Gh { cause, .. } if cause.contains("(HTTP 404)"));
        Missing::new(&failed.to_string(), late || failed.may_mend())
    }

    pub(crate) fn new(cause: &str, again: bool) -> Self {
        let next = match again {
            true => " yet; trying again every few seconds.",
            false => ". R tries again,",
        };
        Missing {
            why: format!("Couldn't read this job's log{next} o opens it on GitHub. ({cause})"),
            again,
        }
    }
}

impl JobLog {
    /// Whether this is the job's final log, so it needn't be read again.
    pub fn settled(&self) -> bool {
        self.done && self.missing.is_none()
    }

    /// Whether to read it again without being told to.
    pub fn again(&self) -> bool {
        match &self.missing {
            Some(missing) => missing.again,
            None => !self.done,
        }
    }
}

/// Whether any check is still running, whatever else failed.
pub fn any_running(checks: &[Check]) -> bool {
    checks.iter().any(|c| c.status == CheckStatus::Running)
}

/// Whether any check will still change by itself.
pub fn any_going(checks: &[Check]) -> bool {
    checks.iter().any(|c| c.status.going())
}

/// How many of a step's last lines are kept; the error is nearly always at the end.
const STEP_LINES: usize = 5_000;

impl PrFailed {
    /// Whether asking again soon could go better. GitHub's own refusals, such
    /// as for a job that's gone or a spent rate limit, stay.
    pub(crate) fn may_mend(&self) -> bool {
        match self {
            PrFailed::NoGh => false,
            PrFailed::Gh { cause, .. } => !cause.contains("(HTTP 4"),
            _ => true,
        }
    }
}

/// Reads an Actions job's steps and, once it's done, its log.
pub fn job_log(repo: &str, job: u64) -> Result<JobLog, PrFailed> {
    let json = gh_json(&["api", &format!("repos/{repo}/actions/jobs/{job}")])?;
    let done = text(&json, "status") == "completed";
    let mut steps: Vec<Step> = array(&json, "steps").iter().map(parse_step).collect();
    let mut missing = None;
    if done && !steps.is_empty() {
        let path = format!("repos/{repo}/actions/jobs/{job}/logs");
        match github::gh_raw(&["api", &path], gh) {
            Ok(log) => split_log(&log, &mut steps),
            Err(e) => missing = Some(Missing::from(&e)),
        }
    }
    Ok(JobLog {
        steps,
        done,
        missing,
        cut: false,
        ended: job_end(&json),
    })
}

/// How an Actions job ended, and when, once it has.
fn job_end(job: &Value) -> Option<(CheckStatus, String)> {
    (text(job, "status") == "completed").then(|| (ended_as(job), text(job, "completed_at")))
}

/// What a job or step that's done came to.
fn ended_as(done: &Value) -> CheckStatus {
    match text(done, "conclusion").as_str() {
        "success" | "neutral" => CheckStatus::Passed,
        "skipped" => CheckStatus::Skipped,
        _ => CheckStatus::Failed,
    }
}

fn parse_step(step: &Value) -> Step {
    let status = match text(step, "status").as_str() {
        "completed" => ended_as(step),
        _ => CheckStatus::Running,
    };
    let queued = matches!(
        text(step, "status").as_str(),
        "queued" | "pending" | "waiting"
    );
    Step {
        name: text(step, "name"),
        status,
        queued,
        started: text(step, "started_at"),
        completed: text(step, "completed_at"),
        items: Vec::new(),
        earlier: 0,
        gone: 0,
    }
}

/// The kinds of step the runner opens with a line of its own.
#[derive(Clone, Copy)]
enum Opens {
    Run,
    Post,
    Complete,
}

/// Deals a job's log out to its steps. Lines carry fractional timestamps and
/// steps whole seconds, so a line stays with a step through its last second.
fn split_log(log: &str, steps: &mut [Step]) {
    let ends: Vec<Option<i64>> = steps
        .iter()
        .map(|s| match s.status {
            CheckStatus::Running => None,
            _ => seconds(&s.completed),
        })
        .collect();
    let starts: Vec<Option<i64>> = steps.iter().map(|s| seconds(&s.started)).collect();
    let ran = |i: usize| steps[i].status != CheckStatus::Skipped;
    let mut at = (0..steps.len()).find(|&i| ran(i)).unwrap_or(0);
    // Whether the step at `at` has begun its own work, so the next start is another step's.
    let mut begun = false;
    let mut open: Option<(String, Vec<LogLine>)> = None;
    let mut dealt: Vec<Vec<LogItem>> = vec![Vec::new(); steps.len()];
    for raw in log.lines() {
        let raw = raw.trim_start_matches('\u{feff}');
        let (time, message) = match raw.split_once(' ') {
            Some((stamp, rest)) if seconds(stamp).is_some() => (seconds(stamp), rest),
            _ if seconds(raw).is_some() => (seconds(raw), ""),
            _ => (None, raw),
        };
        let message = message.trim_end();
        // The runner opens steps with the same lines; they place a step's
        // first lines better than whole-second step times can.
        let name = steps[at].name.as_str();
        let start = if message.starts_with("##[group]Run ") && (begun || name == "Set up job") {
            Some(Opens::Run)
        } else if message == "Post job cleanup." && (begun || !name.starts_with("Post ")) {
            Some(Opens::Post)
        } else if message == "Cleaning up orphan processes" {
            Some(Opens::Complete)
        } else {
            None
        };
        let next = match start {
            Some(opens) => (at + 1..steps.len()).find(|&i| {
                let name = steps[i].name.as_str();
                ran(i)
                    && match opens {
                        // A composite action runs several groups in one step,
                        // so a group only opens a step that has begun by then.
                        Opens::Run => {
                            name != "Set up job"
                                && starts[i].is_none_or(|start| time.is_none_or(|t| t >= start))
                        }
                        Opens::Post => name.starts_with("Post "),
                        Opens::Complete => name == "Complete job",
                    }
            }),
            None => time.and_then(|time| {
                let past = ends[at].is_some_and(|end| time > end);
                (at + 1..steps.len()).find(|&i| ran(i)).filter(|_| past)
            }),
        };
        if let Some(next) = next {
            if let Some((title, lines)) = open.take() {
                dealt[at].push(LogItem::Group { title, lines });
            }
            at = next;
            begun = false;
        }
        if message.starts_with("##[group]Run ") || message == "Post job cleanup." {
            begun = true;
        }
        if let Some(title) = message.strip_prefix("##[group]") {
            if let Some((title, lines)) = open.take() {
                dealt[at].push(LogItem::Group { title, lines });
            }
            open = Some((title.to_owned(), Vec::new()));
            continue;
        }
        if message.starts_with("##[endgroup]") {
            if let Some((title, lines)) = open.take() {
                dealt[at].push(LogItem::Group { title, lines });
            }
            continue;
        }
        let line = log_line(message);
        match &mut open {
            Some((_, lines)) => lines.push(line),
            None => dealt[at].push(LogItem::Line(line)),
        }
    }
    if let Some((title, lines)) = open.take() {
        dealt[at].push(LogItem::Group { title, lines });
    }
    for (step, items) in steps.iter_mut().zip(dealt) {
        step.items = items;
        step.keep_last();
    }
}

fn log_line(message: &str) -> LogLine {
    let marked = [
        ("##[error]", LineKind::Error),
        ("##[warning]", LineKind::Warning),
        ("##[notice]", LineKind::Notice),
        ("##[debug]", LineKind::Debug),
        ("##[command]", LineKind::Command),
        ("[command]", LineKind::Command),
    ];
    for (marker, kind) in marked {
        if let Some(text) = message.strip_prefix(marker) {
            return LogLine {
                text: text.to_owned(),
                kind,
            };
        }
    }
    LogLine {
        text: message.to_owned(),
        kind: LineKind::Plain,
    }
}

/// What the checks add up to, as T3 Code words it.
pub fn describe_checks(checks: &[Check]) -> String {
    if checks.is_empty() {
        return "No checks".to_owned();
    }
    let total = checks.len();
    let count = |status| checks.iter().filter(|c| c.status == status).count();
    let failed = count(CheckStatus::Failed);
    let running = checks.iter().filter(|c| c.status.going()).count();
    let mut parts = Vec::new();
    if running > 0 {
        parts.push(format!("{running} of {total} running"));
    }
    if failed > 0 {
        parts.push(if parts.is_empty() {
            format!("{failed} of {total} failing")
        } else {
            format!("{failed} failed")
        });
    }
    if parts.is_empty() {
        let (waiting, canceled) = (count(CheckStatus::NeedsStart), count(CheckStatus::Canceled));
        return if waiting > 0 {
            format!("{waiting} waiting to be started")
        } else if canceled > 0 {
            format!("{canceled} of {total} canceled")
        } else {
            "All checks passed".to_owned()
        };
    }
    parts.join(" · ")
}

/// The worst of the checks: failing beats running, which beats passing.
pub fn checks_status(checks: &[Check]) -> Option<CheckStatus> {
    let any = |status| checks.iter().any(|c| c.status == status);
    if checks.is_empty() {
        None
    } else if any(CheckStatus::Failed) {
        Some(CheckStatus::Failed)
    } else if any_going(checks) {
        Some(CheckStatus::Running)
    } else if any(CheckStatus::NeedsStart) {
        Some(CheckStatus::NeedsStart)
    } else if any(CheckStatus::Canceled) {
        Some(CheckStatus::Canceled)
    } else {
        Some(CheckStatus::Passed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Requested,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    /// Approved, then took the approval back.
    Withdrawn,
}

impl Verdict {
    pub(crate) fn parse(state: &str) -> Option<Self> {
        match state {
            "APPROVED" => Some(Verdict::Approved),
            "CHANGES_REQUESTED" => Some(Verdict::ChangesRequested),
            "COMMENTED" => Some(Verdict::Commented),
            "DISMISSED" => Some(Verdict::Dismissed),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Verdict::Requested => "review requested",
            Verdict::Approved => "approved",
            Verdict::ChangesRequested => "requested changes",
            Verdict::Commented => "commented",
            Verdict::Dismissed => "dismissed",
            Verdict::Withdrawn => "withdrew approval",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reviewer {
    pub login: String,
    pub verdict: Verdict,
}

/// Whether the branch can go in, from GitHub's merge state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mergeability {
    Ready,
    Conflicts,
    Blocked,
    Behind,
    Unstable,
    Unknown,
}

impl Mergeability {
    fn parse(merge_state: &str, mergeable: &str) -> Self {
        match merge_state {
            "CLEAN" | "HAS_HOOKS" => Mergeability::Ready,
            "DIRTY" => Mergeability::Conflicts,
            "BLOCKED" => Mergeability::Blocked,
            "BEHIND" => Mergeability::Behind,
            "UNSTABLE" => Mergeability::Unstable,
            _ if mergeable == "CONFLICTING" => Mergeability::Conflicts,
            _ => Mergeability::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Opened,
    Commit { sha: String, headline: String },
    Comment { body: String },
    Review { verdict: Verdict, body: String },
    Inline { path: String, body: String },
    Merged,
    Closed,
}

/// Something that happened on the pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: Option<String>,
    pub at: String,
    pub actor: String,
    pub kind: EventKind,
    /// Whether its thread is resolved. Only GitLab's are read.
    pub resolved: bool,
}

impl Event {
    pub fn same_identity(&self, other: &Self) -> bool {
        if std::mem::discriminant(&self.kind) != std::mem::discriminant(&other.kind) {
            return false;
        }
        match (&self.id, &other.id) {
            (Some(id), Some(other)) => id == other,
            (None, None) => {
                !self.at.is_empty()
                    && self.at == other.at
                    && self.actor == other.actor
                    && match (&self.kind, &other.kind) {
                        (EventKind::Inline { path, .. }, EventKind::Inline { path: other, .. }) => {
                            path == other
                        }
                        (EventKind::Commit { sha, .. }, EventKind::Commit { sha: other, .. }) => {
                            sha == other
                        }
                        _ => true,
                    }
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InlineComments {
    Complete,
    Stale,
    Unavailable,
    /// The forge has more than leaf reads.
    Partial,
}

/// A pull request or issue read in full. An issue leaves the branch, size,
/// reviewer, check and merge fields empty.
#[derive(Debug, Clone)]
pub struct Detail {
    pub pr: PrRef,
    pub kind: Kind,
    /// Who an issue is assigned to.
    pub assignees: Vec<String>,
    pub title: String,
    pub body: String,
    pub state: State,
    pub author: String,
    pub updated: String,
    pub base: String,
    pub head: String,
    /// The head commit; the diff is cached against it.
    pub head_sha: String,
    pub additions: u64,
    pub deletions: u64,
    pub labels: Vec<String>,
    pub reviewers: Vec<Reviewer>,
    pub checks: Vec<Check>,
    /// The GitLab pipeline the checks come from.
    pub(crate) pipeline: crate::gitlab::pipeline::Head,
    pub mergeability: Mergeability,
    /// The merge methods the repository allows, in the order offered.
    pub methods: Vec<MergeMethod>,
    /// Whether you may merge, close and relabel (write access or above).
    pub can_write: bool,
    /// Signed links to the description's uploads, by upload id, taken from the
    /// rendered body. They expire within minutes, so they are never cached.
    pub media: std::collections::HashMap<String, String>,
    /// The GitLab project that holds the page's uploads.
    pub(crate) uploads: Option<crate::gitlab::Uploads>,
    pub timeline: Vec<Event>,
    pub(crate) inline_comments: InlineComments,
}

impl Detail {
    /// Keeps the jobs read before, if this is still the pipeline they're of.
    pub(crate) fn keep_jobs(&mut self, old: &Detail) {
        if let (Head::Found(new), Head::Found(old_pipeline)) = (&mut self.pipeline, &old.pipeline)
            && (new.id, &new.project) == (old_pipeline.id, &old_pipeline.project)
        {
            new.jobs = old_pipeline.jobs.clone();
            new.why = old_pipeline.why.clone();
            new.read_at = old_pipeline.read_at.clone();
            self.checks = old.checks.clone();
        }
    }

    /// Takes in the jobs read for pipeline `id`, unless another has replaced
    /// it. Returns what to tell the person when the jobs shown are older.
    pub(crate) fn take_jobs(
        &mut self,
        id: u64,
        read: Result<PipelineJobs, String>,
    ) -> Option<String> {
        let Head::Found(pipeline) = &mut self.pipeline else {
            return None;
        };
        if pipeline.id != id {
            return None;
        }
        match read {
            // What's shown is more than what came.
            Ok(PipelineJobs {
                lost: Some(why),
                checks,
                ..
            }) if pipeline.jobs == Jobs::Read
                || (pipeline.jobs == Jobs::Partial && checks.len() < self.checks.len()) =>
            {
                Some(why)
            }
            Ok(read) => {
                // Without this the pipeline stays stale, so the jobs are read again.
                pipeline.read_at = read
                    .lost
                    .is_none()
                    .then(|| (read.status.clone(), read.updated.clone()));
                // The page can have been read since, and know a newer status.
                if read.updated >= pipeline.updated {
                    pipeline.status = read.status;
                    pipeline.updated = read.updated;
                }
                pipeline.why = read.why;
                pipeline.jobs = if read.partial {
                    Jobs::Partial
                } else {
                    Jobs::Read
                };
                self.checks = read.checks;
                None
            }
            Err(why) if matches!(pipeline.jobs, Jobs::Loading | Jobs::Failed(_)) => {
                pipeline.jobs = Jobs::Failed(why);
                None
            }
            Err(why) => Some(why),
        }
    }

    /// What stands beside the tabs: the checks' worst state, and a few words.
    pub fn checks_line(&self) -> Option<(CheckStatus, String)> {
        let sum = checks_status(&self.checks).map(|s| (s, describe_checks(&self.checks)));
        let Head::Found(pipeline) = &self.pipeline else {
            return sum;
        };
        let read = matches!(pipeline.jobs, Jobs::Read | Jobs::Partial);
        match sum {
            Some((CheckStatus::Failed, _)) => sum,
            // Its failure can be in a job leaf didn't read, or in none.
            _ if read && pipeline.failed() => {
                Some((CheckStatus::Failed, "Pipeline failed".to_owned()))
            }
            Some((CheckStatus::Passed, _)) if pipeline.jobs == Jobs::Partial => {
                Some((CheckStatus::Queued, "Not every job was read".to_owned()))
            }
            Some((CheckStatus::Passed, _)) if !pipeline.fine() => {
                Some((pipeline.outcome(), format!("Pipeline {}", pipeline.state())))
            }
            _ => sum,
        }
    }
}

/// Something done to a pull request or an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Merge(MergeMethod),
    Close,
    /// Closes an issue, saying why.
    CloseAs(CloseReason),
    Reopen,
    Ready,
    Draft,
    Approve,
    Comment(String),
    /// Runs jobs of an Actions run again.
    Rerun {
        run: u64,
        scope: Rerun,
        /// The workflow, or for `Rerun::Job` the job, as the footer names it.
        name: String,
    },
}

/// Which of a run's jobs to run again, as GitHub offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rerun {
    Failed,
    Job(u64),
    All,
}

impl Rerun {
    /// GitHub's words for it.
    pub fn label(self) -> &'static str {
        match self {
            Rerun::Failed => "Re-run failed jobs",
            Rerun::Job(_) => "Re-run this job",
            Rerun::All => "Re-run all jobs",
        }
    }
}

impl Action {
    fn args(&self, pr: &PrRef, kind: Kind) -> Vec<String> {
        let number = pr.number.to_string();
        let (verb, extra): (&str, Vec<String>) = match self {
            Action::Merge(method) => ("merge", vec![method.flag().to_owned()]),
            Action::Close => ("close", Vec::new()),
            Action::CloseAs(reason) => (
                "close",
                vec!["--reason".to_owned(), reason.label().to_owned()],
            ),
            Action::Reopen => ("reopen", Vec::new()),
            Action::Ready => ("ready", Vec::new()),
            Action::Draft => ("ready", vec!["--undo".to_owned()]),
            Action::Approve => ("review", vec!["--approve".to_owned()]),
            Action::Comment(body) => ("comment", vec!["--body".to_owned(), body.clone()]),
            Action::Rerun { run, scope, .. } => {
                let run = run.to_string();
                let args: Vec<&str> = match scope {
                    Rerun::Failed => vec!["run", "rerun", &run, "--failed"],
                    Rerun::Job(job) => return rerun_job(*job, &pr.repo),
                    Rerun::All => vec!["run", "rerun", &run],
                };
                let mut args: Vec<String> = args.into_iter().map(str::to_owned).collect();
                args.extend(["-R".to_owned(), pr.repo.clone()]);
                return args;
            }
        };
        let noun = match kind {
            Kind::Pull => "pr",
            Kind::Issue => "issue",
        };
        let mut args = vec![
            noun.to_owned(),
            verb.to_owned(),
            number,
            "-R".to_owned(),
            pr.repo.clone(),
        ];
        args.extend(extra);
        args
    }

    /// What the footer says once it's done.
    pub fn done(&self, pr: &PrRef) -> String {
        let label = format!("#{}", pr.number);
        match self {
            Action::Merge(method) => format!("{label} merged ({})", method.label().to_lowercase()),
            Action::Close => format!("{label} closed"),
            Action::CloseAs(reason) => format!("{label} closed as {}", reason.label()),
            Action::Reopen => format!("{label} reopened"),
            Action::Ready => format!("{label} is ready for review"),
            Action::Draft => format!("{label} is a draft again"),
            Action::Approve => format!("Approved {label}"),
            Action::Comment(_) => format!("Commented on {label}"),
            Action::Rerun { scope, name, .. } => match scope {
                Rerun::Failed => format!("Re-running failed jobs in {name}"),
                Rerun::Job(_) => format!("Re-running {name}"),
                Rerun::All => format!("Re-running all jobs in {name}"),
            },
        }
    }
}

fn rerun_job(job: u64, repo: &str) -> Vec<String> {
    ["run", "rerun", "--job", &job.to_string(), "-R", repo]
        .map(str::to_owned)
        .to_vec()
}

fn gh(args: &[&str]) -> Result<String, PrFailed> {
    if !*GH {
        return Err(PrFailed::NoGh);
    }
    run_gh(Command::new("gh"), args)
}

fn run_gh(mut command: Command, args: &[&str]) -> Result<String, PrFailed> {
    let output = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| PrFailed::Gh {
            command: args.join(" "),
            cause: e.to_string(),
        })?;
    if !output.status.success() {
        let cause = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(PrFailed::Gh {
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

fn gh_json(args: &[&str]) -> Result<Value, PrFailed> {
    let text = gh(args)?;
    serde_json::from_str(&text).map_err(|e| PrFailed::Unreadable {
        command: args.join(" "),
        cause: e.to_string(),
    })
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// A character a project path may hold in a target: GitLab's names are
/// letters, digits, `-`, `_` and `.`, nested with `/`.
fn is_project_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
}

/// The forge and repository (`owner/name`, or a GitLab project) of the
/// current folder, read from its remotes without asking either forge:
/// `upstream` first, so a fork lists its parent.
pub fn current_forge_repo() -> Option<Checkout> {
    ["upstream", "origin"].into_iter().find_map(|remote| {
        let url = git(&["remote", "get-url", remote])?;
        if let Some((instance, repo)) = forgejo::remote(&url) {
            return Some(Checkout::Forgejo(instance, repo));
        }
        let (forge, project) = forge_repo(&url)?;
        match forge {
            Forge::GitHub => Some(Checkout::GitHub(project)),
            Forge::GitLab => Some(Checkout::GitLab {
                host: github::gitlab_web_host(&url)?,
                project,
            }),
            Forge::Forgejo => None,
        }
    })
}

/// The branch checked out here, if any.
pub fn current_branch() -> Option<String> {
    git(&["rev-parse", "--abbrev-ref", "HEAD"]).filter(|branch| branch != "HEAD")
}

/// The forge and project path a remote URL names, over SSH or HTTPS, with the
/// project as deep as its groups are.
fn forge_repo(url: &str) -> Option<(Forge, String)> {
    let (host, path) = github::host_and_path(url)?;
    let forge = github::forge_of(&host)?;
    let path = path.strip_suffix(".git").unwrap_or(&path);
    let parts: Vec<&str> = path.split('/').collect();
    // A GitHub project is exactly `owner/name`; a GitLab one nests as deep as
    // its groups do.
    let whole = parts.iter().all(|part| !part.is_empty())
        && match forge {
            Forge::GitHub => parts.len() == 2,
            Forge::GitLab => parts.len() >= 2,
            Forge::Forgejo => false, // Forgejo remotes need the full authority.
        };
    whole.then(|| (forge, parts.join("/")))
}

/// What the list shows: pull requests or issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Pull,
    Issue,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Kind::Pull => "Pull requests",
            Kind::Issue => "Issues",
        }
    }

    fn qualifier(self) -> &'static str {
        match self {
            Kind::Pull => "is:pr",
            Kind::Issue => "is:issue",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Kind::Pull => "pr",
            Kind::Issue => "issue",
        }
    }
}

/// One search the list is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Branch {
        repo: String,
        branch: String,
    },
    Repo(String),
    ForgejoRepo {
        instance: Instance,
        repo: String,
        kind: Kind,
    },
    GitLab {
        host: String,
        search: gitlab::Search,
    },
    Authored(Kind),
    Reviewing,
    Owned(Kind),
    Assigned(Kind),
}

impl Source {
    pub fn forge(&self) -> Forge {
        match self {
            Source::ForgejoRepo { .. } => Forge::Forgejo,
            Source::GitLab { .. } => Forge::GitLab,
            _ => Forge::GitHub,
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Source::Branch { .. } | Source::Repo(_) | Source::Reviewing | Source::GitLab { .. } => {
                Kind::Pull
            }
            Source::ForgejoRepo { kind, .. } => *kind,
            Source::Authored(kind) | Source::Owned(kind) | Source::Assigned(kind) => *kind,
        }
    }

    fn query(&self, status: Status) -> Result<String, PrFailed> {
        let filter = match (self, status) {
            (Source::Branch { repo, branch }, _) => format!("repo:{repo} head:{branch}"),
            (Source::Repo(repo), _) => format!("repo:{repo}"),
            (Source::ForgejoRepo { .. } | Source::GitLab { .. }, _) => {
                unreachable!("only GitHub is searched this way")
            }
            (Source::Authored(_), _) => "author:@me".to_owned(),
            // A request leaves once it's answered, so done ones are those you reviewed.
            (Source::Reviewing, Status::Open) => "review-requested:@me".to_owned(),
            (Source::Reviewing, Status::Done) => "reviewed-by:@me".to_owned(),
            (Source::Owned(_), _) => format!("user:{}", viewer()?),
            (Source::Assigned(_), _) => "assignee:@me".to_owned(),
        };
        let state = match (status, self.kind()) {
            (Status::Open, _) => "is:open",
            (Status::Done, Kind::Pull) => "is:merged",
            (Status::Done, Kind::Issue) => "is:closed",
        };
        Ok(format!(
            "{} {state} archived:false {filter} sort:updated-desc",
            self.kind().qualifier()
        ))
    }

    fn cache_key(&self, status: Status) -> String {
        let key = match self {
            Source::Branch { repo, branch } => format!("list-branch-{repo}-{branch}"),
            Source::Repo(repo) => format!("list-repo-{repo}"),
            Source::ForgejoRepo { .. } | Source::GitLab { .. } => {
                unreachable!("only GitHub's results are kept on disk")
            }
            Source::Authored(kind) => format!("list-authored-{}", kind.key()),
            Source::Reviewing => "list-reviewing".to_owned(),
            Source::Owned(kind) => format!("list-owned-{}", kind.key()),
            Source::Assigned(kind) => format!("list-assigned-{}", kind.key()),
        };
        match status {
            Status::Open => key,
            Status::Done => format!("{key}-done"),
        }
    }
}

/// The searches behind each tab. Pull requests: this branch's (a default
/// branch has none of its own), this repository's, yours, those waiting on
/// your review, those in repositories you own, and those assigned to you.
/// Issues: yours, those in repositories you own, and those assigned to you.
pub fn sources(here: Option<&str>, branch: Option<&str>) -> Vec<Source> {
    let mut out = Vec::new();
    if let Some(repo) = here {
        if let Some(branch) = branch.filter(|b| !matches!(*b, "main" | "master")) {
            out.push(Source::Branch {
                repo: repo.to_owned(),
                branch: branch.to_owned(),
            });
        }
        out.push(Source::Repo(repo.to_owned()));
    }
    out.extend([
        Source::Authored(Kind::Pull),
        Source::Reviewing,
        Source::Owned(Kind::Pull),
        Source::Assigned(Kind::Pull),
        Source::Authored(Kind::Issue),
        Source::Owned(Kind::Issue),
        Source::Assigned(Kind::Issue),
    ]);
    out
}

/// How a row concerns you, which picks its color in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Relation {
    /// Yours, in your own repository.
    Yours,
    /// Yours, in someone else's repository.
    Outgoing,
    /// Someone else's, in your repository.
    Incoming,
    /// Someone else's, elsewhere: this repository's, or waiting on your review.
    Other,
}

impl Relation {
    pub const ALL: [Relation; 4] = [
        Relation::Yours,
        Relation::Outgoing,
        Relation::Incoming,
        Relation::Other,
    ];

    pub fn of(entry: &Entry, me: &str) -> Self {
        let owner = entry.pr.repo.split('/').next().unwrap_or_default();
        match (
            entry.author.eq_ignore_ascii_case(me),
            owner.eq_ignore_ascii_case(me),
        ) {
            (true, true) => Relation::Yours,
            (true, false) => Relation::Outgoing,
            (false, true) => Relation::Incoming,
            (false, false) => Relation::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Relation::Yours => "yours",
            Relation::Outgoing => "to others",
            Relation::Incoming => "from others",
            Relation::Other => "other",
        }
    }
}

/// Your GitHub login: from gh's own config, which needs no request, or else
/// asked. Kept, so the list can color its rows at once next time.
pub fn viewer() -> Result<String, PrFailed> {
    let login = match gh(&["config", "get", "user", "-h", "github.com"]) {
        Ok(login) if !login.is_empty() => login,
        _ => gh(&["api", "user", "-q", ".login"])?,
    };
    store("viewer", &login);
    Ok(login)
}

/// The login `viewer` found last time.
pub fn cached_viewer() -> Option<String> {
    load("viewer").filter(|login| !login.is_empty())
}

/// One GraphQL search: much faster than `gh search prs`, which goes through REST.
const SEARCH: &str = "query($q: String!, $after: String) { search(query: $q, type: ISSUE, first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { ... on PullRequest { number title isDraft updatedAt mergedAt author { login } repository { nameWithOwner } } ... on Issue { number title updatedAt closedAt stateReason author { login } repository { nameWithOwner } } } } }";

/// How many pages of 100 a done search reads. Open searches read one.
const DONE_PAGES: usize = 3;

pub struct SearchResults {
    pub entries: Vec<Entry>,
    pub truncated: bool,
}

impl SearchResults {
    pub fn complete(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            truncated: false,
        }
    }
}

/// The pull requests or issues one search finds, newest first: open ones, or
/// merged and closed ones. GitHub answers are cached for the next start.
pub fn search(source: &Source, status: Status) -> Result<SearchResults, PrFailed> {
    if let Source::ForgejoRepo {
        instance,
        repo,
        kind,
    } = source
    {
        return Ok(forgejo::search(instance, repo, *kind, status)?);
    }
    if let Source::GitLab { host, search } = source {
        return Ok(gitlab::search(host, search, status)?);
    }
    if !*GH {
        return Err(PrFailed::NoGh);
    }
    let query = source.query(status)?;
    let pages = match status {
        Status::Open => 1,
        Status::Done => DONE_PAGES,
    };
    let mut nodes = Vec::new();
    let mut after: Option<String> = None;
    let mut more = false;
    for _ in 0..pages {
        let mut args = vec![
            "api".to_owned(),
            "graphql".to_owned(),
            "-f".to_owned(),
            format!("query={SEARCH}"),
            "-f".to_owned(),
            format!("q={query}"),
        ];
        if let Some(cursor) = &after {
            args.extend(["-f".to_owned(), format!("after={cursor}")]);
        }
        let json = gh_json(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        let search = json.pointer("/data/search").cloned().unwrap_or(Value::Null);
        nodes.extend(array(&search, "nodes").iter().cloned());
        more = search
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        after = search
            .pointer("/pageInfo/endCursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if !more || after.is_none() {
            break;
        }
    }
    let nodes = match status {
        Status::Done if more => complete_since(nodes),
        _ => nodes,
    };
    let nodes = Value::Array(nodes);
    store(&source.cache_key(status), &nodes.to_string());
    Ok(SearchResults::complete(parse_search(&nodes)))
}

/// A done search cut off, by most recently updated, keeps only the rows that
/// ended after the last row read was updated. A row can't end after its last
/// update, so every row that ended after then was read, and the list has no
/// gaps by end time; an older row could have a newer one missing above it.
fn complete_since(nodes: Vec<Value>) -> Vec<Value> {
    let Some(cutoff) = nodes
        .iter()
        .filter_map(|node| seconds(node.get("updatedAt")?.as_str()?))
        .min()
    else {
        return nodes;
    };
    nodes
        .into_iter()
        .filter(|node| {
            ended(node)
                .and_then(|ended| seconds(&ended.at))
                .is_none_or(|at| at >= cutoff)
        })
        .collect()
}

/// What `search` found last time, if it has run before.
pub fn cached_search(source: &Source, status: Status) -> Option<Vec<Entry>> {
    if source.forge() != Forge::GitHub {
        return None;
    }
    let nodes: Value = serde_json::from_str(&load(&source.cache_key(status))?).ok()?;
    Some(parse_search(&nodes))
}

/// One list from several searches: each row once, newest first. When two
/// searches cached the same row, the fresher copy wins.
pub fn merge(lists: impl IntoIterator<Item = Vec<Entry>>) -> Vec<Entry> {
    let mut by_ref: std::collections::HashMap<PrRef, Entry> = std::collections::HashMap::new();
    for entry in lists.into_iter().flatten() {
        let fresher = match by_ref.get(&entry.pr) {
            Some(kept) => seconds(&entry.updated) > seconds(&kept.updated),
            None => true,
        };
        if fresher {
            by_ref.insert(entry.pr.clone(), entry);
        }
    }
    let mut out: Vec<Entry> = by_ref.into_values().collect();
    // Rows updated at the same second keep a fixed order, so the picked row
    // doesn't jump between redraws.
    // Done rows go by when they ended, open ones by when they last changed.
    out.sort_by(|a, b| {
        seconds(b.when())
            .cmp(&seconds(a.when()))
            .then_with(|| a.pr.repo.cmp(&b.pr.repo))
            .then_with(|| b.pr.number.cmp(&a.pr.number))
    });
    out
}

pub(crate) fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn login(value: &Value, key: &str) -> String {
    value
        .get(key)
        .map(|author| text(author, "login"))
        .filter(|login| !login.is_empty())
        .unwrap_or_else(|| "ghost".to_owned())
}

pub(crate) fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or_default()
}

pub(crate) fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn entry(item: &Value, repo: String) -> Entry {
    Entry {
        pr: PrRef {
            repo,
            number: number(item, "number"),
            host: Host::GitHub,
        },
        title: text(item, "title"),
        author: login(item, "author"),
        updated: text(item, "updatedAt"),
        draft: item
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ended: ended(item),
    }
}

/// A merged pull request's or closed issue's ending, read from the search
/// answer; `None` for an open one, or an answer cached before leaf asked.
fn ended(item: &Value) -> Option<Ended> {
    let at = |key| {
        item.get(key)
            .and_then(Value::as_str)
            .filter(|at| !at.is_empty())
            .map(str::to_owned)
    };
    if let Some(at) = at("mergedAt") {
        return Some(Ended {
            how: Ending::Merged,
            at,
        });
    }
    let how = match item.get("stateReason").and_then(Value::as_str) {
        Some("NOT_PLANNED") => Ending::NotPlanned,
        _ => Ending::Completed,
    };
    at("closedAt").map(|at| Ended { how, at })
}

fn parse_search(json: &Value) -> Vec<Entry> {
    json.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let repo = item.get("repository").map(|r| text(r, "nameWithOwner"))?;
                    (!repo.is_empty()).then(|| entry(item, repo))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Where answers from GitHub are kept between runs.
fn cache_path(key: &str) -> Option<std::path::PathBuf> {
    cache_file(&format!("{key}.json"))
}

/// A file in leaf's pull request cache, `$XDG_CACHE_HOME/leaf/pr`.
pub(crate) fn cache_file(key: &str) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".cache"))
        })?;
    let name: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(base.join("leaf").join("pr").join(name))
}

fn load(key: &str) -> Option<String> {
    std::fs::read_to_string(cache_path(key)?).ok()
}

/// Saves an answer for next time. A cache that can't be written only means
/// the next start waits for GitHub, so failures are let go.
fn store(key: &str, text: &str) {
    let Some(path) = cache_path(key) else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    // Written aside, then moved, so a reader never sees half a file.
    let partial = path.with_extension(format!("{}.part", std::process::id()));
    if std::fs::write(&partial, text).is_ok() && std::fs::rename(&partial, &path).is_err() {
        let _ = std::fs::remove_file(&partial);
    }
}

const VIEW_FIELDS: &str = "number,title,body,state,isDraft,author,createdAt,updatedAt,mergedAt,closedAt,baseRefName,headRefName,headRefOid,additions,deletions,labels,reviewRequests,latestReviews,reviews,comments,commits,statusCheckRollup,mergeable,mergeStateStatus";

fn view_key(pr: &PrRef) -> String {
    format!("view-{}-{}", pr.repo, pr.number)
}

/// Reads a pull request or an issue in full.
pub fn view(pr: &PrRef, kind: Kind) -> Result<Detail, PrFailed> {
    match &pr.host {
        Host::Forgejo(instance) => return Ok(forgejo::view(pr, instance, kind)?),
        Host::GitLab(host) => return Ok(gitlab::view(pr, host)?),
        Host::GitHub => {}
    }
    if !*GH {
        return Err(PrFailed::NoGh);
    }
    match kind {
        Kind::Pull => view_pull(pr),
        Kind::Issue => view_issue(pr),
    }
}

/// The page or issue as `view` read it last time, if it has been read before.
pub fn cached_view(pr: &PrRef, kind: Kind) -> Option<Detail> {
    cached_view_from(pr, kind, load)
}

fn cached_view_from(
    pr: &PrRef,
    kind: Kind,
    read: impl Fn(&str) -> Option<String>,
) -> Option<Detail> {
    // A private Forgejo or GitLab response should not be shown later without
    // its token.
    if pr.host != Host::GitHub {
        return None;
    }
    match kind {
        Kind::Pull => {
            let saved = load_pull(&read(&view_key(pr))?)?;
            Some(parse_saved(pr.clone(), &saved))
        }
        Kind::Issue => {
            let page: Value = serde_json::from_str(&read(&issue_key(pr))?).ok()?;
            Some(parse_issue(pr.clone(), &page))
        }
    }
}

const ISSUE_FIELDS: &str = "number,title,body,state,stateReason,author,createdAt,updatedAt,closedAt,labels,assignees,comments";

fn issue_key(pr: &PrRef) -> String {
    format!("issue-{}-{}", pr.repo, pr.number)
}

/// Reads an issue: its page and comments, and the rendered body for its uploads.
fn view_issue(issue: &PrRef) -> Result<Detail, PrFailed> {
    let rendered = {
        let path = format!("repos/{}/issues/{}", issue.repo, issue.number);
        std::thread::spawn(move || {
            gh(&[
                "api",
                &path,
                "-H",
                "Accept: application/vnd.github.full+json",
                "--jq",
                ".body_html",
            ])
        })
    };
    let number = issue.number.to_string();
    let page = gh_json(&[
        "issue",
        "view",
        &number,
        "-R",
        &issue.repo,
        "--json",
        ISSUE_FIELDS,
    ])?;
    store(&issue_key(issue), &page.to_string());
    let mut detail = parse_issue(issue.clone(), &page);
    if let Some(html) = rendered.join().ok().and_then(Result::ok) {
        detail.media = crate::prmedia::signed_links(&html);
    }
    Ok(detail)
}

fn parse_issue(issue: PrRef, page: &Value) -> Detail {
    let state = match (
        text(page, "state").as_str(),
        text(page, "stateReason").as_str(),
    ) {
        ("CLOSED", "NOT_PLANNED") => State::NotPlanned,
        ("CLOSED", _) => State::Completed,
        _ => State::Open,
    };
    let names = |key: &str, field: &str| -> Vec<String> {
        array(page, key)
            .iter()
            .map(|item| text(item, field))
            .filter(|name| !name.is_empty())
            .collect()
    };
    let author = login(page, "author");
    let created = text(page, "createdAt");
    Detail {
        kind: Kind::Issue,
        assignees: names("assignees", "login"),
        title: text(page, "title"),
        body: text(page, "body"),
        state,
        updated: text(page, "updatedAt"),
        base: String::new(),
        head: String::new(),
        head_sha: String::new(),
        additions: 0,
        deletions: 0,
        labels: names("labels", "name"),
        reviewers: Vec::new(),
        checks: Vec::new(),
        mergeability: Mergeability::Unknown,
        methods: Vec::new(),
        // GitHub decides who may close or reopen; leaf lets it refuse.
        can_write: true,
        media: std::collections::HashMap::new(),
        uploads: None,
        pipeline: Default::default(),
        timeline: timeline(page, &Value::Null, &author, &created, state),
        inline_comments: InlineComments::Complete,
        author,
        pr: issue,
    }
}

fn load_pull(saved: &str) -> Option<Value> {
    serde_json::from_str(saved).ok()
}

fn fetch_inline(
    pr: &PrRef,
    run: impl FnOnce(&[&str]) -> Result<String, PrFailed>,
) -> Result<Vec<Value>, PrFailed> {
    let path = format!(
        "repos/{}/pulls/{}/comments?per_page=100",
        pr.repo, pr.number
    );
    // gh follows the next links and joins REST array pages into one array.
    let args = ["api", &path, "--paginate"];
    serde_json::from_str(&run(&args)?).map_err(|e| PrFailed::Unreadable {
        command: args.join(" "),
        cause: e.to_string(),
    })
}

/// Reads a pull request in full: its page, the repository's merge settings,
/// and the comments left on lines of the diff, all at once.
fn view_pull(pr: &PrRef) -> Result<Detail, PrFailed> {
    let settings = {
        let repo = pr.repo.clone();
        std::thread::spawn(move || {
            gh_json(&[
                "repo",
                "view",
                &repo,
                "--json",
                "squashMergeAllowed,mergeCommitAllowed,rebaseMergeAllowed,viewerPermission",
            ])
        })
    };
    let inline = {
        let pr = pr.clone();
        std::thread::spawn(move || fetch_inline(&pr, gh))
    };
    // The rendered body carries signed links to uploads, which work where
    // github.com wants a browser session (repositories enforcing SAML SSO).
    let rendered = {
        let path = format!("repos/{}/pulls/{}", pr.repo, pr.number);
        std::thread::spawn(move || {
            gh(&[
                "api",
                &path,
                "-H",
                "Accept: application/vnd.github.full+json",
                "--jq",
                ".body_html",
            ])
        })
    };
    let number = pr.number.to_string();
    let page = gh_json(&["pr", "view", &number, "-R", &pr.repo, "--json", VIEW_FIELDS])?;
    // Without the settings, offer every method and let GitHub refuse.
    let settings = settings
        .join()
        .ok()
        .and_then(Result::ok)
        .unwrap_or(Value::Null);
    let inline = inline.join().ok().and_then(Result::ok);
    let key = view_key(pr);
    let mut detail = pull_detail(
        pr.clone(),
        page,
        settings,
        inline,
        || load_pull(&load(&key)?),
        |saved| store(&key, &saved.to_string()),
    );
    // Without the rendered body, uploads are signed through github.com instead.
    if let Some(html) = rendered.join().ok().and_then(Result::ok) {
        detail.media = crate::prmedia::signed_links(&html);
    }
    Ok(detail)
}

fn pull_detail(
    pr: PrRef,
    page: Value,
    settings: Value,
    inline: Option<Vec<Value>>,
    load_saved: impl FnOnce() -> Option<Value>,
    save: impl FnOnce(Value),
) -> Detail {
    let merge_settings = (!settings.is_null()).then_some(&settings);
    if let Some(comments) = inline {
        let inline = Value::Array(comments);
        let detail = parse_detail(pr, &page, merge_settings, &inline);
        save(Value::Object(serde_json::Map::from_iter([
            ("page".into(), page),
            ("settings".into(), settings),
            ("inline".into(), inline),
        ])));
        detail
    } else {
        // The fresh page is useful now, but on disk keep the last complete answer.
        let saved = load_saved();
        let inline = saved
            .as_ref()
            .and_then(|saved| saved.get("inline"))
            .unwrap_or(&Value::Null);
        let mut detail = parse_detail(pr, &page, merge_settings, inline);
        if inline.is_array() {
            detail.inline_comments = InlineComments::Stale;
        }
        detail
    }
}

fn patch_key(pr: &PrRef, head: &str) -> String {
    format!("patch-{}-{}-{head}", pr.repo, pr.number)
}

/// The pull request's patch at commit `head`, if it was fetched before.
/// A push moves the head, so a stale patch is never shown.
pub fn cached_patch(pr: &PrRef, head: &str) -> Option<String> {
    cached_patch_from(pr, head, load)
}

fn cached_patch_from(
    pr: &PrRef,
    head: &str,
    read: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    (pr.host == Host::GitHub && !head.is_empty())
        .then(|| read(&patch_key(pr, head)))
        .flatten()
}

/// Fetches the pull request's patch, keeping it against `head` when known.
pub fn fetch_patch(pr: &PrRef, head: &str) -> Result<String, String> {
    fetch_patch_with(
        pr,
        head,
        |url| {
            crate::github::fetch(url)
                .map(|fetched| fetched.patch)
                .map_err(|e| e.to_string())
        },
        store,
    )
}

/// Only GitHub's patches are kept: a private forge's should not be shown
/// later without its token.
fn fetch_patch_with(
    pr: &PrRef,
    head: &str,
    fetch: impl FnOnce(&str) -> Result<String, String>,
    keep: impl FnOnce(&str, &str),
) -> Result<String, String> {
    let patch = fetch(&pr.url())?;
    if pr.host == Host::GitHub && !head.is_empty() {
        keep(&patch_key(pr, head), &patch);
    }
    Ok(patch)
}

fn parse_saved(pr: PrRef, saved: &Value) -> Detail {
    let settings = saved.get("settings").filter(|s| !s.is_null());
    parse_detail(
        pr,
        saved.get("page").unwrap_or(&Value::Null),
        settings,
        saved.get("inline").unwrap_or(&Value::Null),
    )
}

fn parse_detail(pr: PrRef, page: &Value, settings: Option<&Value>, inline: &Value) -> Detail {
    let state = match (text(page, "state").as_str(), page.get("isDraft")) {
        ("MERGED", _) => State::Merged,
        ("CLOSED", _) => State::Closed,
        (_, Some(Value::Bool(true))) => State::Draft,
        _ => State::Open,
    };
    let names = |key: &str, field: &str| -> Vec<String> {
        array(page, key)
            .iter()
            .map(|item| text(item, field))
            .filter(|name| !name.is_empty())
            .collect()
    };

    let mut reviewers: Vec<Reviewer> = Vec::new();
    for review in array(page, "latestReviews") {
        if let Some(verdict) = Verdict::parse(&text(review, "state")) {
            reviewers.push(Reviewer {
                login: login(review, "author"),
                verdict,
            });
        }
    }
    for request in array(page, "reviewRequests") {
        // A team asks by name, a person by login.
        let name = Some(text(request, "login"))
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| text(request, "name"));
        if !name.is_empty() && !reviewers.iter().any(|r| r.login == name) {
            reviewers.push(Reviewer {
                login: name,
                verdict: Verdict::Requested,
            });
        }
    }

    let methods = match settings {
        Some(settings) => [
            ("squashMergeAllowed", MergeMethod::Squash),
            ("mergeCommitAllowed", MergeMethod::Merge),
            ("rebaseMergeAllowed", MergeMethod::Rebase),
        ]
        .into_iter()
        .filter(|(key, _)| settings.get(key).and_then(Value::as_bool).unwrap_or(false))
        .map(|(_, method)| method)
        .collect(),
        None => vec![MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase],
    };
    let can_write = settings
        .map(|s| text(s, "viewerPermission"))
        .is_none_or(|p| matches!(p.as_str(), "ADMIN" | "MAINTAIN" | "WRITE"));

    let author = login(page, "author");
    let created = text(page, "createdAt");
    Detail {
        kind: Kind::Pull,
        assignees: Vec::new(),
        title: text(page, "title"),
        body: text(page, "body"),
        state,
        updated: text(page, "updatedAt"),
        base: text(page, "baseRefName"),
        head: text(page, "headRefName"),
        head_sha: text(page, "headRefOid"),
        additions: number(page, "additions"),
        deletions: number(page, "deletions"),
        labels: names("labels", "name"),
        reviewers,
        checks: array(page, "statusCheckRollup")
            .iter()
            .map(parse_check)
            .collect(),
        mergeability: Mergeability::parse(
            &text(page, "mergeStateStatus"),
            &text(page, "mergeable"),
        ),
        methods,
        can_write,
        media: std::collections::HashMap::new(),
        uploads: None,
        pipeline: Default::default(),
        timeline: timeline(page, inline, &author, &created, state),
        inline_comments: if inline.is_array() {
            InlineComments::Complete
        } else {
            InlineComments::Unavailable
        },
        author,
        pr,
    }
}

fn parse_check(check: &Value) -> Check {
    let (name, workflow, url) = match text(check, "__typename").as_str() {
        "StatusContext" => (
            text(check, "context"),
            String::new(),
            text(check, "targetUrl"),
        ),
        _ => (
            text(check, "name"),
            text(check, "workflowName"),
            text(check, "detailsUrl"),
        ),
    };
    let (run_id, job_id) = actions_ids(&url);
    let status = match text(check, "__typename").as_str() {
        "StatusContext" => match text(check, "state").as_str() {
            "SUCCESS" => CheckStatus::Passed,
            "FAILURE" | "ERROR" => CheckStatus::Failed,
            _ => CheckStatus::Running,
        },
        _ if text(check, "status") != "COMPLETED" => CheckStatus::Running,
        _ => match text(check, "conclusion").as_str() {
            "SUCCESS" | "NEUTRAL" => CheckStatus::Passed,
            "SKIPPED" => CheckStatus::Skipped,
            "ACTION_REQUIRED" => CheckStatus::Running,
            _ => CheckStatus::Failed,
        },
    };
    Check {
        name,
        workflow,
        status,
        url: (!url.is_empty()).then_some(url),
        started: text(check, "startedAt"),
        completed: text(check, "completedAt"),
        run_id,
        job_id,
        project: None,
        note: String::new(),
        may_fail: false,
    }
}

fn timeline(page: &Value, inline: &Value, author: &str, created: &str, state: State) -> Vec<Event> {
    let mut events = vec![Event {
        id: None,
        at: created.to_owned(),
        actor: author.to_owned(),
        kind: EventKind::Opened,
        resolved: false,
    }];
    for commit in array(page, "commits") {
        let actor = array(commit, "authors")
            .first()
            .map(|a| {
                Some(text(a, "login"))
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| text(a, "name"))
            })
            .unwrap_or_default();
        let sha = text(commit, "oid");
        events.push(Event {
            id: (!sha.is_empty()).then(|| sha.clone()),
            at: text(commit, "committedDate"),
            actor,
            kind: EventKind::Commit {
                sha: sha.chars().take(7).collect(),
                headline: text(commit, "messageHeadline"),
            },
            resolved: false,
        });
    }
    for comment in array(page, "comments") {
        events.push(Event {
            id: Some(text(comment, "id")).filter(|id| !id.is_empty()),
            at: text(comment, "createdAt"),
            actor: login(comment, "author"),
            kind: EventKind::Comment {
                body: text(comment, "body"),
            },
            resolved: false,
        });
    }
    for review in array(page, "reviews") {
        let Some(verdict) = Verdict::parse(&text(review, "state")) else {
            continue;
        };
        let body = text(review, "body");
        // A bare "commented" review is only the wrapper of line comments shown on their own.
        if verdict == Verdict::Commented && visible(&body).is_empty() {
            continue;
        }
        events.push(Event {
            id: Some(text(review, "id")).filter(|id| !id.is_empty()),
            at: text(review, "submittedAt"),
            actor: login(review, "author"),
            kind: EventKind::Review { verdict, body },
            resolved: false,
        });
    }
    for comment in inline.as_array().map(Vec::as_slice).unwrap_or_default() {
        events.push(Event {
            id: comment
                .get("id")
                .and_then(Value::as_u64)
                .map(|id| id.to_string()),
            at: text(comment, "created_at"),
            actor: login(comment, "user"),
            kind: EventKind::Inline {
                path: text(comment, "path"),
                body: text(comment, "body"),
            },
            resolved: false,
        });
    }
    match state {
        State::Merged => events.push(Event {
            id: None,
            at: text(page, "mergedAt"),
            actor: String::new(),
            kind: EventKind::Merged,
            resolved: false,
        }),
        State::Closed | State::Completed | State::NotPlanned => events.push(Event {
            id: None,
            at: text(page, "closedAt"),
            actor: String::new(),
            kind: EventKind::Closed,
            resolved: false,
        }),
        State::Open | State::Draft => {}
    }
    // Oldest first, like a conversation; the sort is stable for equal times.
    events.sort_by_key(|event| seconds(&event.at));
    events
}

/// The body without the HTML comments bots hide state in.
pub fn visible(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Does `action` to the pull request or issue and says what was done.
pub fn perform(pr: &PrRef, kind: Kind, action: &Action) -> Result<String, PrFailed> {
    match pr.host {
        Host::GitHub => {}
        Host::GitLab(_) => return Err(PrFailed::GitLabReadOnly),
        Host::Forgejo(_) => return Err(PrFailed::ReadOnly),
    }
    let args = action.args(pr, kind);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    gh(&refs)?;
    Ok(action.done(pr))
}

/// Opens the pull request's page in the browser.
pub fn open_in_browser(pr: &PrRef) -> Result<(), PrFailed> {
    let number = pr.number.to_string();
    gh(&["pr", "view", &number, "-R", &pr.repo, "--web"]).map(|_| ())
}

/// Opens an issue's page in the browser.
pub fn open_issue(issue: &PrRef) -> Result<(), PrFailed> {
    let number = issue.number.to_string();
    gh(&["issue", "view", &number, "-R", &issue.repo, "--web"]).map(|_| ())
}

// Read-only pages call this off the terminal thread. Some Linux launchers
// stay alive until the browser closes, even after handing it the link.
pub(crate) fn open_url(url: &str) -> Result<(), PrFailed> {
    let launcher = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(launcher);
    command.arg(url);
    wait_for_browser_launcher(command)
}

fn wait_for_browser_launcher(mut command: Command) -> Result<(), PrFailed> {
    let launcher = command.get_program().to_string_lossy().into_owned();
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| PrFailed::Browser {
            cause: format!("`{launcher}`: {error}"),
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(PrFailed::Browser {
            cause: format!("`{launcher}` returned {status}"),
        })
    }
}

/// Seconds since 1970 for an ISO 8601 UTC time such as `2026-11-12T04:29:54Z`.
pub fn seconds(iso: &str) -> Option<i64> {
    let bytes = iso.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let field = |range: std::ops::Range<usize>| iso.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (field(0..4)?, field(5..7)?, field(8..10)?);
    let (hour, minute, second) = (field(11..13)?, field(14..16)?, field(17..19)?);
    // Days from the civil date, after Howard Hinnant's algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

pub(crate) fn utc(stamp: &str) -> String {
    // The viewer reads UTC dates. Forgejo and GitLab can send a local offset.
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
        Some(seconds(stamp)? - offset)
    }) else {
        return stamp.to_owned();
    };
    iso(instant)
}

/// The UTC stamp the viewer reads for `instant`, in Unix seconds.
pub(crate) fn iso(instant: i64) -> String {
    // Invert the viewer's civil date calculation.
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

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// How long ago `iso` was, shortly: `now`, `5m ago`, `3h ago`, `2d ago`, or the date.
pub fn ago(iso: &str, now: i64) -> String {
    let Some(then) = seconds(iso) else {
        return String::new();
    };
    let elapsed = (now - then).max(0);
    match elapsed {
        0..60 => "now".to_owned(),
        60..3_600 => format!("{}m ago", elapsed / 60),
        3_600..86_400 => format!("{}h ago", elapsed / 3_600),
        86_400..2_592_000 => format!("{}d ago", elapsed / 86_400),
        _ => iso.get(..10).unwrap_or(iso).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn server_dates_are_converted_to_utc_even_when_the_day_changes() {
        assert_eq!(utc("2026-01-01T00:38:46.25+01:00"), "2025-12-31T23:38:46Z");
        assert_eq!(utc("2024-02-29T22:08:46-05:30"), "2024-03-01T03:38:46Z");
        assert_eq!(utc("2026-12-02T15:38:46Z"), "2026-12-02T15:38:46Z");
    }

    #[test]
    fn an_item_is_named_the_way_its_forge_writes_it() {
        let on = |host| PrRef {
            repo: "group/team/app".into(),
            number: 12,
            host,
        };
        let gitlab = on(Host::GitLab("gitlab.example.com:8443".into()));
        assert_eq!(gitlab.label(), "group/team/app!12");
        assert_eq!(gitlab.number_label(), "!12");
        assert_eq!(
            gitlab.url(),
            "https://gitlab.example.com:8443/group/team/app/-/merge_requests/12"
        );
        assert_eq!(gitlab.host.forge().pull_noun(), "merge request");
        assert!(gitlab.read_only() && !gitlab.loads_checks());

        let github = on(Host::GitHub);
        assert_eq!(github.number_label(), "#12");
        assert_eq!(github.host.forge().pull_noun(), "pull request");
        assert!(!github.read_only() && github.loads_checks());
        // The same project and number on two hosts are two merge requests.
        assert_ne!(gitlab, on(Host::GitLab("gitlab.com".into())));
    }

    #[cfg(unix)]
    #[test]
    fn a_forgejo_browser_launcher_that_starts_but_fails_offers_the_link_fallback() {
        let launch = |script| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            wait_for_browser_launcher(command)
        };
        assert!(launch("exit 0").is_ok());
        let failure = launch("exit 3").unwrap_err();
        assert!(matches!(failure, PrFailed::Browser { .. }));
        let text = failure.to_string();
        assert!(text.contains("Copy the link"), "{text}");
        assert!(text.contains("exit status: 3"), "{text}");
    }

    #[test]
    fn targets_parse_from_numbers_names_and_links() {
        let checkout = Checkout::GitHub("o/r".into());
        let here = Some(&checkout);
        let pr = |repo: &str, number| (PrRef::github(repo, number), Kind::Pull);
        assert_eq!(PrRef::parse("12", here).unwrap(), pr("o/r", 12));
        assert_eq!(PrRef::parse("#12", here).unwrap(), pr("o/r", 12));
        assert_eq!(PrRef::parse("a/b#3", here).unwrap(), pr("a/b", 3));
        assert_eq!(
            PrRef::parse("https://github.com/a/b/pull/9/files", None).unwrap(),
            pr("a/b", 9)
        );
        assert!(matches!(
            PrRef::parse("12", None),
            Err(PrFailed::NoRepo { number: 12 })
        ));
        assert!(matches!(
            PrRef::parse("a#3", here),
            Err(PrFailed::BadTarget { .. })
        ));
        assert!(matches!(
            PrRef::parse("main", here),
            Err(PrFailed::BadTarget { .. })
        ));
    }

    #[test]
    fn a_forgejo_checkout_resolves_short_pr_references_but_explicit_links_win() {
        let (instance, repo) = forgejo::remote("git@codeberg.org:o/r.git").unwrap();
        let here = Checkout::Forgejo(instance, repo);
        let (pull, kind) = PrRef::parse("#12", Some(&here)).unwrap();
        assert_eq!(
            (pull.url().as_str(), kind),
            ("https://codeberg.org/o/r/pulls/12", Kind::Pull)
        );
        let (pull, _) = PrRef::parse("a/b#12", Some(&here)).unwrap();
        assert_eq!(pull.url(), "https://codeberg.org/a/b/pulls/12");
        let (issue, kind) =
            PrRef::parse("https://codeberg.org/a/b/issues/12#issuecomment-42", None).unwrap();
        assert_eq!(kind, Kind::Issue);
        assert_eq!(issue.issue_url(), "https://codeberg.org/a/b/issues/12");
        assert!(matches!(
            perform(&issue, kind, &Action::Close),
            Err(PrFailed::ReadOnly)
        ));
        let (github, _) = PrRef::parse("https://github.com/a/b/pull/12", Some(&here)).unwrap();
        assert_eq!(github, PrRef::github("a/b", 12));
        assert_ne!(pull, github);
    }

    #[test]
    fn gitlab_targets_name_a_merge_request_on_their_host() {
        let here = Checkout::GitLab {
            host: "gitlab.example.com".into(),
            project: "group/team/app".into(),
        };
        let on = |host: &str, repo: &str, number| {
            let pr = PrRef {
                repo: repo.into(),
                number,
                host: Host::GitLab(host.into()),
            };
            (pr, Kind::Pull)
        };
        for target in ["12", "!12"] {
            assert_eq!(
                PrRef::parse(target, Some(&here)).unwrap(),
                on("gitlab.example.com", "group/team/app", 12)
            );
        }
        assert_eq!(
            PrRef::parse("a/b/c!3", Some(&here)).unwrap(),
            on("gitlab.example.com", "a/b/c", 3)
        );
        assert_eq!(
            PrRef::parse("a/b/c!3", None).unwrap(),
            on("gitlab.com", "a/b/c", 3)
        );
        assert_eq!(
            PrRef::parse(
                "https://code.example.com:8443/a/b/-/merge_requests/9/diffs",
                None
            )
            .unwrap(),
            on("code.example.com:8443", "a/b", 9)
        );
        // `#` with a project is still GitHub's, wherever leaf runs.
        assert_eq!(
            PrRef::parse("o/r#5", Some(&here)).unwrap(),
            (PrRef::github("o/r", 5), Kind::Pull)
        );
        // Anything before `!` but a project path is refused with GitLab's forms.
        for bad in [
            "app!3",
            "a/b!",
            "a/b!0",
            "a//b!3",
            "o/r#5!3",
            "a b/c!3",
            "a/b?x/c!3",
            "a/b:c/d!3",
        ] {
            for checkout in [None, Some(&here)] {
                assert!(
                    matches!(
                        PrRef::parse(bad, checkout),
                        Err(PrFailed::BadMergeRequest { .. })
                    ),
                    "{bad}"
                );
            }
        }
        for good in ["a-b/c_d.e/f9!3", "A/B!3", "gitlab/issues/app!3"] {
            assert!(PrRef::parse(good, None).is_ok(), "{good}");
        }
        assert!(
            PrFailed::BadMergeRequest {
                target: "app!3".into()
            }
            .to_string()
            .contains("'group/project!12'")
        );
        assert!(matches!(
            PrRef::parse("!12", None),
            Err(PrFailed::NoProject { number: 12 })
        ));
    }

    #[test]
    fn a_gitlab_issue_says_leaf_does_not_read_it() {
        let here = Checkout::GitLab {
            host: "gitlab.com".into(),
            project: "a/b".into(),
        };
        for target in [
            "#12",
            "https://gitlab.com/a/b/-/issues/12",
            "https://gitlab.com/a/b/-/work_items/12",
        ] {
            assert!(
                matches!(
                    PrRef::parse(target, Some(&here)),
                    Err(PrFailed::GitLabIssue)
                ),
                "{target}"
            );
        }
    }

    #[test]
    fn a_forgejo_checkout_still_refuses_a_gitlab_target() {
        let (instance, repo) = forgejo::remote("git@codeberg.org:o/r.git").unwrap();
        let here = Checkout::Forgejo(instance, repo);
        assert!(matches!(
            PrRef::parse("a/b!3", Some(&here)),
            Err(PrFailed::BadTarget { .. })
        ));
        assert!(matches!(
            PrRef::parse("app!3", Some(&here)),
            Err(PrFailed::BadTarget { .. })
        ));
    }

    #[test]
    fn nothing_is_sent_to_gitlab_when_asked_to_change_it() {
        let pr = PrRef {
            repo: "a/b".into(),
            number: 1,
            host: Host::GitLab("gitlab.com".into()),
        };
        assert!(matches!(
            perform(&pr, Kind::Pull, &Action::Close),
            Err(PrFailed::GitLabReadOnly)
        ));
    }

    #[test]
    fn a_gitlab_search_has_no_cache_on_disk() {
        let source = Source::GitLab {
            host: "gitlab.com".into(),
            search: gitlab::Search::Authored,
        };
        for status in [Status::Open, Status::Done] {
            assert!(cached_search(&source, status).is_none());
        }
    }

    #[test]
    fn a_patch_is_kept_on_disk_for_github_only() {
        let kept = std::cell::RefCell::new(Vec::new());
        let keep =
            |key: &str, patch: &str| kept.borrow_mut().push((key.to_owned(), patch.to_owned()));
        let fetch = |_: &str| Ok("diff".to_owned());
        let github = PrRef::github("a/b", 1);
        assert_eq!(
            fetch_patch_with(&github, "abc", fetch, keep).unwrap(),
            "diff"
        );
        assert_eq!(
            kept.take(),
            [("patch-a/b-1-abc".to_owned(), "diff".to_owned())]
        );
        // Without a head there is nothing to key the patch by.
        fetch_patch_with(&github, "", fetch, keep).unwrap();
        assert!(kept.take().is_empty());
        for host in [
            Host::GitLab("gitlab.com".into()),
            Host::Forgejo(forgejo::remote("git@codeberg.org:o/r.git").unwrap().0),
        ] {
            let pr = PrRef {
                host,
                ..github.clone()
            };
            assert_eq!(fetch_patch_with(&pr, "abc", fetch, keep).unwrap(), "diff");
            assert!(kept.take().is_empty());
        }
        assert_eq!(
            fetch_patch_with(&github, "abc", |_| Err("down".to_owned()), keep),
            Err("down".to_owned())
        );
        assert!(kept.take().is_empty());
    }

    #[test]
    fn private_answers_are_not_read_back_from_disk() {
        // Whatever the disk holds under a GitHub key, a GitLab item with the
        // same project and number must not be shown it.
        let page = json!({"title": "kept", "state": "OPEN"});
        let saved = json!({"page": page, "settings": null, "inline": []}).to_string();
        let github = PrRef::github("a/b", 1);
        assert!(cached_view_from(&github, Kind::Pull, |_| Some(saved.clone())).is_some());
        assert!(cached_view_from(&github, Kind::Issue, |_| Some(page.to_string())).is_some());
        assert!(cached_patch_from(&github, "abc", |_| Some("diff".to_owned())).is_some());
        for host in [
            Host::GitLab("gitlab.com".into()),
            Host::Forgejo(forgejo::remote("git@codeberg.org:o/r.git").unwrap().0),
        ] {
            let pr = PrRef {
                host,
                ..github.clone()
            };
            assert!(cached_view_from(&pr, Kind::Pull, |_| Some(saved.clone())).is_none());
            assert!(cached_view_from(&pr, Kind::Issue, |_| Some(page.to_string())).is_none());
            assert!(cached_patch_from(&pr, "abc", |_| Some("diff".to_owned())).is_none());
        }
    }

    #[test]
    fn remotes_name_their_forge_and_project() {
        for url in [
            "git@github.com:o/r.git",
            "https://github.com/o/r",
            "https://github.com/o/r.git/",
            "ssh://git@github.com/o/r.git",
        ] {
            assert_eq!(
                forge_repo(url),
                Some((Forge::GitHub, "o/r".to_owned())),
                "{url}"
            );
        }
        // GitLab nests a project under its groups, and says so in its host.
        assert_eq!(
            forge_repo("git@gitlab.com:o/r.git"),
            Some((Forge::GitLab, "o/r".to_owned()))
        );
        assert_eq!(
            forge_repo("git@gitlab.example.com:group/team/project.git"),
            Some((Forge::GitLab, "group/team/project".to_owned()))
        );
        assert_eq!(forge_repo("https://example.com/o/r.git"), None);
        assert_eq!(forge_repo("https://github.com/o"), None);
        // A GitHub project has two segments, so a page below one isn't one.
        assert_eq!(forge_repo("https://github.com/o/r/tree/main"), None);
    }

    #[test]
    fn a_remote_with_a_port_or_a_password_still_names_its_project() {
        assert_eq!(
            forge_repo("ssh://git@gitlab.example.com:2222/group/project.git"),
            Some((Forge::GitLab, "group/project".to_owned()))
        );
        assert_eq!(
            forge_repo("https://user:secret@gitlab.example.com/o/r.git"),
            Some((Forge::GitLab, "o/r".to_owned()))
        );
        assert_eq!(
            forge_repo("git://github.com/o/r.git"),
            Some((Forge::GitHub, "o/r".to_owned()))
        );
    }

    #[test]
    fn the_list_leads_with_this_branch_then_this_repository() {
        assert_eq!(
            sources(Some("o/r"), Some("fix/q")),
            [
                Source::Branch {
                    repo: "o/r".into(),
                    branch: "fix/q".into()
                },
                Source::Repo("o/r".into()),
                Source::Authored(Kind::Pull),
                Source::Reviewing,
                Source::Owned(Kind::Pull),
                Source::Assigned(Kind::Pull),
                Source::Authored(Kind::Issue),
                Source::Owned(Kind::Issue),
                Source::Assigned(Kind::Issue),
            ]
        );
        assert_eq!(
            Source::Assigned(Kind::Pull).query(Status::Open).unwrap(),
            "is:pr is:open archived:false assignee:@me sort:updated-desc"
        );
        assert_eq!(
            sources(Some("o/r"), Some("main"))[0],
            Source::Repo("o/r".into())
        );
        assert_eq!(
            sources(None, Some("fix/q"))[0],
            Source::Authored(Kind::Pull)
        );
        assert_eq!(
            Source::Authored(Kind::Issue).query(Status::Open).unwrap(),
            "is:issue is:open archived:false author:@me sort:updated-desc"
        );
        assert_eq!(
            Source::Branch {
                repo: "o/r".into(),
                branch: "fix/q".into()
            }
            .query(Status::Open)
            .unwrap(),
            "is:pr is:open archived:false repo:o/r head:fix/q sort:updated-desc"
        );
    }

    #[test]
    fn done_searches_ask_for_merged_and_closed_rows() {
        assert_eq!(
            Source::Authored(Kind::Pull).query(Status::Done).unwrap(),
            "is:pr is:merged archived:false author:@me sort:updated-desc"
        );
        assert_eq!(
            Source::Authored(Kind::Issue).query(Status::Done).unwrap(),
            "is:issue is:closed archived:false author:@me sort:updated-desc"
        );
        assert_eq!(
            Source::Reviewing.query(Status::Done).unwrap(),
            "is:pr is:merged archived:false reviewed-by:@me sort:updated-desc"
        );
        assert_ne!(
            Source::Reviewing.cache_key(Status::Open),
            Source::Reviewing.cache_key(Status::Done)
        );
    }

    #[test]
    fn a_cut_off_done_search_keeps_only_rows_with_nothing_missing_above() {
        let node = |number: u64, updated: &str, merged: &str| serde_json::json!({"number": number, "updatedAt": updated, "mergedAt": merged});
        let kept = complete_since(vec![
            node(1, "2026-11-10T00:00:00Z", "2026-11-09T00:00:00Z"),
            // Updated lately, merged long ago: a row merged between the two
            // could have been cut off, so this one goes.
            node(2, "2026-11-08T00:00:00Z", "2026-01-01T00:00:00Z"),
            node(3, "2026-11-05T00:00:00Z", "2026-11-05T00:00:00Z"),
        ]);
        let numbers: Vec<u64> = kept
            .iter()
            .filter_map(|n| n.get("number")?.as_u64())
            .collect();
        assert_eq!(numbers, [1, 3]);
    }

    #[test]
    fn done_rows_carry_how_and_when_they_ended_and_sort_by_it() {
        let nodes = serde_json::json!([
            {"number": 1, "title": "a", "updatedAt": "2026-11-10T00:00:00Z",
             "mergedAt": "2026-11-01T00:00:00Z", "author": {"login": "me"},
             "repository": {"nameWithOwner": "o/r"}},
            {"number": 2, "title": "b", "updatedAt": "2026-11-02T00:00:00Z",
             "closedAt": "2026-11-02T00:00:00Z", "stateReason": "NOT_PLANNED",
             "author": {"login": "me"}, "repository": {"nameWithOwner": "o/r"}},
            {"number": 3, "title": "c", "updatedAt": "2026-11-03T00:00:00Z",
             "author": {"login": "me"}, "repository": {"nameWithOwner": "o/r"}}
        ]);
        let rows = parse_search(&nodes);
        assert_eq!(rows[0].ended.as_ref().map(|e| e.how), Some(Ending::Merged));
        assert_eq!(
            rows[1].ended.as_ref().map(|e| e.how),
            Some(Ending::NotPlanned)
        );
        assert_eq!(rows[2].ended, None);
        // #1 changed last but merged first, so it goes last.
        let order: Vec<u64> = merge([rows]).iter().map(|e| e.pr.number).collect();
        assert_eq!(order, [3, 2, 1]);
    }

    #[test]
    fn saved_answers_read_back_as_the_same_pull_request() {
        let pr = PrRef {
            repo: "o/r".into(),
            number: 3,
            host: Host::GitHub,
        };
        let saved =
            json!({ "page": {"title": "t", "state": "OPEN"}, "settings": null, "inline": null });
        let detail = parse_saved(pr, &saved);
        assert_eq!(detail.title, "t");
        // No settings: every method is offered and GitHub decides.
        assert_eq!(detail.methods.len(), 3);
    }

    fn inline_pr() -> PrRef {
        PrRef {
            repo: "o/r".into(),
            number: 7,
            host: Host::GitHub,
        }
    }

    fn inline_comment(id: u64, body: &str) -> Value {
        json!({"id": id, "user": {"login": "dee"}, "path": "src/find.rs", "body": body})
    }

    fn fake_inline_fetch(fail_second_page: bool) -> Result<Vec<Value>, PrFailed> {
        let first_page = Value::Array((1..=100).map(|id| inline_comment(id, "page one")).collect());
        let second_page = inline_comment(101, "On the second page");
        fetch_inline(&inline_pr(), |args| {
            let mut command = Command::new("/bin/sh");
            command.args([
                "-c",
                r#"
                    if [ "$6" != --paginate ]; then
                        printf '%s\n' "$1"
                    elif [ "$3" = fail ]; then
                        printf '%s\n' "$1"
                        printf 'could not fetch page 2\n' >&2
                        exit 1
                    else
                        printf '%s,%s]\n' "${1%]}" "$2"
                    fi
                "#,
                "fake-gh",
                &first_page.to_string(),
                &second_page.to_string(),
                if fail_second_page { "fail" } else { "ok" },
            ]);
            run_gh(command, args)
        })
    }

    #[test]
    fn inline_comments_from_the_second_page_are_parsed_and_saved() {
        let mut saved = None;
        let detail = pull_detail(
            inline_pr(),
            json!({"title": "Fresh title"}),
            Value::Null,
            Some(fake_inline_fetch(false).unwrap()),
            || None,
            |value| saved = Some(value),
        );
        let cached = parse_saved(inline_pr(), &saved.unwrap());
        for detail in [detail, cached] {
            let inline: Vec<_> = detail
                .timeline
                .iter()
                .filter(|e| matches!(e.kind, EventKind::Inline { .. }))
                .collect();
            assert_eq!(inline.len(), 101);
            let last = inline
                .iter()
                .find(|e| e.id.as_deref() == Some("101"))
                .unwrap();
            assert_eq!(
                last.kind,
                EventKind::Inline {
                    path: "src/find.rs".into(),
                    body: "On the second page".into(),
                }
            );
        }
    }

    #[test]
    fn a_second_page_failure_keeps_the_saved_inline_result_and_fresh_page() {
        let saved = std::cell::RefCell::new(json!({
            "page": {"title": "Saved title"},
            "settings": null,
            "inline": [inline_comment(999, "Saved comment")],
        }));
        let detail = pull_detail(
            inline_pr(),
            json!({
                "title": "New title",
                "comments": [{"id": "ordinary", "body": "Fresh conversation"}],
            }),
            Value::Null,
            fake_inline_fetch(true).ok(),
            || Some(saved.borrow().clone()),
            |value| *saved.borrow_mut() = value,
        );
        assert_eq!(detail.inline_comments, InlineComments::Stale);
        assert_eq!(detail.title, "New title");
        let ids: Vec<_> = detail
            .timeline
            .iter()
            .filter_map(|e| e.id.as_deref())
            .collect();
        assert_eq!(ids, ["ordinary", "999"]);
        let cached = parse_saved(inline_pr(), &saved.borrow());
        assert_eq!(cached.title, "Saved title");
        assert_eq!(cached.timeline[1].id.as_deref(), Some("999"));
    }

    #[test]
    fn missing_inline_results_are_not_treated_as_an_empty_saved_page() {
        for (saved, expected) in [
            (None, InlineComments::Unavailable),
            (Some(json!({"page": {}})), InlineComments::Unavailable),
            (Some(json!({"inline": null})), InlineComments::Unavailable),
            (Some(json!({"inline": []})), InlineComments::Stale),
        ] {
            let detail = pull_detail(
                inline_pr(),
                json!({"title": "Still opens"}),
                Value::Null,
                None,
                || saved,
                |_| panic!("a failed fetch must not save a snapshot"),
            );
            assert_eq!(detail.inline_comments, expected);
            assert_eq!(detail.title, "Still opens");
        }
    }

    #[test]
    fn times_count_back_from_now() {
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2000-03-01T00:00:00Z"), Some(951_868_800));
        let now = seconds("2026-11-12T04:30:00Z").unwrap();
        assert_eq!(ago("2026-11-12T04:29:54Z", now), "now");
        assert_eq!(ago("2026-11-12T04:20:00Z", now), "10m ago");
        assert_eq!(ago("2026-11-11T22:30:00Z", now), "6h ago");
        assert_eq!(ago("2026-11-09T04:30:00Z", now), "3d ago");
        assert_eq!(ago("2025-01-02T00:00:00Z", now), "2025-01-02");
        assert_eq!(ago("", now), "");
    }

    fn check(status: CheckStatus) -> Check {
        Check {
            name: "ci".into(),
            workflow: String::new(),
            status,
            url: None,
            started: String::new(),
            completed: String::new(),
            run_id: None,
            job_id: None,
            project: None,
            note: String::new(),
            may_fail: false,
        }
    }

    #[test]
    fn a_failed_check_doesnt_hide_one_still_running() {
        assert!(any_running(&[
            check(CheckStatus::Failed),
            check(CheckStatus::Running)
        ]));
        assert!(!any_running(&[
            check(CheckStatus::Failed),
            check(CheckStatus::Passed)
        ]));
    }

    #[test]
    fn a_failure_that_time_can_mend_is_told_from_one_it_cannot() {
        let gh = |cause: &str| PrFailed::Gh {
            command: "api repos/o/r/actions/jobs/7".into(),
            cause: cause.into(),
        };
        for mends in [
            "gh: Server Error (HTTP 502)",
            "error connecting to api.github.com",
        ] {
            assert!(gh(mends).may_mend(), "{mends}");
        }
        for lasts in [
            "gh: Not Found (HTTP 404)",
            "gh: API rate limit exceeded (HTTP 403)",
        ] {
            assert!(!gh(lasts).may_mend(), "{lasts}");
        }
        assert!(!PrFailed::NoGh.may_mend());
    }

    #[test]
    fn a_log_github_no_longer_has_is_not_asked_for_again() {
        for (cause, again) in [
            ("gh: Server Error (HTTP 502)", true),
            // The job was just read, so its log may only be late.
            ("gh: Not Found (HTTP 404)", true),
            // What GitHub says of a log it deleted for its age.
            ("gh: Server Error (HTTP 410)", false),
            ("gh: API rate limit exceeded (HTTP 403)", false),
        ] {
            let missing = Missing::from(&PrFailed::Gh {
                command: "api repos/o/r/actions/jobs/7/logs".into(),
                cause: cause.into(),
            });
            assert_eq!(missing.again, again, "{cause}");
            let says = missing.why.contains("trying again every few seconds");
            assert_eq!(says, again, "{}", missing.why);
            assert!(missing.why.contains(cause), "{}", missing.why);
        }
    }

    #[test]
    fn a_job_says_how_and_when_it_ended() {
        let job = |status, conclusion| json!({"status": status, "conclusion": conclusion, "completed_at": "2026-12-24T10:00:00Z"});
        for (conclusion, status) in [
            ("success", CheckStatus::Passed),
            ("failure", CheckStatus::Failed),
            ("cancelled", CheckStatus::Failed),
            ("skipped", CheckStatus::Skipped),
        ] {
            let at = "2026-12-24T10:00:00Z".to_owned();
            assert_eq!(job_end(&job("completed", conclusion)), Some((status, at)));
        }
        assert_eq!(job_end(&job("in_progress", "")), None);
    }

    #[test]
    fn a_log_that_failed_to_download_is_read_again() {
        let log = |missing: Option<&str>| JobLog {
            steps: Vec::new(),
            done: true,
            missing: missing.map(|why| Missing {
                why: why.to_owned(),
                again: true,
            }),
            cut: false,
            ended: None,
        };
        assert!(log(None).settled());
        assert!(!log(Some("HTTP 502")).settled());
    }

    #[test]
    fn a_composite_steps_own_run_groups_stay_in_it() {
        let step = |name: &str, started: &str, completed: &str| {
            parse_step(&serde_json::json!({
                "name": name, "status": "completed", "conclusion": "success",
                "started_at": started, "completed_at": completed,
            }))
        };
        let mut steps = vec![
            step("Set up job", "2026-11-13T16:00:00Z", "2026-11-13T16:00:01Z"),
            step(
                "Set up toolchain",
                "2026-11-13T16:00:01Z",
                "2026-11-13T16:00:20Z",
            ),
            step("Run tests", "2026-11-13T16:00:20Z", "2026-11-13T16:00:40Z"),
        ];
        let log = [
            "2026-11-13T16:00:00.5Z Current runner version",
            "2026-11-13T16:00:01.2Z ##[group]Run ./.github/actions/setup",
            "2026-11-13T16:00:01.3Z ##[endgroup]",
            "2026-11-13T16:00:05.0Z ##[group]Run rustup toolchain install",
            "2026-11-13T16:00:05.1Z ##[endgroup]",
            "2026-11-13T16:00:06.0Z ##[error]toolchain not found",
            "2026-11-13T16:00:21.0Z ##[group]Run cargo test",
            "2026-11-13T16:00:21.1Z ##[endgroup]",
        ]
        .join("\n");
        split_log(&log, &mut steps);
        let titles = |step: &Step| -> Vec<String> {
            step.items
                .iter()
                .map(|item| match item {
                    LogItem::Group { title, .. } => title.clone(),
                    LogItem::Line(line) => line.text.clone(),
                })
                .collect()
        };
        assert_eq!(
            titles(&steps[1]),
            [
                "Run ./.github/actions/setup",
                "Run rustup toolchain install",
                "toolchain not found"
            ]
        );
        assert_eq!(titles(&steps[2]), ["Run cargo test"]);
    }

    #[test]
    fn a_group_longer_than_the_limit_keeps_its_end() {
        let mut steps = vec![parse_step(&serde_json::json!({
            "name": "Run tests", "status": "completed", "conclusion": "failure",
            "started_at": "2026-11-13T16:00:00Z", "completed_at": "2026-11-13T16:00:59Z",
        }))];
        let mut log = String::from("2026-11-13T16:00:01.0Z ##[group]Run cargo test\n");
        for n in 0..STEP_LINES + 10 {
            log.push_str(&format!("2026-11-13T16:00:02.0Z line {n}\n"));
        }
        log.push_str("2026-11-13T16:00:03.0Z ##[error]test failed\n");
        log.push_str("2026-11-13T16:00:03.1Z ##[endgroup]\n");
        split_log(&log, &mut steps);
        let step = &steps[0];
        assert_eq!(step.lines(), STEP_LINES);
        assert_eq!((step.earlier, step.gone), (12, 0));
        let Some(LogItem::Group { title, lines }) = step.items.first() else {
            panic!("the group is gone: {:?}", step.items.first());
        };
        assert_eq!(title, "Run cargo test");
        assert_eq!(lines.first().map(|l| l.text.as_str()), Some("line 12"));
        assert_eq!(
            lines.last(),
            Some(&LogLine {
                text: "test failed".into(),
                kind: LineKind::Error
            })
        );
    }

    #[test]
    fn checks_add_up_like_t3_code_says_them() {
        let check = |status| Check {
            name: "ci".into(),
            workflow: String::new(),
            status,
            url: None,
            started: String::new(),
            completed: String::new(),
            run_id: None,
            job_id: None,
            project: None,
            note: String::new(),
            may_fail: false,
        };
        assert_eq!(describe_checks(&[]), "No checks");
        assert_eq!(
            describe_checks(&[check(CheckStatus::Passed), check(CheckStatus::Skipped)]),
            "All checks passed"
        );
        assert_eq!(
            describe_checks(&[check(CheckStatus::Passed), check(CheckStatus::Failed)]),
            "1 of 2 failing"
        );
        assert_eq!(
            describe_checks(&[check(CheckStatus::Running), check(CheckStatus::Failed)]),
            "1 of 2 running · 1 failed"
        );
        assert_eq!(
            checks_status(&[check(CheckStatus::Running), check(CheckStatus::Passed)]),
            Some(CheckStatus::Running)
        );
    }

    #[test]
    fn gitlab_job_states_add_up_to_what_a_person_must_know() {
        use CheckStatus::*;
        let sum = |statuses: &[CheckStatus]| {
            let checks: Vec<Check> = statuses.iter().map(|&s| check(s)).collect();
            (checks_status(&checks), describe_checks(&checks))
        };
        // Optional work and allowed failures don't hold anything back.
        assert_eq!(
            sum(&[Passed, Manual, Skipped, AllowedFailure]),
            (Some(Passed), "All checks passed".into())
        );
        assert_eq!(
            sum(&[Passed, Queued]),
            (Some(Running), "1 of 2 running".into())
        );
        assert_eq!(
            sum(&[Passed, NeedsStart]),
            (Some(NeedsStart), "1 waiting to be started".into())
        );
        assert_eq!(
            sum(&[Passed, Canceled]),
            (Some(Canceled), "1 of 2 canceled".into())
        );
        assert_eq!(
            sum(&[NeedsStart, Canceled, Failed]),
            (Some(Failed), "1 of 3 failing".into())
        );
        assert!(any_going(&[check(Queued)]) && !any_running(&[check(Queued)]));
        assert!(!any_going(&[check(NeedsStart), check(Canceled)]));
    }

    #[test]
    fn bot_state_in_html_comments_is_hidden() {
        assert_eq!(visible("<!-- x -->\n\n**Done**<!-- y\nz -->!"), "**Done**!");
        assert_eq!(visible("<!-- open"), "");
    }

    #[test]
    fn a_pull_request_reads_into_its_parts() {
        let page = json!({
            "number": 7, "title": "fix: quotes", "body": "Body", "state": "OPEN", "isDraft": false,
            "author": {"login": "marcos"}, "createdAt": "2026-11-11T22:00:00Z",
            "updatedAt": "2026-11-12T04:00:00Z", "baseRefName": "main", "headRefName": "fix/q",
            "additions": 57, "deletions": 4, "changedFiles": 2,
            "labels": [{"name": "size:M"}], "assignees": [],
            "reviewRequests": [{"login": "bob"}, {"name": "core"}],
            "latestReviews": [{"author": {"login": "ann"}, "state": "APPROVED"}],
            "reviews": [
                {"id": "PRR_review", "author": {"login": "ann"}, "state": "APPROVED", "body": "", "submittedAt": "2026-11-12T01:00:00Z"},
                {"author": {"login": "bot"}, "state": "COMMENTED", "body": "<!-- hidden -->", "submittedAt": "2026-11-12T01:00:00Z"}
            ],
            "comments": [{"id": "IC_comment", "author": {"login": "cy"}, "body": "nice", "createdAt": "2026-11-11T23:00:00Z"}],
            "commits": [{"oid": "a93cd2543365", "messageHeadline": "fix: quotes", "committedDate": "2026-11-11T22:30:00Z", "authors": [{"login": "marcos"}]}],
            "statusCheckRollup": [
                {"__typename": "StatusContext", "context": "CodeRabbit", "state": "SUCCESS", "targetUrl": ""},
                {"__typename": "CheckRun", "name": "test", "workflowName": "CI", "status": "IN_PROGRESS", "conclusion": "", "detailsUrl": "https://x"}
            ],
            "mergeable": "MERGEABLE", "mergeStateStatus": "BLOCKED"
        });
        let settings = json!({"squashMergeAllowed": true, "mergeCommitAllowed": false, "rebaseMergeAllowed": true, "viewerPermission": "READ"});
        let inline = json!([{"id": 42, "user": {"login": "dee"}, "path": "src/find.rs", "body": "why?", "created_at": "2026-11-12T02:00:00Z"}]);
        let pr = PrRef {
            repo: "o/r".into(),
            number: 7,
            host: Host::GitHub,
        };
        let detail = parse_detail(pr, &page, Some(&settings), &inline);
        assert_eq!(detail.state, State::Open);
        assert_eq!(detail.labels, ["size:M"]);
        assert_eq!(
            detail.reviewers,
            [
                Reviewer {
                    login: "ann".into(),
                    verdict: Verdict::Approved
                },
                Reviewer {
                    login: "bob".into(),
                    verdict: Verdict::Requested
                },
                Reviewer {
                    login: "core".into(),
                    verdict: Verdict::Requested
                },
            ]
        );
        assert_eq!(detail.checks[0].status, CheckStatus::Passed);
        assert_eq!(detail.checks[1].label(), "CI / test");
        assert_eq!(detail.checks[1].status, CheckStatus::Running);
        assert_eq!(detail.mergeability, Mergeability::Blocked);
        assert_eq!(detail.methods, [MergeMethod::Squash, MergeMethod::Rebase]);
        assert!(!detail.can_write);
        let kinds: Vec<&str> = detail
            .timeline
            .iter()
            .map(|e| match e.kind {
                EventKind::Opened => "opened",
                EventKind::Commit { .. } => "commit",
                EventKind::Comment { .. } => "comment",
                EventKind::Review { .. } => "review",
                EventKind::Inline { .. } => "inline",
                EventKind::Merged => "merged",
                EventKind::Closed => "closed",
            })
            .collect();
        assert_eq!(kinds, ["opened", "commit", "comment", "review", "inline"]);
        let ids: Vec<_> = detail
            .timeline
            .iter()
            .map(|event| event.id.as_deref())
            .collect();
        assert_eq!(
            ids,
            [
                None,
                Some("a93cd2543365"),
                Some("IC_comment"),
                Some("PRR_review"),
                Some("42")
            ]
        );
    }

    #[test]
    fn drafts_merged_and_closed_read_from_state() {
        let pr = PrRef {
            repo: "o/r".into(),
            number: 1,
            host: Host::GitHub,
        };
        let state = |page: Value| parse_detail(pr.clone(), &page, None, &Value::Null).state;
        assert_eq!(
            state(json!({"state": "OPEN", "isDraft": true})),
            State::Draft
        );
        assert_eq!(
            state(json!({"state": "MERGED", "isDraft": false})),
            State::Merged
        );
        assert_eq!(
            state(json!({"state": "CLOSED", "isDraft": true})),
            State::Closed
        );
    }

    #[test]
    fn each_pull_request_lists_once_newest_first() {
        let e = |number, updated: &str| Entry {
            pr: PrRef {
                repo: "o/r".into(),
                number,
                host: Host::GitHub,
            },
            title: String::new(),
            author: String::new(),
            updated: updated.into(),
            draft: false,
            ended: None,
        };
        let merged = merge([
            vec![e(1, "2026-01-01T00:00:00Z"), e(2, "2026-02-01T00:00:00Z")],
            vec![e(2, "2026-02-01T00:00:00Z"), e(3, "2026-03-01T00:00:00Z")],
        ]);
        let numbers: Vec<_> = merged.iter().map(|e| e.pr.number).collect();
        assert_eq!(numbers, [3, 2, 1]);
    }

    #[test]
    fn the_fresher_copy_of_a_row_wins() {
        let e = |title: &str, updated: &str| Entry {
            pr: PrRef {
                repo: "o/r".into(),
                number: 7,
                host: Host::GitHub,
            },
            title: title.into(),
            author: String::new(),
            updated: updated.into(),
            draft: false,
            ended: None,
        };
        let merged = merge([
            vec![e("old", "2026-01-01T00:00:00Z")],
            vec![e("new", "2026-02-01T00:00:00Z")],
            vec![e("older", "2025-12-01T00:00:00Z")],
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "new");
    }

    #[test]
    fn rows_updated_together_keep_a_fixed_order() {
        let e = |repo: &str, number| Entry {
            pr: PrRef {
                repo: repo.into(),
                number,
                host: Host::GitHub,
            },
            title: String::new(),
            author: String::new(),
            updated: "2026-01-01T00:00:00Z".into(),
            draft: false,
            ended: None,
        };
        let rows = |lists: Vec<Vec<Entry>>| -> Vec<(String, u64)> {
            merge(lists)
                .into_iter()
                .map(|e| (e.pr.repo, e.pr.number))
                .collect()
        };
        let one = rows(vec![vec![e("b/r", 1), e("a/r", 2), e("a/r", 5)]]);
        let other = rows(vec![vec![e("a/r", 5)], vec![e("a/r", 2), e("b/r", 1)]]);
        assert_eq!(one, other);
        assert_eq!(one[0], ("a/r".to_owned(), 5));
    }

    #[test]
    fn rows_are_colored_by_whose_they_are_and_where() {
        let e = |repo: &str, author: &str| Entry {
            pr: PrRef {
                repo: repo.into(),
                number: 1,
                host: Host::GitHub,
            },
            title: String::new(),
            author: author.into(),
            updated: String::new(),
            draft: false,
            ended: None,
        };
        assert_eq!(Relation::of(&e("Me/leaf", "me"), "me"), Relation::Yours);
        assert_eq!(Relation::of(&e("o/r", "me"), "me"), Relation::Outgoing);
        assert_eq!(Relation::of(&e("me/leaf", "ann"), "me"), Relation::Incoming);
        assert_eq!(Relation::of(&e("o/r", "ann"), "me"), Relation::Other);
    }

    #[test]
    fn actions_become_gh_commands() {
        let pr = PrRef {
            repo: "o/r".into(),
            number: 7,
            host: Host::GitHub,
        };
        assert_eq!(
            Action::Merge(MergeMethod::Squash).args(&pr, Kind::Pull),
            ["pr", "merge", "7", "-R", "o/r", "--squash"]
        );
        assert_eq!(
            Action::Draft.args(&pr, Kind::Pull),
            ["pr", "ready", "7", "-R", "o/r", "--undo"]
        );
        assert_eq!(
            Action::Comment("hi".into()).args(&pr, Kind::Pull),
            ["pr", "comment", "7", "-R", "o/r", "--body", "hi"]
        );
        assert_eq!(
            Action::CloseAs(CloseReason::NotPlanned).args(&pr, Kind::Issue),
            [
                "issue",
                "close",
                "7",
                "-R",
                "o/r",
                "--reason",
                "not planned"
            ]
        );
        assert_eq!(
            Action::Reopen.args(&pr, Kind::Issue),
            ["issue", "reopen", "7", "-R", "o/r"]
        );
    }

    #[test]
    fn an_issue_reads_its_state_reason_and_comments() {
        let issue = PrRef {
            repo: "o/r".into(),
            number: 3,
            host: Host::GitHub,
        };
        let detail = parse_issue(
            issue,
            &json!({
                "title": "Crash on open",
                "state": "CLOSED",
                "stateReason": "NOT_PLANNED",
                "author": {"login": "ann"},
                "createdAt": "2026-11-01T00:00:00Z",
                "closedAt": "2026-11-03T00:00:00Z",
                "assignees": [{"login": "me"}],
                "labels": [{"name": "bug"}],
                "comments": [{"id": "IC_issue", "author": {"login": "me"}, "body": "Can't reproduce", "createdAt": "2026-11-02T00:00:00Z"}]
            }),
        );
        assert_eq!(detail.kind, Kind::Issue);
        assert_eq!(detail.state, State::NotPlanned);
        assert_eq!(detail.assignees, ["me"]);
        assert_eq!(detail.labels, ["bug"]);
        assert_eq!(detail.timeline[1].id.as_deref(), Some("IC_issue"));
        let kinds: Vec<_> = detail.timeline.iter().map(|e| &e.kind).collect();
        assert_eq!(
            kinds,
            [
                &EventKind::Opened,
                &EventKind::Comment {
                    body: "Can't reproduce".into()
                },
                &EventKind::Closed
            ]
        );
    }
}
