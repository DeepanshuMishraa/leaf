//! A merge request's pipeline and its jobs, as the checks `prview` lists.
//! `gitlab` reads which pipeline it is with the merge request. The jobs are
//! read on their own, because a large pipeline takes several requests.

use serde_json::Value;

use crate::pr;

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
        let state = match self.status.as_str() {
            "SUCCESS" => "passed".to_owned(),
            "MANUAL" => "waiting to be started".to_owned(),
            "CREATED"
            | "WAITING_FOR_RESOURCE"
            | "PREPARING"
            | "WAITING_FOR_CALLBACK"
            | "PENDING"
            | "SCHEDULED" => "waiting".to_owned(),
            other => other.to_lowercase().replace('_', " "),
        };
        format!("Pipeline {} · {kind} · {state}", self.id)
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
