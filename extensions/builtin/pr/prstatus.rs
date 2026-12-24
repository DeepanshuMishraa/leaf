//! The program status record (OSC 7501) `leaf pr` keeps for the pull request
//! it shows, so Rex's tab header and session picker say whether its checks
//! are running or failed and whether it's ready to merge.
//!
//! The record's id is `leaf/pr`. `prview` works out a [`Report`] from each
//! detail it reads, sends it when it changes, and clears it when no open
//! pull request is on screen or leaf quits.

use crate::github::Forge;
use crate::gitlab::pipeline::{Head, Jobs, Pipeline};
use crate::pr::{CheckStatus, Detail, Kind, Mergeability, State};

/// The record's id, beside `leaf/reader` and `leaf/diff`.
const RECORD: &str = "leaf/pr";

/// What the protocol's `state` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Working => "working",
            Phase::Done => "done",
            Phase::Blocked => "blocked",
            Phase::Error => "error",
        }
    }
}

/// One record: the phase, how far the checks are, and a line saying why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub phase: Phase,
    /// Finished checks as a percentage, while some run.
    pub progress: Option<u8>,
    pub msg: String,
}

impl Report {
    /// What to report for `detail`, or `None` for an issue or a pull request
    /// that's merged or closed.
    pub fn of(detail: &Detail) -> Option<Report> {
        let statuses: Vec<CheckStatus> = detail.checks.iter().map(|c| c.status).collect();
        if let Head::Found(pipeline) = &detail.pipeline {
            return Report::of_pipeline(
                pipeline,
                &statuses,
                detail.state,
                detail.mergeability,
                &detail.base,
            );
        }
        // leaf doesn't read Forgejo's checks, and a merge request without a
        // pipeline has none, so an empty list says nothing about them.
        let checks = if !detail.pr.loads_checks() {
            Checks::Unread(detail.pr.host.forge())
        } else {
            Checks::Read(&statuses)
        };
        Report::from_parts(
            detail.kind,
            detail.state,
            checks,
            detail.mergeability,
            &detail.base,
        )
    }

    /// What a GitLab pipeline's jobs come to. Whether it can merge is GitLab's
    /// to say, so "ready" also needs every job to have been read.
    fn of_pipeline(
        pipeline: &Pipeline,
        jobs: &[CheckStatus],
        state: State,
        mergeability: Mergeability,
        base: &str,
    ) -> Option<Report> {
        // The report only tells running from finished.
        let jobs: Vec<CheckStatus> = jobs
            .iter()
            .map(|job| {
                if job.going() {
                    CheckStatus::Running
                } else {
                    *job
                }
            })
            .collect();
        let count = |status| jobs.iter().filter(|&&job| job == status).count();
        let report = |checks| Report::from_parts(Kind::Pull, state, checks, mergeability, base);
        let said = report(Checks::Unread(Forge::GitLab))?;
        let need = |phase, msg: String| {
            Some(Report {
                phase,
                progress: None,
                msg,
            })
        };
        if count(CheckStatus::Failed) > 0 {
            return report(Checks::Read(&jobs));
        }
        if matches!(pipeline.jobs, Jobs::Read | Jobs::Partial) && pipeline.failed() {
            return need(Phase::Error, "The pipeline failed".to_owned());
        }
        if count(CheckStatus::Running) > 0 {
            return report(Checks::Read(&jobs));
        }
        match count(CheckStatus::NeedsStart) {
            0 => {}
            1 => return need(Phase::Blocked, "1 job waits to be started".to_owned()),
            n => return need(Phase::Blocked, format!("{n} jobs wait to be started")),
        }
        let read = pipeline.jobs == Jobs::Read;
        if read && pipeline.outcome().going() {
            return need(
                Phase::Working,
                format!("The pipeline is {}", pipeline.state()),
            );
        }
        let known = read && pipeline.fine() && count(CheckStatus::Canceled) == 0;
        if known && mergeability == Mergeability::Ready {
            return report(Checks::Read(&jobs));
        }
        Some(said)
    }

    /// Failed checks come first, then running ones, then whether the forge
    /// would merge it now.
    fn from_parts(
        kind: Kind,
        state: State,
        checks: Checks,
        mergeability: Mergeability,
        base: &str,
    ) -> Option<Report> {
        if kind != Kind::Pull || !state.is_open() {
            return None;
        }
        let checks = match checks {
            Checks::Read(checks) => checks,
            // The checks aren't known, so "ready" would claim too much.
            Checks::Unread(forge) => {
                let gitlab = forge == Forge::GitLab;
                let msg = match mergeability {
                    Mergeability::Ready if gitlab => crate::gitlab::CAN_MERGE.to_owned(),
                    Mergeability::Ready => "No merge conflicts reported".to_owned(),
                    Mergeability::Conflicts => format!("Conflicts with {base}"),
                    Mergeability::Behind if gitlab => format!("Behind {base}"),
                    Mergeability::Blocked if gitlab => crate::gitlab::BLOCKED.to_owned(),
                    _ => "Not known yet whether it can merge".to_owned(),
                };
                let phase = match mergeability {
                    Mergeability::Conflicts => Phase::Blocked,
                    Mergeability::Behind if gitlab => Phase::Blocked,
                    _ => Phase::Idle,
                };
                return Some(Report {
                    phase,
                    progress: None,
                    msg,
                });
            }
        };
        let count = |status| checks.iter().filter(|&&c| c == status).count();
        let (failed, running, total) = (
            count(CheckStatus::Failed),
            count(CheckStatus::Running),
            checks.len(),
        );
        let report = |phase, msg: String| Report {
            phase,
            progress: None,
            msg,
        };
        if failed > 0 {
            return Some(report(
                Phase::Error,
                format!("{failed} of {total} {} failed", checks_word(total)),
            ));
        }
        if running > 0 {
            let finished = total - running;
            return Some(Report {
                progress: u8::try_from(finished * 100 / total).ok(),
                ..report(
                    Phase::Working,
                    format!("{running} of {total} {} running", checks_word(total)),
                )
            });
        }
        let draft = state == State::Draft;
        Some(match mergeability {
            Mergeability::Ready if draft => report(Phase::Idle, "Draft, checks passed".into()),
            Mergeability::Ready => report(Phase::Done, "Ready to merge".into()),
            Mergeability::Conflicts => report(Phase::Blocked, format!("Conflicts with {base}")),
            Mergeability::Behind => report(
                Phase::Blocked,
                format!("Behind {base}; update the branch to merge"),
            ),
            Mergeability::Blocked => {
                report(Phase::Idle, "Waiting on required reviews or checks".into())
            }
            Mergeability::Unstable => report(Phase::Idle, "Some checks didn't pass".into()),
            Mergeability::Unknown if draft => report(Phase::Idle, "Draft".into()),
            Mergeability::Unknown => report(
                Phase::Idle,
                "GitHub hasn't said whether it can merge".into(),
            ),
        })
    }
}

/// The checks behind a report, when leaf reads them from the forge.
#[derive(Debug, Clone, Copy)]
enum Checks<'a> {
    Read(&'a [CheckStatus]),
    Unread(Forge),
}

impl Report {
    /// The OSC 7501 sequence for this report, labelled `title`.
    pub fn sequence(&self, title: &str) -> String {
        let title = crate::remote::encoded_text(title, 190);
        let msg = crate::remote::encoded_text(&self.msg, 2000);
        let progress = self
            .progress
            .map(|p| format!(":progress={p}"))
            .unwrap_or_default();
        format!(
            "\x1b]7501;id={RECORD}:state={}{progress}:app=leaf:title={title}:msg={msg}\x1b\\",
            self.phase.name()
        )
    }
}

fn checks_word(total: usize) -> &'static str {
    if total == 1 { "check" } else { "checks" }
}

/// Removes the record.
pub fn clearing() -> String {
    format!("\x1b]7501;id={RECORD}:state=clear\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use CheckStatus::{Failed, Passed, Running, Skipped};

    fn open(checks: &[CheckStatus], mergeability: Mergeability) -> Option<Report> {
        Report::from_parts(
            Kind::Pull,
            State::Open,
            Checks::Read(checks),
            mergeability,
            "main",
        )
    }

    #[test]
    fn a_forge_whose_checks_leaf_does_not_read_is_never_ready_to_merge() {
        let clean = Report::from_parts(
            Kind::Pull,
            State::Open,
            Checks::Unread(Forge::Forgejo),
            Mergeability::Ready,
            "main",
        );
        assert_eq!(
            clean,
            Some(Report {
                phase: Phase::Idle,
                progress: None,
                msg: "No merge conflicts reported".into(),
            })
        );
    }

    #[test]
    fn gitlab_reports_what_it_said_and_never_that_it_is_done() {
        let report = |mergeability| {
            Report::from_parts(
                Kind::Pull,
                State::Open,
                Checks::Unread(Forge::GitLab),
                mergeability,
                "main",
            )
            .map(|r| (r.phase, r.msg))
            .unwrap()
        };
        assert_eq!(
            report(Mergeability::Ready),
            (Phase::Idle, "GitLab says it can merge".into())
        );
        assert_eq!(report(Mergeability::Blocked).0, Phase::Idle);
        assert_eq!(
            report(Mergeability::Behind),
            (Phase::Blocked, "Behind main".into())
        );
        assert_eq!(
            report(Mergeability::Conflicts),
            (Phase::Blocked, "Conflicts with main".into())
        );
    }

    #[test]
    fn a_failed_check_reports_an_error_even_while_others_run() {
        let report = open(&[Passed, Failed, Running], Mergeability::Blocked);
        assert_eq!(
            report,
            Some(Report {
                phase: Phase::Error,
                progress: None,
                msg: "1 of 3 checks failed".into(),
            })
        );
    }

    #[test]
    fn running_checks_report_working_with_the_share_finished() {
        let report = open(&[Passed, Skipped, Running, Running], Mergeability::Unknown);
        assert_eq!(
            report,
            Some(Report {
                phase: Phase::Working,
                progress: Some(50),
                msg: "2 of 4 checks running".into(),
            })
        );
    }

    #[test]
    fn a_clean_pull_request_is_done_and_ready_to_merge() {
        let report = open(&[Passed], Mergeability::Ready).map(|r| (r.phase, r.msg));
        assert_eq!(report, Some((Phase::Done, "Ready to merge".into())));
    }

    #[test]
    fn a_ready_draft_is_idle_since_it_cannot_be_merged() {
        let report = Report::from_parts(
            Kind::Pull,
            State::Draft,
            Checks::Read(&[Passed]),
            Mergeability::Ready,
            "main",
        );
        assert_eq!(report.map(|r| r.phase), Some(Phase::Idle));
    }

    #[test]
    fn conflicts_and_a_stale_branch_block_on_the_person() {
        let conflicts = open(&[], Mergeability::Conflicts).map(|r| (r.phase, r.msg));
        assert_eq!(
            conflicts,
            Some((Phase::Blocked, "Conflicts with main".into()))
        );
        let behind = open(&[], Mergeability::Behind).map(|r| r.phase);
        assert_eq!(behind, Some(Phase::Blocked));
    }

    #[test]
    fn merged_pull_requests_and_issues_report_nothing() {
        let merged = Report::from_parts(
            Kind::Pull,
            State::Merged,
            Checks::Read(&[]),
            Mergeability::Ready,
            "main",
        );
        let issue = Report::from_parts(
            Kind::Issue,
            State::Open,
            Checks::Unread(Forge::Forgejo),
            Mergeability::Unknown,
            "",
        );
        assert_eq!((merged, issue), (None, None));
    }

    #[test]
    fn the_sequence_carries_the_record_state_progress_and_app() {
        let report = open(&[Passed, Running], Mergeability::Unknown).expect("an open pull request");
        // "#7 t" and "1 of 2 checks running" in base64.
        assert_eq!(
            report.sequence("#7 t"),
            "\x1b]7501;id=leaf/pr:state=working:progress=50:app=leaf:title=IzcgdA==:msg=MSBvZiAyIGNoZWNrcyBydW5uaW5n\x1b\\"
        );
        assert_eq!(clearing(), "\x1b]7501;id=leaf/pr:state=clear\x1b\\");
    }

    #[test]
    fn gitlab_jobs_report_like_checks_and_are_ready_only_when_all_are_known() {
        use CheckStatus::{AllowedFailure, Canceled, NeedsStart, Queued};
        let report = |jobs: Jobs, status: &str, checks: &[CheckStatus], can: Mergeability| {
            let pipeline = Pipeline {
                project: "group/app".into(),
                id: 901,
                status: status.into(),
                updated: String::new(),
                event: String::new(),
                why: String::new(),
                jobs,
                read_at: None,
            };
            Report::of_pipeline(&pipeline, checks, State::Open, can, "main")
                .map(|r| (r.phase, r.progress, r.msg))
                .unwrap()
        };
        let ready = Mergeability::Ready;
        assert_eq!(
            report(Jobs::Read, "FAILED", &[Passed, Failed], ready),
            (Phase::Error, None, "1 of 2 checks failed".into())
        );
        assert_eq!(
            report(
                Jobs::Read,
                "RUNNING",
                &[Passed, Queued, Running, Passed],
                ready
            ),
            (Phase::Working, Some(50), "2 of 4 checks running".into())
        );
        assert_eq!(
            report(Jobs::Read, "MANUAL", &[Passed, NeedsStart], ready),
            (Phase::Blocked, None, "1 job waits to be started".into())
        );
        assert_eq!(
            report(Jobs::Read, "SUCCESS", &[Passed, AllowedFailure], ready),
            (Phase::Done, None, "Ready to merge".into())
        );
        // A failure in a job leaf didn't read, or in none.
        for jobs in [Jobs::Read, Jobs::Partial] {
            assert_eq!(
                report(jobs, "FAILED", &[], ready),
                (Phase::Error, None, "The pipeline failed".into())
            );
        }
        // Not everything is known to have passed.
        let said = (Phase::Idle, None, crate::gitlab::CAN_MERGE.to_owned());
        assert_eq!(report(Jobs::Partial, "SUCCESS", &[Passed], ready), said);
        assert_eq!(
            report(Jobs::Read, "CANCELED", &[Passed, Canceled], ready),
            said
        );
        assert_eq!(report(Jobs::Loading, "FAILED", &[], ready), said);
        // The pipeline started again, and its jobs haven't been read since.
        for (status, msg) in [
            ("RUNNING", "The pipeline is running"),
            ("CREATED", "The pipeline is waiting"),
        ] {
            assert_eq!(
                report(Jobs::Read, status, &[Passed], ready),
                (Phase::Working, None, msg.into())
            );
        }
        assert_eq!(report(Jobs::Read, "CANCELED", &[Passed], ready), said);
        assert_eq!(
            report(Jobs::Failed("no".into()), "SUCCESS", &[], ready),
            said
        );
        assert_eq!(
            report(Jobs::Read, "SUCCESS", &[Passed], Mergeability::Blocked).2,
            crate::gitlab::BLOCKED
        );
    }
}
