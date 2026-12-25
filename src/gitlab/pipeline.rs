//! A merge request's pipeline and its jobs, as the checks `prview` lists.
//! `gitlab` reads which pipeline it is with the merge request. The jobs are
//! read on their own, because a large pipeline takes several requests.

use std::collections::{HashSet, VecDeque};

use serde_json::{Value, json};

use super::{Client, GitLabFailed, following, nodes};
use crate::pr::{self, Check, CheckStatus};

pub(crate) const NO_PIPELINE: &str =
    "GitLab shows no pipeline for this merge request's newest commit.";

/// The pipeline GitLab shows for a page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Head {
    /// The page isn't a merge request on GitLab.
    #[default]
    NotGitLab,
    /// GitLab shows none, and what to say about it.
    Missing(String),
    Found(Pipeline),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pipeline {
    /// Its own project: a fork's pipeline is in the fork.
    pub(crate) project: String,
    pub(crate) id: u64,
    /// GitLab's own word, such as `SUCCESS`.
    pub(crate) status: String,
    pub(crate) updated: String,
    /// What kind of merge request pipeline it is; empty for a branch's.
    pub(crate) event: String,
    /// Why it has no jobs, in GitLab's words.
    pub(crate) why: String,
    pub(crate) jobs: Jobs,
    /// The status and time of update that the jobs were read at.
    pub(crate) read_at: Option<(String, String)>,
}

/// How much of a pipeline's jobs leaf has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Jobs {
    Loading,
    Read,
    /// Some couldn't be read, or there are more than leaf reads.
    Partial,
    Failed(String),
}

impl Pipeline {
    pub(crate) fn failed(&self) -> bool {
        self.status == "FAILED"
    }

    /// Whether the pipeline changed since its jobs were read.
    pub(crate) fn stale(&self) -> bool {
        self.read_at
            .as_ref()
            .is_none_or(|(status, updated)| (status, updated) != (&self.status, &self.updated))
    }

    pub(crate) fn heading(&self) -> String {
        let kind = match self.event.as_str() {
            "MERGED_RESULT" => "merged results",
            "MERGE_TRAIN" => "merge train",
            "DETACHED" => "merge request",
            _ => "branch",
        };
        format!("Pipeline {} · {kind} · {}", self.id, self.state())
    }

    /// Its status as leaf words it.
    pub(crate) fn state(&self) -> String {
        match self.status.as_str() {
            "SUCCESS" => "passed".to_owned(),
            "MANUAL" => "waiting to be started".to_owned(),
            "CREATED"
            | "WAITING_FOR_RESOURCE"
            | "PREPARING"
            | "WAITING_FOR_CALLBACK"
            | "PENDING"
            | "SCHEDULED" => "waiting".to_owned(),
            other => other.to_lowercase().replace('_', " "),
        }
    }

    /// Its status as a check's. It can be newer than the jobs shown, as when
    /// someone runs one again.
    pub(crate) fn outcome(&self) -> CheckStatus {
        match self.status.as_str() {
            "SUCCESS" => CheckStatus::Passed,
            "FAILED" => CheckStatus::Failed,
            "RUNNING" | "CANCELING" => CheckStatus::Running,
            "MANUAL" => CheckStatus::NeedsStart,
            "CANCELED" => CheckStatus::Canceled,
            "SKIPPED" => CheckStatus::Skipped,
            _ => CheckStatus::Queued,
        }
    }

    /// Whether GitLab says that nothing in it holds a merge back.
    pub(crate) fn fine(&self) -> bool {
        matches!(self.outcome(), CheckStatus::Passed | CheckStatus::Skipped)
    }
}

/// The number that ends a GitLab ID such as `gid://gitlab/Ci::Build/12`.
fn number(id: &Value) -> Option<u64> {
    id.as_str()?.rsplit('/').next()?.parse().ok()
}

/// The merge request's pipeline, before its jobs are read.
pub(super) fn head(page: &Value) -> Option<Pipeline> {
    let node = &page["headPipeline"];
    Some(Pipeline {
        project: node["project"]["fullPath"].as_str()?.to_owned(),
        id: number(&node["id"])?,
        status: pr::text(node, "status"),
        updated: pr::text(node, "updatedAt"),
        event: pr::text(node, "mergeRequestEventType"),
        why: String::new(),
        jobs: Jobs::Loading,
        read_at: None,
    })
}

/// How many requests one read of the jobs makes, over all the pipelines.
const MAX_REQUESTS: usize = 20;

const JOBS: &str = "query($project: ID!, $id: CiPipelineID!, $after: String) { currentUser { username } project(fullPath: $project) { pipeline(id: $id) { status updatedAt failureReason yamlErrorMessages stages(first: 100) { nodes { name } } jobs(first: 100, retried: false, after: $after) { pageInfo { hasNextPage endCursor } nodes { id name kind status allowFailure startedAt finishedAt webPath stage { name } detailedStatus { label detailsPath } downstreamPipeline { id child path project { fullPath } } } } } } }";

/// A pipeline's jobs, and the pipeline as it was when they were read.
#[derive(Debug)]
pub(crate) struct PipelineJobs {
    pub(crate) status: String,
    pub(crate) updated: String,
    pub(crate) why: String,
    pub(crate) checks: Vec<Check>,
    pub(crate) partial: bool,
    /// Why a request failed, when that is what left the list partial.
    pub(crate) lost: Option<String>,
}

/// A pipeline still to read.
struct Wanted {
    project: String,
    id: u64,
    /// The jobs that led to it, ahead of its stages' names.
    path: String,
    /// Whether one of those jobs may fail, so that this whole pipeline may.
    may_fail: bool,
    /// Where the job that started it is in the list.
    trigger: Option<usize>,
}

pub(crate) fn jobs(host: &str, pipeline: &Pipeline) -> Result<PipelineJobs, GitLabFailed> {
    jobs_with(&Client::new(host), pipeline)
}

/// Reads the pipeline's jobs, then those of the child pipelines they started.
fn jobs_with(client: &Client, root: &Pipeline) -> Result<PipelineJobs, GitLabFailed> {
    let mut read = PipelineJobs {
        status: root.status.clone(),
        updated: root.updated.clone(),
        why: String::new(),
        checks: Vec::new(),
        partial: false,
        lost: None,
    };
    let mut wanted = VecDeque::from([Wanted {
        project: root.project.clone(),
        id: root.id,
        path: String::new(),
        may_fail: false,
        trigger: None,
    }]);
    let mut requests = 0;
    // Triggers whose own row the jobs they led to replace.
    let mut replaced = HashSet::new();
    while let Some(next) = wanted.pop_front() {
        let id = format!("gid://gitlab/Ci::Pipeline/{}", next.id);
        let mut stages: Vec<String> = Vec::new();
        let mut found: Vec<Value> = Vec::new();
        let mut after: Option<String> = None;
        let from = read.checks.len();
        // Whether every page of it was read.
        let whole = loop {
            if requests == MAX_REQUESTS {
                break false;
            }
            requests += 1;
            let mut variables = vec![("project", next.project.as_str()), ("id", id.as_str())];
            variables.extend(after.as_deref().map(|after| ("after", after)));
            // Without the first page there is nothing to show. After it, what
            // was read is still useful.
            let first = next.trigger.is_none() && after.is_none();
            let answer = match client.ask(JOBS, &variables) {
                Ok(answer) => answer,
                Err(failed) if first => return Err(failed),
                Err(failed) => {
                    read.lost = Some(failed.to_string());
                    break false;
                }
            };
            let page = &answer.data["project"]["pipeline"];
            if !page.is_object() {
                if first {
                    return Err(client.missing(format!("Pipeline {}", next.id), &answer));
                }
                break false;
            }
            if first {
                read.status = pr::text(page, "status");
                read.updated = pr::text(page, "updatedAt");
                read.why = ["yamlErrorMessages", "failureReason"]
                    .map(|key| pr::text(page, key))
                    .into_iter()
                    .find(|why| !why.is_empty())
                    .unwrap_or_default();
            }
            stages = nodes(&page["stages"])
                .map(|s| pr::text(s, "name"))
                .collect();
            found.extend(nodes(&page["jobs"]).cloned());
            let following = following(&page["jobs"]);
            after = following.cursor;
            if after.is_none() {
                break !following.more;
            }
        };
        // GitLab lists the newest job first. The view lists stages in turn.
        found.sort_by_key(|node| {
            let stage = node["stage"]["name"].as_str();
            stages
                .iter()
                .position(|name| Some(name.as_str()) == stage)
                .unwrap_or(usize::MAX)
        });
        for node in &found {
            let child = &node["downstreamPipeline"];
            if child["child"] == true
                && let (Some(id), Some(project)) =
                    (number(&child["id"]), child["project"]["fullPath"].as_str())
            {
                wanted.push_back(Wanted {
                    project: project.to_owned(),
                    id,
                    path: format!("{}{} › ", next.path, pr::text(node, "name")),
                    may_fail: next.may_fail || node["allowFailure"] == true,
                    trigger: Some(read.checks.len()),
                });
            }
            read.checks.push(check(&client.host, &next, node));
        }
        read.partial |= !whole;
        // A failure in a job that wasn't read shows only on the trigger.
        let listed = &read.checks[from..];
        if !listed.is_empty() && (whole || listed.iter().any(|c| c.status == CheckStatus::Failed)) {
            replaced.extend(next.trigger);
        }
    }
    let mut at = 0;
    read.checks.retain(|_| {
        at += 1;
        !replaced.contains(&(at - 1))
    });
    Ok(read)
}

fn check(host: &str, pipeline: &Wanted, node: &Value) -> Check {
    let (status, note) = state(node, pipeline.may_fail);
    let external = node["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("gid://gitlab/GenericCommitStatus/"));
    let trigger = node["kind"] == "BRIDGE";
    let page = |path: &Value| {
        path.as_str()
            .filter(|path| path.starts_with('/') && !path.starts_with("//"))
            .map(|path| format!("https://{host}{path}"))
    };
    let url = if external {
        // Whoever posted the status chose this link.
        node["detailedStatus"]["detailsPath"]
            .as_str()
            .filter(|link| link.starts_with("https://") || link.starts_with("http://"))
            .map(str::to_owned)
    } else if trigger {
        page(&node["downstreamPipeline"]["path"])
    } else {
        page(&node["webPath"])
    };
    Check {
        name: pr::text(node, "name"),
        workflow: format!("{}{}", pipeline.path, pr::text(&node["stage"], "name")),
        status,
        url,
        started: pr::utc(&pr::text(node, "startedAt")),
        completed: pr::utc(&pr::text(node, "finishedAt")),
        run_id: Some(pipeline.id),
        // Neither has a log on GitLab.
        job_id: number(&node["id"]).filter(|_| !external && !trigger),
        project: Some(pipeline.project.clone()),
        note,
        may_fail: pipeline.may_fail,
    }
}

/// How the job is that GitLab's REST API describes, which writes the same
/// states in lowercase, and when it ended if it did.
pub(super) fn rest_state(job: &Value) -> (CheckStatus, Option<String>) {
    let node = json!({
        "status": pr::text(job, "status").to_uppercase(),
        "allowFailure": job["allow_failure"],
    });
    let status = state(&node, false).0;
    let ended = (!status.going()).then(|| pr::utc(&pr::text(job, "finished_at")));
    (status, ended)
}

/// A job's state, and what to say about it in place of a time.
/// `may_fail` is whether the pipeline it's in may fail as a whole.
fn state(node: &Value, may_fail: bool) -> (CheckStatus, String) {
    let allowed = node["allowFailure"] == true;
    let status = match pr::text(node, "status").as_str() {
        "SUCCESS" => CheckStatus::Passed,
        "FAILED" if allowed || may_fail => CheckStatus::AllowedFailure,
        "FAILED" => CheckStatus::Failed,
        "RUNNING" | "CANCELING" => CheckStatus::Running,
        "MANUAL" if allowed => CheckStatus::Manual,
        "MANUAL" => return (CheckStatus::NeedsStart, "waiting to be started".to_owned()),
        "CANCELED" => CheckStatus::Canceled,
        "SKIPPED" => CheckStatus::Skipped,
        "CREATED"
        | "WAITING_FOR_RESOURCE"
        | "PREPARING"
        | "WAITING_FOR_CALLBACK"
        | "PENDING"
        | "SCHEDULED" => CheckStatus::Queued,
        // Newer than leaf. It counts as unfinished, so nothing says it passed.
        _ => {
            return (
                CheckStatus::Queued,
                pr::text(&node["detailedStatus"], "label"),
            );
        }
    };
    (status, String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitlab::tests::{client, mock};
    use crate::pr::{Check, CheckStatus};

    fn pipeline(event: &str, status: &str) -> Pipeline {
        Pipeline {
            project: "group/app".into(),
            id: 901,
            status: status.into(),
            updated: "2026-12-02T08:00:00Z".into(),
            event: event.into(),
            why: String::new(),
            jobs: Jobs::Loading,
            read_at: None,
        }
    }

    #[test]
    fn a_pipelines_heading_names_its_kind_and_state() {
        for (event, status, heading) in [
            (
                "MERGED_RESULT",
                "FAILED",
                "Pipeline 901 · merged results · failed",
            ),
            (
                "DETACHED",
                "SUCCESS",
                "Pipeline 901 · merge request · passed",
            ),
            (
                "MERGE_TRAIN",
                "RUNNING",
                "Pipeline 901 · merge train · running",
            ),
            (
                "",
                "MANUAL",
                "Pipeline 901 · branch · waiting to be started",
            ),
            (
                "",
                "WAITING_FOR_RESOURCE",
                "Pipeline 901 · branch · waiting",
            ),
            ("", "SOMETHING_NEW", "Pipeline 901 · branch · something new"),
        ] {
            assert_eq!(pipeline(event, status).heading(), heading);
        }
    }

    #[test]
    fn jobs_are_stale_until_read_at_the_pipelines_state() {
        let mut p = pipeline("", "SUCCESS");
        assert!(p.stale());
        p.read_at = Some((p.status.clone(), p.updated.clone()));
        assert!(!p.stale());
        p.updated = "2026-12-02T09:00:00Z".into();
        assert!(p.stale());
    }

    fn job(id: u64, name: &str, stage: &str, status: &str) -> Value {
        json!({
            "id": format!("gid://gitlab/Ci::Build/{id}"), "name": name, "kind": "BUILD",
            "status": status, "allowFailure": false,
            "startedAt": "2026-12-02T08:00:00Z", "finishedAt": "2026-12-02T08:01:00Z",
            "webPath": format!("/group/app/-/jobs/{id}"), "stage": {"name": stage},
            "detailedStatus": {"label": "GitLab's label", "detailsPath": null},
            "downstreamPipeline": null
        })
    }

    /// A job that started pipeline `child` in `project`.
    fn trigger(id: u64, name: &str, status: &str, child: u64, own: bool, project: &str) -> Value {
        let mut node = job(id, name, "test", status);
        node["id"] = json!(format!("gid://gitlab/Ci::Bridge/{id}"));
        node["kind"] = json!("BRIDGE");
        node["webPath"] = Value::Null;
        node["downstreamPipeline"] = json!({
            "id": format!("gid://gitlab/Ci::Pipeline/{child}"), "child": own,
            "path": format!("/{project}/-/pipelines/{child}"), "project": {"fullPath": project}
        });
        node
    }

    fn answer(stages: &[&str], jobs: Vec<Value>, next: Option<&str>) -> (&'static str, String) {
        let stages: Vec<Value> = stages.iter().map(|name| json!({"name": name})).collect();
        let body = json!({"data": {"currentUser": null, "project": {"pipeline": {
            "status": "FAILED", "updatedAt": "2026-12-02T08:05:00Z",
            "failureReason": null, "yamlErrorMessages": null,
            "stages": {"nodes": stages},
            "jobs": {"pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}, "nodes": jobs}
        }}}});
        ("200 OK", body.to_string())
    }

    fn read(answers: Vec<(&'static str, String)>) -> (PipelineJobs, Vec<String>) {
        let (base, server) = mock(answers);
        let read = jobs_with(&client(base, None), &pipeline("", "RUNNING")).unwrap();
        (read, server.join().unwrap())
    }

    fn rows(checks: &[Check]) -> Vec<(String, CheckStatus)> {
        checks.iter().map(|c| (c.label(), c.status)).collect()
    }

    #[test]
    fn every_page_of_jobs_is_read_in_the_order_of_the_stages() {
        let (read, requests) = read(vec![
            answer(
                &["build", "test"],
                vec![job(3, "unit", "test", "SUCCESS")],
                Some("CURSOR"),
            ),
            answer(
                &["build", "test"],
                vec![job(1, "compile", "build", "SUCCESS")],
                None,
            ),
        ]);
        assert_eq!(
            rows(&read.checks),
            [
                ("build / compile".into(), CheckStatus::Passed),
                ("test / unit".into(), CheckStatus::Passed)
            ]
        );
        assert!(!read.partial);
        assert_eq!(
            (read.status.as_str(), read.updated.as_str()),
            ("FAILED", "2026-12-02T08:05:00Z")
        );
        assert!(requests[1].contains(r#""after":"CURSOR""#));
        let unit = &read.checks[1];
        assert_eq!((unit.run_id, unit.job_id), (Some(901), Some(3)));
        assert_eq!(unit.project.as_deref(), Some("group/app"));
        assert_eq!(
            unit.url.as_deref(),
            Some("https://gitlab.example.com/group/app/-/jobs/3")
        );
        assert_eq!(unit.elapsed(0), Some(60));
    }

    #[test]
    fn each_gitlab_state_reads_as_one_of_leafs() {
        for (status, allowed, expected) in [
            ("SUCCESS", false, CheckStatus::Passed),
            ("FAILED", false, CheckStatus::Failed),
            ("FAILED", true, CheckStatus::AllowedFailure),
            ("RUNNING", false, CheckStatus::Running),
            ("CANCELING", false, CheckStatus::Running),
            ("MANUAL", false, CheckStatus::NeedsStart),
            ("MANUAL", true, CheckStatus::Manual),
            ("CANCELED", false, CheckStatus::Canceled),
            ("SKIPPED", false, CheckStatus::Skipped),
            ("CREATED", false, CheckStatus::Queued),
            ("WAITING_FOR_RESOURCE", false, CheckStatus::Queued),
            ("PREPARING", false, CheckStatus::Queued),
            ("WAITING_FOR_CALLBACK", false, CheckStatus::Queued),
            ("PENDING", false, CheckStatus::Queued),
            ("SCHEDULED", false, CheckStatus::Queued),
        ] {
            let mut node = job(1, "unit", "test", status);
            node["allowFailure"] = json!(allowed);
            assert_eq!(state(&node, false).0, expected, "{status} {allowed}");
        }
        // A state newer than leaf shows GitLab's label and never passes.
        let new = state(&job(1, "unit", "test", "SOMETHING_NEW"), false);
        assert_eq!(new, (CheckStatus::Queued, "GitLab's label".into()));
    }

    #[test]
    fn a_childs_jobs_take_the_place_of_the_job_that_started_it() {
        let (read, requests) = read(vec![
            answer(
                &["test"],
                vec![
                    trigger(1, "e2e", "FAILED", 902, true, "group/app"),
                    job(2, "unit", "test", "SUCCESS"),
                ],
                None,
            ),
            answer(
                &["test"],
                vec![trigger(3, "deep", "FAILED", 903, true, "group/app")],
                None,
            ),
            answer(&["run"], vec![job(4, "login", "run", "FAILED")], None),
        ]);
        // The parent's `test` and the child's stay apart.
        assert_eq!(
            rows(&read.checks),
            [
                ("test / unit".into(), CheckStatus::Passed),
                ("e2e › deep › run / login".into(), CheckStatus::Failed)
            ]
        );
        assert_eq!(read.checks[1].run_id, Some(903));
        assert!(requests[2].contains("gid://gitlab/Ci::Pipeline/903"));
    }

    #[test]
    fn same_named_stages_of_a_parent_and_its_child_are_two_groups() {
        let (read, _) = read(vec![
            answer(
                &["test"],
                vec![
                    trigger(1, "e2e", "SUCCESS", 902, true, "group/app"),
                    job(2, "unit", "test", "SUCCESS"),
                ],
                None,
            ),
            answer(&["test"], vec![job(3, "unit", "test", "SUCCESS")], None),
        ]);
        let groups: Vec<&str> = read.checks.iter().map(|c| c.workflow.as_str()).collect();
        assert_eq!(groups, ["test", "e2e › test"]);
    }

    #[test]
    fn a_child_that_may_fail_passes_that_on_to_its_jobs() {
        let mut node = trigger(1, "scan", "FAILED", 902, true, "group/app");
        node["allowFailure"] = json!(true);
        let (read, _) = read(vec![
            answer(&["test"], vec![node], None),
            answer(&["run"], vec![job(2, "deps", "run", "FAILED")], None),
        ]);
        assert_eq!(read.checks[0].status, CheckStatus::AllowedFailure);
        assert!(read.checks[0].may_fail);
    }

    #[test]
    fn another_projects_pipeline_stays_one_row_that_opens_it() {
        let (read, requests) = read(vec![answer(
            &["test"],
            vec![trigger(1, "deploy", "SUCCESS", 950, false, "group/deploy")],
            None,
        )]);
        assert_eq!(requests.len(), 1);
        assert_eq!(read.checks[0].job_id, None);
        assert_eq!(
            read.checks[0].url.as_deref(),
            Some("https://gitlab.example.com/group/deploy/-/pipelines/950")
        );
    }

    #[test]
    fn a_child_that_cannot_be_read_keeps_the_job_that_started_it() {
        let hidden = json!({"data": {"currentUser": null, "project": {"pipeline": null}}});
        for lost in [
            ("200 OK", hidden.to_string()),
            ("500 Internal Server Error", String::new()),
        ] {
            let (read, _) = read(vec![
                answer(
                    &["test"],
                    vec![trigger(1, "e2e", "FAILED", 902, true, "group/app")],
                    None,
                ),
                lost,
            ]);
            assert_eq!(
                rows(&read.checks),
                [("test / e2e".into(), CheckStatus::Failed)]
            );
            assert!(read.partial);
        }
    }

    #[test]
    fn a_child_read_in_part_does_not_hide_that_it_failed() {
        let first = |status: &str| {
            let (read, _) = read(vec![
                answer(
                    &["test"],
                    vec![trigger(1, "e2e", "FAILED", 902, true, "group/app")],
                    None,
                ),
                answer(&["run"], vec![job(2, "ok", "run", status)], Some("MORE")),
                ("500 Internal Server Error", String::new()),
            ]);
            rows(&read.checks)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
        };
        assert_eq!(first("SUCCESS"), ["test / e2e", "e2e › run / ok"]);
        // The failure shows in the child's own job.
        assert_eq!(first("FAILED"), ["e2e › run / ok"]);
    }

    #[test]
    fn a_later_page_that_fails_leaves_the_list_partial() {
        let (read, _) = read(vec![
            answer(
                &["test"],
                vec![job(1, "unit", "test", "SUCCESS")],
                Some("MORE"),
            ),
            ("500 Internal Server Error", String::new()),
        ]);
        assert_eq!(read.checks.len(), 1);
        assert!(read.partial);
        assert!(read.lost.is_some_and(|why| why.contains("500")));
    }

    #[test]
    fn one_read_makes_twenty_requests_at_most() {
        let pages = (0..MAX_REQUESTS as u64)
            .map(|n| {
                answer(
                    &["test"],
                    vec![job(n, &format!("j{n}"), "test", "SUCCESS")],
                    Some("MORE"),
                )
            })
            .collect();
        let (read, requests) = read(pages);
        assert_eq!((requests.len(), read.checks.len()), (20, 20));
        assert!(read.partial && read.lost.is_none());
    }

    #[test]
    fn a_pipeline_that_cannot_be_read_is_an_error() {
        let hidden = json!({"data": {"currentUser": null, "project": null}}).to_string();
        let (base, server) = mock(vec![("200 OK", hidden)]);
        let failed = jobs_with(&client(base, None), &pipeline("", "RUNNING")).unwrap_err();
        assert!(failed.to_string().contains("Pipeline 901"), "{failed}");
        server.join().unwrap();
    }

    #[test]
    fn an_external_status_opens_its_own_site_and_nothing_but_the_web() {
        let mut node = job(5, "ci/other", "external", "SUCCESS");
        node["id"] = json!("gid://gitlab/GenericCommitStatus/5");
        for (link, url) in [
            (
                json!("https://ci.example.com/5"),
                Some("https://ci.example.com/5"),
            ),
            (json!("file:///etc/passwd"), None),
            (json!("/group/app"), None),
            (Value::Null, None),
        ] {
            node["detailedStatus"]["detailsPath"] = link;
            let (read, _) = read(vec![answer(&["external"], vec![node.clone()], None)]);
            assert_eq!(read.checks[0].url.as_deref(), url);
            assert_eq!(read.checks[0].job_id, None);
        }
    }

    #[test]
    fn a_configuration_error_is_kept_in_gitlabs_words() {
        let (status, body) = answer(&[], Vec::new(), None);
        let mut body: Value = serde_json::from_str(&body).unwrap();
        body["data"]["project"]["pipeline"]["yamlErrorMessages"] = json!("jobs config is empty");
        let (read, _) = read(vec![(status, body.to_string())]);
        assert_eq!(read.why, "jobs config is empty");
    }
}
