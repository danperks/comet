//! Cursor Origin (`origin.cursor.com`) as a change-request provider for the
//! checkout badge: a checkout whose remote is on Origin finds its branch's
//! pull request with the host's own `origin` CLI, as GitHub checkouts do with
//! `gh`.
//!
//! `--repo org/repo` comes from the already-parsed remote and the working
//! directory is the temp dir, so the query never reads the checkout's config.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use zeron_proto::{ChangeRequestState, ChangeRequestSummary};

use super::{
    ChangeRequestError, ChangeRequestProvider, CheckoutSourceContext, GITHUB_OUTPUT_LIMIT,
    GITHUB_RESULT_LIMIT, GITHUB_TIMEOUT, ProcessRequest, ProcessRunner, classify_github_failure,
    classify_run_error,
};

/// The git host Origin repositories are cloned from.
pub const ORIGIN_GIT_HOST: &str = "origin.cursor.com";

pub fn is_origin_host(host: &str) -> bool {
    host.eq_ignore_ascii_case(ORIGIN_GIT_HOST)
}

/// `origin`'s failures in `ChangeRequestError` terms. Its sign-in hint names
/// `origin auth login`, which the GitHub classifier does not know.
pub(super) fn classify_origin_failure(stderr: &[u8]) -> ChangeRequestError {
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if lower.contains("origin auth login") || lower.contains("not signed in") {
        ChangeRequestError::Authentication
    } else {
        classify_github_failure(stderr)
    }
}

/// An `origin` request with no checkout and no colour codes in its output.
pub(super) fn origin_request(args: Vec<String>) -> ProcessRequest {
    ProcessRequest {
        program: "origin".into(),
        args,
        stdin: None,
        cwd: Some(std::env::temp_dir()),
        env: vec![("NO_COLOR".into(), "1".into())],
        timeout: GITHUB_TIMEOUT,
        output_limit: GITHUB_OUTPUT_LIMIT,
    }
}

#[derive(Clone)]
pub struct OriginCli {
    runner: Arc<dyn ProcessRunner>,
}

impl OriginCli {
    pub(super) fn with_runner(runner: Arc<dyn ProcessRunner>) -> Self {
        Self { runner }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginPullRequest {
    number: u64,
    title: String,
    url: String,
    status: String,
    base_ref: String,
    head_ref: String,
    updated_at: DateTime<Utc>,
}

#[async_trait]
impl ChangeRequestProvider for OriginCli {
    fn provider(&self) -> &'static str {
        "origin"
    }

    async fn find_for_branch(
        &self,
        source: &CheckoutSourceContext,
    ) -> Result<Option<ChangeRequestSummary>, ChangeRequestError> {
        let (Some(owner), Some(repository)) = (
            source.branch.owner.as_deref(),
            source.branch.repository.as_deref(),
        ) else {
            return Err(ChangeRequestError::UnsupportedRepository);
        };
        let head = source.branch.head_branch.as_str();
        if head.is_empty() {
            return Ok(None);
        }
        let request = origin_request(vec![
            "pr".into(),
            "list".into(),
            "--repo".into(),
            format!("{owner}/{repository}"),
            "--head".into(),
            head.into(),
            "--state".into(),
            "all".into(),
            "--limit".into(),
            GITHUB_RESULT_LIMIT.into(),
            "--json".into(),
            "number,title,url,status,baseRef,headRef,updatedAt".into(),
        ]);
        let output = self.runner.run(request).await.map_err(classify_run_error)?;
        if !output.success {
            return Err(classify_origin_failure(&output.stderr));
        }
        if output.stdout_truncated {
            return Err(ChangeRequestError::Decode);
        }
        let candidates: Vec<OriginPullRequest> =
            serde_json::from_slice(&output.stdout).map_err(|_| ChangeRequestError::Decode)?;
        select(self.provider(), source, candidates)
    }
}

/// The branch's pull request: open ones first, then the most recently
/// updated. A branch that IS the default branch only claims an open PR, so a
/// long-merged one from it does not haunt every checkout of `main`.
fn select(
    provider: &str,
    source: &CheckoutSourceContext,
    candidates: Vec<OriginPullRequest>,
) -> Result<Option<ChangeRequestSummary>, ChangeRequestError> {
    let head = &source.branch.head_branch;
    let on_default_branch = source.default_branch.as_ref() == Some(head);
    let mut matching = Vec::new();
    for candidate in candidates.into_iter().filter(|pr| &pr.head_ref == head) {
        let state = match candidate.status.to_ascii_lowercase().as_str() {
            "open" | "draft" => ChangeRequestState::Open,
            "merged" => ChangeRequestState::Merged,
            "closed" => ChangeRequestState::Closed,
            _ => return Err(ChangeRequestError::Decode),
        };
        if on_default_branch && state != ChangeRequestState::Open {
            continue;
        }
        matching.push((state, candidate));
    }
    matching.sort_by(|(left_state, left), (right_state, right)| {
        let left_open = *left_state == ChangeRequestState::Open;
        let right_open = *right_state == ChangeRequestState::Open;
        right_open
            .cmp(&left_open)
            .then_with(|| right.updated_at.cmp(&left.updated_at))
            .then_with(|| right.number.cmp(&left.number))
    });
    let Some((state, pr)) = matching.into_iter().next() else {
        return Ok(None);
    };
    if pr.number == 0 || pr.title.trim().is_empty() || pr.base_ref.trim().is_empty() {
        return Err(ChangeRequestError::Decode);
    }
    let url = reqwest::Url::parse(pr.url.trim()).map_err(|_| ChangeRequestError::Decode)?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err(ChangeRequestError::Decode);
    }
    Ok(Some(ChangeRequestSummary {
        provider: provider.to_owned(),
        number: pr.number,
        title: pr.title,
        url: url.to_string(),
        state,
        base_ref: pr.base_ref,
        head_ref: pr.head_ref,
        signals: None,
    }))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::super::{BranchHeadContext, ProcessOutput, ProcessRunError};
    use super::*;

    struct FakeOrigin {
        stdout: &'static str,
        success: bool,
        requests: Mutex<Vec<ProcessRequest>>,
    }

    #[async_trait]
    impl ProcessRunner for FakeOrigin {
        async fn run(&self, request: ProcessRequest) -> Result<ProcessOutput, ProcessRunError> {
            self.requests.lock().unwrap().push(request);
            Ok(ProcessOutput {
                success: self.success,
                stdout: if self.success { self.stdout.into() } else { Vec::new() },
                stderr: if self.success { Vec::new() } else { self.stdout.into() },
                stdout_truncated: false,
            })
        }
    }

    fn fake(stdout: &'static str, success: bool) -> Arc<FakeOrigin> {
        Arc::new(FakeOrigin {
            stdout,
            success,
            requests: Mutex::new(Vec::new()),
        })
    }

    fn source(branch: &str, default_branch: Option<&str>) -> CheckoutSourceContext {
        CheckoutSourceContext {
            checkout_root: PathBuf::from("/repo"),
            branch: BranchHeadContext::resolve(
                branch,
                Some(&format!("origin/{branch}")),
                Some("origin"),
                Some("https://origin.cursor.com/xai/aether.git"),
            ),
            default_branch: default_branch.map(str::to_owned),
        }
    }

    const LISTING: &str = r#"[
        {"number":3,"title":"Old attempt","url":"https://cursor.com/codebase/xai/aether/pull/3","status":"closed","baseRef":"main","headRef":"feature/x","updatedAt":"2026-08-01T00:00:00Z"},
        {"number":7,"title":"Feature X","url":"https://cursor.com/codebase/xai/aether/pull/7","status":"draft","baseRef":"main","headRef":"feature/x","updatedAt":"2026-07-01T00:00:00Z"},
        {"number":9,"title":"Prefix only","url":"https://cursor.com/codebase/xai/aether/pull/9","status":"open","baseRef":"main","headRef":"feature/x-2","updatedAt":"2026-09-01T00:00:00Z"}
    ]"#;

    #[tokio::test]
    async fn finds_the_branchs_open_pull_request_with_origin() {
        let runner = fake(LISTING, true);
        let origin = OriginCli::with_runner(runner.clone());
        let summary = origin
            .find_for_branch(&source("feature/x", Some("main")))
            .await
            .unwrap()
            .expect("a pull request");
        assert_eq!(summary.number, 7, "open (draft) beats a newer closed one");
        assert_eq!(summary.state, ChangeRequestState::Open);
        assert_eq!(summary.provider, "origin");
        assert_eq!(summary.url, "https://cursor.com/codebase/xai/aether/pull/7");

        let requests = runner.requests.lock().unwrap();
        assert_eq!(requests[0].program, "origin");
        assert_eq!(
            requests[0].args[..6],
            ["pr", "list", "--repo", "xai/aether", "--head", "feature/x"]
        );
        assert_eq!(requests[0].cwd, Some(std::env::temp_dir()));
    }

    #[tokio::test]
    async fn the_default_branch_only_claims_open_pull_requests() {
        let merged = r#"[{"number":1,"title":"Init","url":"https://cursor.com/codebase/xai/aether/pull/1","status":"merged","baseRef":"dev","headRef":"main","updatedAt":"2026-01-01T00:00:00Z"}]"#;
        let origin = OriginCli::with_runner(fake(merged, true));
        assert_eq!(
            origin.find_for_branch(&source("main", Some("main"))).await,
            Ok(None)
        );
        let summary = origin
            .find_for_branch(&source("main", None))
            .await
            .unwrap()
            .expect("unknown default branch keeps it");
        assert_eq!(summary.state, ChangeRequestState::Merged);
    }

    #[tokio::test]
    async fn failures_are_classified() {
        let origin = OriginCli::with_runner(fake("Not signed in. Run `origin auth login`.", false));
        assert_eq!(
            origin.find_for_branch(&source("feature/x", None)).await,
            Err(ChangeRequestError::Authentication)
        );
        let origin = OriginCli::with_runner(fake("not json", true));
        assert_eq!(
            origin.find_for_branch(&source("feature/x", None)).await,
            Err(ChangeRequestError::Decode)
        );
    }

    #[test]
    fn only_origin_cursor_com_is_origin() {
        assert!(is_origin_host("origin.cursor.com"));
        assert!(is_origin_host("Origin.Cursor.com"));
        assert!(!is_origin_host("cursor.com"));
        assert!(!is_origin_host("github.com"));
    }
}
