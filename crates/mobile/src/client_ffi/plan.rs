//! The agent's plan for the platform's chip and sheet (`zc::plan`): the
//! freshest write-up and checklist, the step in flight, and Build.

use std::sync::{Arc, Mutex};

use zeron_client as zc;

use super::{CoreClient, CoreResult};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PlanStepView {
    pub text: String,
    pub done: bool,
    /// The step in flight (the agent's in-progress flag, else the first
    /// unfinished one).
    pub current: bool,
}

/// Everything the plan chip and sheet paint.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PlanView {
    /// "Plan 2/5".
    pub title: String,
    /// "1 of 5 done" (only with steps).
    pub progress: Option<String>,
    /// The write-up (markdown), when the agent wrote one.
    pub markdown: Option<String>,
    pub steps: Vec<PlanStepView>,
    /// A written plan awaits Build and no turn runs.
    pub can_build: bool,
}

impl From<zc::plan::PlanView> for PlanView {
    fn from(v: zc::plan::PlanView) -> Self {
        Self {
            title: v.title,
            progress: v.progress,
            markdown: v.markdown,
            steps: v
                .steps
                .into_iter()
                .map(|s| PlanStepView {
                    text: s.text,
                    done: s.done,
                    current: s.current,
                })
                .collect(),
            can_build: v.can_build,
        }
    }
}

/// One chat's plan; lives as long as its screen.
#[derive(uniffi::Object)]
pub struct PlanTracker {
    client: zc::Client,
    session: zc::SessionHandle,
    /// The last view, by transcript revision and liveness (the scan walks the
    /// transcript; session events arrive per streamed frame).
    cache: Mutex<Option<(u64, bool, Option<PlanView>)>>,
}

#[uniffi::export]
impl CoreClient {
    /// The plan of an open chat (`None` for an unknown chat).
    pub fn plan_tracker(&self, chat_id: String) -> Option<Arc<PlanTracker>> {
        let session = self.client.open_session(&chat_id).ok()?;
        Some(Arc::new(PlanTracker {
            client: self.client.clone(),
            session,
            cache: Mutex::new(None),
        }))
    }
}

#[uniffi::export]
impl PlanTracker {
    /// The current plan, or `None` while the transcript holds none.
    pub fn view(&self) -> Option<PlanView> {
        let snapshot = self.session.snapshot();
        let live = zc::plan::session_live(&self.session);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((revision, was_live, view)) = cache.as_ref()
            && *revision == snapshot.revision
            && *was_live == live
        {
            return view.clone();
        }
        let view = zc::plan::PlanView::of(&snapshot, live).map(Into::into);
        *cache = Some((snapshot.revision, live, view.clone()));
        view
    }

    /// Leave plan mode and send the build prompt. `false` when nothing was
    /// sent (a turn runs, or no written plan awaits Build).
    pub fn build(&self) -> CoreResult<bool> {
        Ok(zc::plan::build(&self.client, &self.session)?)
    }
}
