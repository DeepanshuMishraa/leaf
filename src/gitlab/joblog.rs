//! A GitLab job's log, as the steps `prview` shows. GitLab sends one text.
//! The runner marks where each section of it starts and ends, and stamps each
//! line with the time and the stream it came from.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use super::{Client, FileFailed, pipeline};
use crate::pr::{self, CheckStatus, JobLog, LineKind, LogItem, LogLine, Step};

/// The runner's stamp: the time, the stream, and `+` when the line goes on
/// from the stream's last one. Older runners write none.
static STAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z ([0-9a-fA-F]{2}[OE])([+ ]|$)")
        .expect("a fixed pattern")
});

/// Where a section starts or ends: which, when, and its name.
static MARK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\x1b\[0K)*section_(start|end):(\d{1,11}):([\w.-]+)(?:\[[^\]\r]*\])?(?:\r|$)(?:\x1b\[0K)*")
        .expect("a fixed pattern")
});

static ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("a fixed pattern"));

/// A section the runner puts around the job's real steps.
const WRAPPER: &str = "concrete";

/// The section that runs the job's script.
const SCRIPT: &str = "step_script";

/// How much of a log's end leaf reads.
const LOG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum LogFailed {
    #[error("GitLab gives job logs only to people who are signed in. {0}")]
    SignedOut(String),
    #[error(
        "GitLab doesn't let you read this log. It limits the logs of jobs that run with debug logging."
    )]
    Forbidden,
    #[error("This job has no log, or you can't see it.")]
    Missing,
    #[error("This log is too big to read here, because GitLab at {0} didn't send only its end.")]
    TooBig(String),
    #[error("GitLab at {host} got too many requests.{}", asks(.wait))]
    Throttled {
        host: String,
        wait: Option<Duration>,
    },
    #[error("GitLab at {host} returned HTTP {status}.")]
    Http { host: String, status: u16 },
    #[error("Could not reach GitLab at {host} ({cause}).")]
    Read { host: String, cause: String },
}

/// What GitLab asks of whoever asked it too often.
fn asks(wait: &Option<Duration>) -> String {
    wait.and_then(|wait| i64::try_from(wait.as_secs()).ok())
        .map(|wait| format!(" It asks leaf to wait {}.", pr::duration(wait)))
        .unwrap_or_default()
}

impl LogFailed {
    fn from(client: &Client, failed: FileFailed) -> Self {
        let host = client.host.clone();
        match failed {
            FileFailed::SignedOut | FileFailed::Refused(401) => {
                LogFailed::SignedOut(client.sign_in())
            }
            FileFailed::Refused(403) => LogFailed::Forbidden,
            FileFailed::Refused(404) => LogFailed::Missing,
            FileFailed::Refused(status) => LogFailed::Http { host, status },
            FileFailed::Throttled(wait) => LogFailed::Throttled { host, wait },
            FileFailed::TooBig => LogFailed::TooBig(host),
            FileFailed::Read(cause) => LogFailed::Read { host, cause },
        }
    }

    /// Whether asking again, for a job that's over, would say the same.
    pub(crate) fn lasts(&self) -> bool {
        matches!(
            self,
            LogFailed::Forbidden | LogFailed::Missing | LogFailed::TooBig(_)
        )
    }

    /// Whether to ask again without being told to. GitLab that was asked too
    /// often and doesn't say how long to wait would only be asked more.
    pub(crate) fn may_mend(&self) -> bool {
        !matches!(self, LogFailed::Throttled { wait: None, .. })
    }

    /// How long GitLab asks to be left alone.
    pub(crate) fn wait(&self) -> Option<Duration> {
        match self {
            LogFailed::Throttled { wait, .. } => *wait,
            _ => None,
        }
    }
}

/// The log of a job in `project`, which can be another than the page's.
pub(crate) fn read(
    host: &str,
    project: &str,
    job: u64,
    status: CheckStatus,
) -> Result<JobLog, LogFailed> {
    read_with(&Client::new(host), project, job, status)
}

/// Why a followed job's log couldn't be read.
pub(crate) struct Unfollowed {
    pub(crate) why: LogFailed,
    /// Whether asking again would say the same.
    pub(crate) last: bool,
    /// How the job ended and when, if it did.
    pub(crate) ended: Option<(CheckStatus, String)>,
}

/// The log of a job that ran when its list was last read, and how the job is
/// now. A push replaces the list, so GitLab is asked about the job alone.
pub(crate) fn follow(host: &str, project: &str, job: u64) -> Result<JobLog, Unfollowed> {
    follow_with(&Client::new(host), project, job)
}

fn follow_with(client: &Client, project: &str, job: u64) -> Result<JobLog, Unfollowed> {
    // Asked before the log, so the log of a job that ended is all of it.
    let (status, at) = job_state(client, project, job).map_err(|why| Unfollowed {
        last: why.lasts(),
        why,
        ended: None,
    })?;
    let ended = at.map(|at| (status, at));
    match read_with(client, project, job, status) {
        Ok(log) => Ok(JobLog { ended, ..log }),
        Err(why) => Err(Unfollowed {
            last: why.lasts() && ended.is_some(),
            why,
            ended,
        }),
    }
}

fn job_state(
    client: &Client,
    project: &str,
    job: u64,
) -> Result<(CheckStatus, Option<String>), LogFailed> {
    let path = format!("projects/{}/jobs/{job}", project.replace('/', "%2F"));
    let part = client
        .signed(|credential| client.fetch(&path, credential, None))
        .map_err(|failed| LogFailed::from(client, failed))?;
    let job = serde_json::from_slice(&part.bytes).map_err(|e| LogFailed::Read {
        host: client.host.clone(),
        cause: e.to_string(),
    })?;
    Ok(pipeline::rest_state(&job))
}

fn read_with(
    client: &Client,
    project: &str,
    job: u64,
    status: CheckStatus,
) -> Result<JobLog, LogFailed> {
    let project = project.replace('/', "%2F");
    let part = client
        .tail(&format!("projects/{project}/jobs/{job}/trace"), LOG_BYTES)
        .map_err(|failed| LogFailed::from(client, failed))?;
    Ok(JobLog {
        steps: steps(&String::from_utf8_lossy(&part.bytes), part.cut, status),
        done: !status.going(),
        missing: None,
        cut: part.cut,
        ended: None,
    })
}

/// The steps of `log`, for a job in `status`. `cut` is whether `log` is only
/// the end of a longer one.
pub(crate) fn steps(log: &str, cut: bool, status: CheckStatus) -> Vec<Step> {
    let mut reader = Reader {
        cut,
        around: cut,
        steps: Vec::new(),
        sections: Vec::new(),
        open: Vec::new(),
        grouped: false,
        failure: Vec::new(),
    };
    for line in lines(log, cut) {
        reader.line(&line);
    }
    reader.finish(status)
}

/// The log's lines without their stamps, each one whole.
fn lines(log: &str, cut: bool) -> Vec<String> {
    let mut whole: Vec<String> = Vec::new();
    let mut last = "";
    // What's left of a cut line is dropped, unless it's all there is.
    let log = match log.split_once('\n') {
        Some((_, rest)) if cut && !rest.is_empty() => rest,
        _ => log,
    };
    for raw in log.lines() {
        let (stream, goes_on, text) = match STAMP.captures(raw) {
            Some(stamp) => {
                let (all, [stream, mark]) = stamp.extract();
                (stream, mark == "+", &raw[all.len()..])
            }
            None => ("", false, raw),
        };
        match whole.last_mut() {
            Some(line) if goes_on && stream == last => line.push_str(text),
            _ => whole.push(text.to_owned()),
        }
        last = stream;
    }
    whole
}

/// `text` as a terminal leaves it after each carriage return draws over it.
fn drawn(text: &str) -> &str {
    text.rsplit('\r')
        .find(|part| !plain(part).trim().is_empty())
        .unwrap_or("")
}

fn plain(text: &str) -> String {
    ESCAPE.replace_all(text, "").into_owned()
}

struct Reader {
    cut: bool,
    /// Whether a section that started before the cut can still be open around
    /// what's read. It can't once one of the runner's own starts or ends.
    around: bool,
    steps: Vec<Step>,
    /// The section each step is; empty for what no section holds.
    sections: Vec<String>,
    /// The open sections' names: a step, a group in it, then deeper ones.
    open: Vec<String>,
    /// Whether the last item of the last step is the open group.
    grouped: bool,
    /// What the runner said when the job failed, outside any section.
    failure: Vec<LogLine>,
}

/// Whether the runner runs this section after the script, failed or not.
fn follows_script(name: &str) -> bool {
    name == "after_script"
        || name == "cleanup_file_variables"
        || name.starts_with("archive_cache")
        || name.starts_with("upload_artifacts")
}

impl Reader {
    fn line(&mut self, line: &str) {
        let mut at = 0;
        // A section's title is on the line that starts it.
        let mut untitled = false;
        for mark in MARK.captures_iter(line) {
            let (all, [which, time, name]) = mark.extract();
            let start = mark.get(0).expect("the whole match").start();
            self.text(&line[at..start], untitled);
            at = start + all.len();
            untitled = which == "start" && self.start(name, time);
            if which == "end" {
                self.end(name, time);
            }
        }
        if at == 0 || !drawn(&line[at..]).is_empty() {
            self.print(drawn(&line[at..]), untitled);
        }
    }

    fn text(&mut self, text: &str, untitled: bool) {
        let text = drawn(text);
        if !text.is_empty() {
            self.print(text, untitled);
        }
    }

    /// Opens a section. True when the text after it is its title.
    fn start(&mut self, name: &str, time: &str) -> bool {
        if name == WRAPPER {
            return false;
        }
        if name == SCRIPT || follows_script(name) {
            self.around = false;
        }
        self.open.push(name.to_owned());
        match self.open.len() {
            1 => self.push(name, time),
            2 => {
                self.last().items.push(LogItem::Group {
                    title: name.to_owned(),
                    lines: Vec::new(),
                });
                self.grouped = true;
            }
            _ => return false,
        }
        true
    }

    fn end(&mut self, name: &str, time: &str) {
        if let Some(at) = self.open.iter().rposition(|open| open == name) {
            self.open.truncate(at);
            if at < 2 {
                self.grouped = false;
            }
            if at == 0 {
                self.last().completed = iso(time);
            }
        } else if self.around && name != WRAPPER && self.open.is_empty() {
            self.enclose(name, time);
            self.around = name != SCRIPT && !follows_script(name);
        }
    }

    /// Puts all that was read so far in one step: a section that ends and
    /// never started was open before the cut, around all of it.
    fn enclose(&mut self, name: &str, time: &str) {
        let inside: Vec<_> = self.sections.drain(..).zip(self.steps.drain(..)).collect();
        self.push(name, "");
        let step = self.last();
        step.completed = iso(time);
        for (section, inner) in inside {
            // What no section held, or one that started before the cut too.
            if section.is_empty() || inner.started.is_empty() {
                if step.items.is_empty() {
                    step.items = inner.items;
                } else {
                    step.items.extend(inner.items);
                }
                continue;
            }
            let lines = inner.items.into_iter().flat_map(|item| match item {
                LogItem::Line(line) => vec![line],
                LogItem::Group { title, mut lines } => {
                    lines.insert(0, log_line(&title, LineKind::Plain));
                    lines
                }
            });
            step.items.push(LogItem::Group {
                title: inner.name,
                lines: lines.collect(),
            });
        }
    }

    fn print(&mut self, text: &str, untitled: bool) {
        // Past a section's end, a cut log is back in what was open around it.
        let back = self.around
            && self.open.is_empty()
            && self.sections.last().is_some_and(|name| !name.is_empty());
        if self.steps.is_empty() || back {
            self.push("", "");
        }
        let bare = plain(text);
        let bare = bare.trim();
        // A step whose first line is a command keeps the section's name.
        if untitled && !(self.open.len() == 1 && bare.starts_with("$ ")) {
            let grouped = self.grouped;
            let last = self.last();
            match last.items.last_mut() {
                Some(LogItem::Group { title, .. }) if grouped => *title = bare.to_owned(),
                _ => last.name = bare.to_owned(),
            }
            return;
        }
        let line = if let Some(said) = bare.strip_prefix("ERROR: ") {
            log_line(said, LineKind::Error)
        } else if let Some(said) = bare.strip_prefix("WARNING: ") {
            log_line(said, LineKind::Warning)
        } else {
            log_line(text.trim_end(), LineKind::Plain)
        };
        if self.open.is_empty() && self.steps.len() > 1 && bare.starts_with("ERROR: Job failed") {
            self.failure.push(line);
            return;
        }
        let grouped = self.grouped;
        let items = &mut self.last().items;
        match items.last_mut() {
            Some(LogItem::Group { lines, .. }) if grouped => lines.push(line),
            _ => items.push(LogItem::Line(line)),
        }
    }

    fn push(&mut self, name: &str, started: &str) {
        self.sections.push(name.to_owned());
        self.steps.push(Step {
            name: name.to_owned(),
            status: CheckStatus::Passed,
            queued: false,
            started: iso(started),
            completed: String::new(),
            items: Vec::new(),
            earlier: 0,
            gone: 0,
        });
    }

    /// The step a failed job failed in: its script, or else the last one
    /// that isn't for after a failure.
    fn culprit(&self) -> usize {
        let last = |wanted: &dyn Fn(&str) -> bool| self.sections.iter().rposition(|s| wanted(s));
        last(&|name| name == SCRIPT)
            .or_else(|| last(&|name| !follows_script(name)))
            .unwrap_or(0)
    }

    fn finish(mut self, status: CheckStatus) -> Vec<Step> {
        if self.steps.is_empty() {
            return self.steps;
        }
        for step in &mut self.steps {
            while let Some(LogItem::Line(line)) = step.items.last()
                && plain(&line.text).trim().is_empty()
            {
                step.items.pop();
            }
        }
        // The section around it all hasn't ended.
        if self.around && self.steps.len() > 1 {
            self.enclose("", "");
        }
        let culprit = self.culprit();
        let failure = self.failure.drain(..).map(LogItem::Line);
        self.steps[culprit].items.extend(failure);
        let last = self.steps.len() - 1;
        let unfinished = !self.open.is_empty() || last == 0 && self.sections[0].is_empty();
        match status {
            CheckStatus::Failed | CheckStatus::AllowedFailure => {
                self.steps[culprit].status = CheckStatus::Failed;
            }
            CheckStatus::Passed => {}
            _ if !unfinished => {}
            CheckStatus::Canceled => self.steps[last].status = CheckStatus::Canceled,
            _ => self.steps[last].status = CheckStatus::Running,
        }
        if self.sections[0].is_empty() {
            let whole = self.cut || last == 0;
            self.steps[0].name = if whole { "Log" } else { "Runner" }.to_owned();
        }
        for step in &mut self.steps {
            step.keep_last();
        }
        self.steps
    }

    fn last(&mut self) -> &mut Step {
        self.steps.last_mut().expect("a section has a step")
    }
}

/// A marker's time as `Step` keeps times.
fn iso(unix: &str) -> String {
    unix.parse().map(pr::iso).unwrap_or_default()
}

fn log_line(text: &str, kind: LineKind) -> LogLine {
    LogLine {
        text: text.to_owned(),
        kind,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{client, mock};
    use super::*;

    const AT: &str = "2026-12-24T06:44:00.840262Z";

    fn start(time: u64, name: &str, title: &str) -> String {
        format!("section_start:{time}:{name}\r\x1b[0K\x1b[0K\x1b[36;1m{title}\x1b[0;m\n")
    }

    fn end(time: u64, name: &str) -> String {
        format!("section_end:{time}:{name}\r\x1b[0K\n")
    }

    /// Each step as `name: line | > group(lines) | …`.
    fn shown(steps: &[Step]) -> Vec<String> {
        let line = |line: &LogLine| plain(&line.text);
        steps
            .iter()
            .map(|step| {
                let items: Vec<String> = step
                    .items
                    .iter()
                    .map(|item| match item {
                        LogItem::Line(l) => line(l),
                        LogItem::Group { title, lines } => {
                            let lines: Vec<_> = lines.iter().map(line).collect();
                            format!("> {title}({})", lines.join(", "))
                        }
                    })
                    .collect();
                format!("{}: {}", step.name, items.join(" | "))
            })
            .collect()
    }

    fn job() -> String {
        [
            "Running with gitlab-runner\n".to_owned(),
            start(100, "get_sources", "Getting source"),
            "Fetching\n".into(),
            end(104, "get_sources"),
            start(104, "step_script", "Executing the script"),
            "$ make\n".into(),
            start(105, "mine", "My tests"),
            "ok 1\n".into(),
            start(106, "deeper", "Deeper"),
            "ok 2\n".into(),
            end(107, "deeper"),
            end(107, "mine"),
            "done\n".into(),
            end(110, "step_script"),
            start(110, "upload_artifacts_on_failure", "Uploading"),
            "sent\n".into(),
            end(111, "upload_artifacts_on_failure"),
            "\x1b[31;1mERROR: Job failed: exit code 1\x1b[0;m\n".into(),
        ]
        .concat()
    }

    #[test]
    fn sections_become_steps_and_the_failure_goes_to_the_script() {
        let steps = steps(&job(), false, CheckStatus::Failed);
        assert_eq!(
            shown(&steps),
            [
                "Runner: Running with gitlab-runner",
                "Getting source: Fetching",
                "Executing the script: $ make | > My tests(ok 1, Deeper, ok 2) | done | Job failed: exit code 1",
                "Uploading: sent",
            ]
        );
        let failed: Vec<_> = steps
            .iter()
            .map(|s| s.status == CheckStatus::Failed)
            .collect();
        assert_eq!(failed, [false, false, true, false]);
        assert_eq!(steps[1].started, "1970-01-01T00:01:40Z");
        assert_eq!(steps[1].completed, "1970-01-01T00:01:44Z");
        let Some(LogItem::Line(last)) = steps[2].items.last() else {
            panic!("no line")
        };
        assert_eq!(last.kind, LineKind::Error);
    }

    #[test]
    fn a_job_that_fails_before_its_script_failed_in_the_last_step_before_the_cleanup() {
        let log = [
            start(1, "get_sources", "Getting source"),
            end(2, "get_sources"),
            start(2, "cleanup_file_variables", "Cleaning up"),
            end(3, "cleanup_file_variables"),
            "ERROR: Job failed: no such host\n".into(),
        ]
        .concat();
        let steps = steps(&log, false, CheckStatus::AllowedFailure);
        assert_eq!(steps[0].status, CheckStatus::Failed);
        assert_eq!(shown(&steps)[0], "Getting source: Job failed: no such host");
    }

    #[test]
    fn stamps_go_and_a_plus_joins_only_its_own_stream() {
        let log = format!(
            "{AT} 00O section_start:1:get_sources\r\x1b[0K\n\
             {AT} 00O+\x1b[36;1mGetting source\x1b[0;m\n\
             {AT} 01O 50%\n{AT} 01O+ done\n{AT} 01E oops\n{AT} 01O+more\n{AT} 01O\n"
        );
        let steps = steps(&log, false, CheckStatus::Running);
        assert_eq!(shown(&steps), ["Getting source: 50% done | oops | more"]);
        assert_eq!(steps[0].status, CheckStatus::Running);
    }

    #[test]
    fn the_wrapper_is_no_step_and_a_command_is_no_title() {
        let log = [
            start(1, "concrete", "Executing \"concrete\" stage"),
            start(2, "step_script", "$ make"),
            end(3, "step_script"),
            end(3, "concrete"),
        ]
        .concat();
        assert_eq!(
            shown(&steps(&log, false, CheckStatus::Passed)),
            [
                "Runner: Executing \"concrete\" stage",
                "step_script: $ make"
            ]
        );
    }

    #[test]
    fn a_cut_log_drops_its_broken_line_and_names_what_it_started_in() {
        let whole = job();
        let cut = &whole[whole.find("k 1\n").unwrap()..];
        let steps = steps(cut, true, CheckStatus::Failed);
        assert_eq!(
            shown(&steps)[0],
            "step_script: > Deeper(ok 2) | done | Job failed: exit code 1"
        );
        assert_eq!(steps[0].status, CheckStatus::Failed);
        assert_eq!(steps.len(), 2);
    }

    #[test]
    fn a_log_without_sections_is_one_step() {
        let log = "building\n10%\r50%\r100%\r\x1b[0K\nWARNING: slow\n";
        let read = steps(log, false, CheckStatus::Passed);
        assert_eq!(shown(&read), ["Log: building | 100% | slow"]);
        let LogItem::Line(warned) = &read[0].items[2] else {
            panic!("no line")
        };
        assert_eq!(warned.kind, LineKind::Warning);
        assert!(steps("", false, CheckStatus::Passed).is_empty());
        assert_eq!(
            steps("a\n", false, CheckStatus::Canceled)[0].status,
            CheckStatus::Canceled
        );
    }

    #[test]
    fn markers_that_do_not_pair_up_or_make_sense_do_no_harm() {
        for log in [
            "section_end:5:nothing\r\x1b[0K\nhi\n",
            "section_start:99999999999:a\r\nsection_start:1:a\r\nsection_end:2:a\r\nhi\n",
            "section_start:123456789012345678901:a\r\nhi\n",
            "echo section_start:`date`:x\nhi\n",
        ] {
            for cut in [false, true] {
                let read = steps(&format!("first\n{log}"), cut, CheckStatus::Failed);
                assert!(shown(&read).join(" ").contains("hi"), "{log:?}");
            }
        }
    }

    #[test]
    fn a_log_is_read_from_the_jobs_own_project() {
        let (base, thread) = mock(vec![(
            "206 Partial Content\r\nContent-Range: bytes 5-20/21",
            "cut line\nthe end\n".into(),
        )]);
        let client = client(base, Some("fixture-token"));
        let log = read_with(&client, "fork/app", 7, CheckStatus::Running).unwrap();
        assert!(log.cut && !log.done);
        assert_eq!(shown(&log.steps), ["Log: the end"]);
        let request = thread.join().unwrap().remove(0);
        assert!(request.starts_with("GET /api/v4/projects/fork%2Fapp/jobs/7/trace "));
    }

    #[test]
    fn each_failure_says_what_to_do_next() {
        let said = |status: &'static str| {
            let (base, thread) = mock(vec![(status, String::new())]);
            let client = client(base, Some("fixture-token"));
            let failed = read_with(&client, "group/app", 7, CheckStatus::Failed);
            thread.join().unwrap();
            failed.err().unwrap().to_string()
        };
        assert!(said("403 Forbidden").contains("debug logging"));
        assert!(said("404 Not Found").contains("has no log, or you can't see it"));
        assert!(said("500 Oops").contains("HTTP 500"));
        let signed_out = client("http://127.0.0.1:1".into(), None);
        let failed = read_with(&signed_out, "group/app", 7, CheckStatus::Failed);
        let words = failed.err().unwrap().to_string();
        assert!(words.starts_with("GitLab gives job logs only to people who are signed in."));
        assert!(words.contains("GITLAB_TOKEN"));
        // Only what a later read would say again ends the reading.
        assert!(LogFailed::Missing.lasts() && LogFailed::Forbidden.lasts());
        assert!(!LogFailed::SignedOut(String::new()).lasts());
        let throttled = |wait| LogFailed::from(&signed_out, FileFailed::Throttled(wait));
        let wait = Some(Duration::from_secs(90));
        for (failed, mends, wait, words) in [
            (
                throttled(wait),
                true,
                wait,
                "GitLab at gitlab.example.com got too many requests. It asks leaf to wait 1m 30s.",
            ),
            (
                throttled(None),
                false,
                None,
                "GitLab at gitlab.example.com got too many requests.",
            ),
            (
                LogFailed::from(&signed_out, FileFailed::Refused(502)),
                true,
                None,
                "GitLab at gitlab.example.com returned HTTP 502.",
            ),
        ] {
            assert_eq!((failed.may_mend(), failed.wait()), (mends, wait), "{words}");
            assert_eq!(failed.to_string(), words);
        }
    }

    #[test]
    fn a_job_the_list_no_longer_has_is_asked_how_it_is() {
        let follow = |answers: Vec<(&'static str, String)>| {
            let (base, thread) = mock(answers);
            let read = follow_with(&client(base, Some("fixture-token")), "group/app", 7);
            (read, thread.join().unwrap())
        };
        let job = |status: &str, allowed: bool| {
            let job = serde_json::json!({
                "status": status, "allow_failure": allowed, "finished_at": "2026-12-24T07:44:00.840+01:00",
            });
            ("200 OK", job.to_string())
        };
        let trace = || ("200 OK", "one\n".to_owned());
        let (log, asked) = follow(vec![job("running", false), trace()]);
        let log = log.ok().unwrap();
        assert!(!log.done && log.ended.is_none());
        assert!(asked[0].starts_with("GET /api/v4/projects/group%2Fapp/jobs/7 "));
        assert!(asked[1].starts_with("GET /api/v4/projects/group%2Fapp/jobs/7/trace "));
        for (status, allowed, ended) in [
            ("success", false, CheckStatus::Passed),
            ("canceled", false, CheckStatus::Canceled),
            ("failed", false, CheckStatus::Failed),
            ("failed", true, CheckStatus::AllowedFailure),
        ] {
            let log = follow(vec![job(status, allowed), trace()]).0.ok().unwrap();
            assert!(log.settled());
            let at = "2026-12-24T06:44:00Z".to_owned();
            assert_eq!(log.ended, Some((ended, at)));
        }
        // Its log can be gone by then, and how it ended is still known.
        let (failed, _) = follow(vec![
            job("success", false),
            ("404 Not Found", String::new()),
        ]);
        let failed = failed.err().unwrap();
        assert!(matches!(failed.why, LogFailed::Missing) && failed.last);
        assert_eq!(failed.ended.unwrap().0, CheckStatus::Passed);
        let (failed, _) = follow(vec![("500 Oops", String::new())]);
        let failed = failed.err().unwrap();
        assert!(failed.ended.is_none() && !failed.last);
        // One that still runs can get a log yet, but one that's gone can't.
        for (answers, last) in [
            (
                vec![job("running", false), ("404 Not Found", String::new())],
                false,
            ),
            (vec![("404 Not Found", String::new())], true),
        ] {
            assert_eq!(follow(answers).0.err().unwrap().last, last);
        }
    }

    #[test]
    fn a_cut_log_keeps_the_scripts_lines_out_of_the_section_before_them() {
        let running = [
            "broken\nbuild a\n".to_owned(),
            start(1, "mine", "Mine"),
            "in mine\n".into(),
            end(2, "mine"),
            "FAIL important\n".into(),
        ]
        .concat();
        // Its script hasn't ended, so all of it is one step that runs.
        let read = steps(&running, true, CheckStatus::Running);
        assert_eq!(
            shown(&read),
            ["Log: build a | > Mine(in mine) | FAIL important"]
        );
        assert_eq!(read[0].status, CheckStatus::Running);
        let ended = [
            running,
            end(3, "step_script"),
            start(3, "upload_artifacts_on_failure", "Uploading"),
            end(4, "upload_artifacts_on_failure"),
            "ERROR: Job failed: exit code 1\n".into(),
        ]
        .concat();
        let read = steps(&ended, true, CheckStatus::Failed);
        assert_eq!(
            shown(&read),
            [
                "step_script: build a | > Mine(in mine) | FAIL important | Job failed: exit code 1",
                "Uploading: ",
            ]
        );
    }

    #[test]
    fn the_end_of_one_very_long_line_is_shown() {
        let read = steps("40%\r50%\r60%", true, CheckStatus::Passed);
        assert_eq!(shown(&read), ["Log: 60%"]);
    }
}
