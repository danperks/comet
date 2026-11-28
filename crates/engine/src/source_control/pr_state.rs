//! `PullRequestState` / `OriginPullRequestState`: what one GitHub or Cursor
//! Origin pull request is doing, for the UI's PR-link glyphs in agent markdown.
//!
//! Answered with the host's own `gh` (or `origin`) through the same runner the
//! checkout badge uses (login-shell PATH, prompts disabled, timeout and output
//! cap), so whatever the user signed in with covers private repos and there is
//! no token of ours to store. `--repo owner/repo` means the query never reads
//! a checkout's config; the working directory is the temp dir.
//!
//! Origin has its own method so an engine that predates it answers "unknown
//! method" rather than looking the same `org/repo#n` up on GitHub.
//!
//! Stateless: the UI owns the cache and refresh policy (terminal states are
//! never re-asked), so this is one `gh pr view` per question.

use std::time::Duration;

use serde::Deserialize;
use zeron_proto::pr::{PrForge, PrRef, PrState, PrStateReply};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::origin::{classify_origin_failure, origin_request};
use super::{
    ChangeRequestError, GITHUB_OUTPUT_LIMIT, GITHUB_TIMEOUT, ProcessRequest, ProcessRunner,
    SystemProcessRunner, classify_github_failure, classify_run_error,
};

/// How long a rate-limited host tells callers to wait: `gh` does not surface
/// GitHub's reset header, so this is a flat park.
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(5 * 60);

pub use zeron_proto::pr::methods;

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::PULL_REQUEST_STATE | methods::ORIGIN_PULL_REQUEST_STATE
    )
}

pub async fn handle_rpc(method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
    if !handles(method) {
        return Err(RpcError::UnknownMethod(method.to_owned()));
    }
    let pr: PrRef = parse_params(params)?;
    if !pr.is_valid() || methods::for_forge(pr.forge) != method {
        return Err(RpcError::BadParams("not a pull request this method answers".into()));
    }
    RpcReply::value(&reply(lookup(&SystemProcessRunner, &pr).await))
}

/// One `gh pr view` (or `origin pr view`) with the host's own CLI, outside the
/// RPC.
pub(crate) async fn state_of(pr: &PrRef) -> Result<PrState, ChangeRequestError> {
    lookup(&SystemProcessRunner, pr).await
}

fn reply(result: Result<PrState, ChangeRequestError>) -> PrStateReply {
    match result {
        Ok(state) => PrStateReply {
            state: Some(state),
            retry_after_secs: None,
        },
        Err(ChangeRequestError::RateLimited) => PrStateReply {
            state: None,
            retry_after_secs: Some(RATE_LIMIT_BACKOFF.as_secs()),
        },
        Err(error) => {
            tracing::debug!(%error, "pull request state unavailable");
            PrStateReply::default()
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPrView {
    state: String,
    #[serde(default)]
    is_draft: bool,
}

#[derive(Debug, Deserialize)]
struct OriginPrView {
    status: String,
}

async fn lookup(runner: &dyn ProcessRunner, pr: &PrRef) -> Result<PrState, ChangeRequestError> {
    match pr.forge {
        PrForge::Github => lookup_github(runner, pr).await,
        PrForge::Origin => lookup_origin(runner, pr).await,
    }
}

async fn lookup_origin(
    runner: &dyn ProcessRunner,
    pr: &PrRef,
) -> Result<PrState, ChangeRequestError> {
    let request = origin_request(vec![
        "pr".into(),
        "view".into(),
        pr.number.to_string(),
        "--repo".into(),
        format!("{}/{}", pr.owner, pr.repo),
        "--json".into(),
        "status".into(),
    ]);
    let output = runner.run(request).await.map_err(classify_run_error)?;
    if !output.success {
        return Err(classify_origin_failure(&output.stderr));
    }
    if output.stdout_truncated {
        return Err(ChangeRequestError::Decode);
    }
    let view: OriginPrView =
        serde_json::from_slice(&output.stdout).map_err(|_| ChangeRequestError::Decode)?;
    PrState::from_origin(&view.status).ok_or(ChangeRequestError::Decode)
}

async fn lookup_github(
    runner: &dyn ProcessRunner,
    pr: &PrRef,
) -> Result<PrState, ChangeRequestError> {
    let request = ProcessRequest {
        program: "gh".into(),
        args: vec![
            "pr".into(),
            "view".into(),
            pr.number.to_string(),
            "--repo".into(),
            format!("github.com/{}/{}", pr.owner, pr.repo),
            "--json".into(),
            "state,isDraft".into(),
        ],
        stdin: None,
        cwd: Some(std::env::temp_dir()),
        env: vec![("GH_PROMPT_DISABLED".into(), "1".into())],
        timeout: GITHUB_TIMEOUT,
        output_limit: GITHUB_OUTPUT_LIMIT,
    };
    let output = runner.run(request).await.map_err(classify_run_error)?;
    if !output.success {
        return Err(classify_github_failure(&output.stderr));
    }
    if output.stdout_truncated {
        return Err(ChangeRequestError::Decode);
    }
    let view: GhPrView =
        serde_json::from_slice(&output.stdout).map_err(|_| ChangeRequestError::Decode)?;
    Ok(PrState::from_github(&view.state, false, view.is_draft))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::super::{ProcessOutput, ProcessRunError};
    use super::*;

    struct FakeGh {
        result: Result<ProcessOutput, ProcessRunError>,
        requests: Mutex<Vec<ProcessRequest>>,
    }

    impl FakeGh {
        fn new(result: Result<ProcessOutput, ProcessRunError>) -> Self {
            Self {
                result,
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl ProcessRunner for FakeGh {
        async fn run(&self, request: ProcessRequest) -> Result<ProcessOutput, ProcessRunError> {
            self.requests.lock().unwrap().push(request);
            self.result.clone()
        }
    }

    fn stdout(json: &str) -> Result<ProcessOutput, ProcessRunError> {
        Ok(ProcessOutput {
            success: true,
            stdout: json.as_bytes().to_vec(),
            stderr: Vec::new(),
            stdout_truncated: false,
        })
    }

    fn failure(stderr: &str) -> Result<ProcessOutput, ProcessRunError> {
        Ok(ProcessOutput {
            success: false,
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
            stdout_truncated: false,
        })
    }

    fn pr() -> PrRef {
        PrRef {
            forge: PrForge::Github,
            owner: "zeronsh".into(),
            repo: "comet".into(),
            number: 2335,
        }
    }

    #[tokio::test]
    async fn asks_gh_for_exactly_one_pull_request() {
        let gh = FakeGh::new(stdout(r#"{"state":"OPEN","isDraft":false}"#));
        assert_eq!(lookup(&gh, &pr()).await, Ok(PrState::Open));
        let requests = gh.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].program, "gh");
        assert_eq!(
            requests[0].args,
            [
                "pr",
                "view",
                "2335",
                "--repo",
                "github.com/zeronsh/comet",
                "--json",
                "state,isDraft"
            ]
        );
        assert!(
            requests[0]
                .env
                .contains(&("GH_PROMPT_DISABLED".into(), "1".into()))
        );
    }

    #[tokio::test]
    async fn maps_every_gh_state() {
        for (json, state) in [
            (r#"{"state":"OPEN","isDraft":true}"#, PrState::Draft),
            (r#"{"state":"MERGED","isDraft":false}"#, PrState::Merged),
            (r#"{"state":"CLOSED","isDraft":false}"#, PrState::Closed),
            (r#"{"state":"OPEN"}"#, PrState::Open),
        ] {
            assert_eq!(lookup(&FakeGh::new(stdout(json)), &pr()).await, Ok(state));
        }
    }

    #[tokio::test]
    async fn failures_are_classified_and_only_rate_limits_ask_for_a_backoff() {
        let missing = FakeGh::new(Err(ProcessRunError::Spawn(std::io::ErrorKind::NotFound)));
        assert_eq!(
            lookup(&missing, &pr()).await,
            Err(ChangeRequestError::CliUnavailable)
        );
        let limited = lookup(&FakeGh::new(failure("API rate limit exceeded")), &pr()).await;
        assert_eq!(limited, Err(ChangeRequestError::RateLimited));
        assert_eq!(reply(limited).retry_after_secs, Some(300));

        let unauthenticated = lookup(&FakeGh::new(failure("gh auth login")), &pr()).await;
        assert_eq!(unauthenticated, Err(ChangeRequestError::Authentication));
        assert_eq!(reply(unauthenticated), PrStateReply::default());

        assert_eq!(
            lookup(&FakeGh::new(stdout("not json")), &pr()).await,
            Err(ChangeRequestError::Decode)
        );
    }

    fn origin_pr() -> PrRef {
        PrRef {
            forge: PrForge::Origin,
            owner: "xai".into(),
            repo: "aether".into(),
            number: 12,
        }
    }

    #[tokio::test]
    async fn asks_origin_for_origin_pull_requests() {
        let origin = FakeGh::new(stdout(r#"{"status":"merged"}"#));
        assert_eq!(lookup(&origin, &origin_pr()).await, Ok(PrState::Merged));
        {
            let requests = origin.requests.lock().unwrap();
            assert_eq!(requests[0].program, "origin");
            assert_eq!(
                requests[0].args,
                ["pr", "view", "12", "--repo", "xai/aether", "--json", "status"]
            );
        }

        for (json, state) in [
            (r#"{"status":"open"}"#, PrState::Open),
            (r#"{"status":"draft"}"#, PrState::Draft),
            (r#"{"status":"closed"}"#, PrState::Closed),
        ] {
            assert_eq!(
                lookup(&FakeGh::new(stdout(json)), &origin_pr()).await,
                Ok(state)
            );
        }
        assert_eq!(
            lookup(&FakeGh::new(stdout(r#"{"status":"queued"}"#)), &origin_pr()).await,
            Err(ChangeRequestError::Decode)
        );
        assert_eq!(
            lookup(
                &FakeGh::new(failure("Not signed in. Run `origin auth login`.")),
                &origin_pr()
            )
            .await,
            Err(ChangeRequestError::Authentication)
        );
        assert_eq!(
            lookup(
                &FakeGh::new(failure("Error: Origin pull request #12 not found")),
                &origin_pr()
            )
            .await,
            Err(ChangeRequestError::CommandFailed)
        );
    }

    #[tokio::test]
    async fn refs_that_could_not_come_from_a_link_are_refused() {
        let params = serde_json::json!({ "owner": "-x", "repo": "r", "number": 1 });
        assert!(matches!(
            handle_rpc(methods::PULL_REQUEST_STATE, params).await,
            Err(RpcError::BadParams(_))
        ));
    }

    #[tokio::test]
    async fn each_method_only_answers_its_own_forge() {
        let origin = serde_json::to_value(origin_pr()).unwrap();
        assert!(matches!(
            handle_rpc(methods::PULL_REQUEST_STATE, origin).await,
            Err(RpcError::BadParams(_))
        ));
        let github = serde_json::to_value(pr()).unwrap();
        assert!(matches!(
            handle_rpc(methods::ORIGIN_PULL_REQUEST_STATE, github).await,
            Err(RpcError::BadParams(_))
        ));
    }
}
