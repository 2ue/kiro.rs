use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use axum::response::Response;
use futures::future::BoxFuture;
use parking_lot::Mutex;

use super::inference_attempt_budget::InferenceAttemptBudget;
use crate::kiro::call_trace::KiroCredentialAttempt;

pub(crate) type Reroute =
    dyn Fn(Arc<InferenceAttemptBudget>) -> BoxFuture<'static, Option<Response>> + Send + Sync;

#[derive(Default)]
pub(crate) struct ForcedDispatchState {
    selection: Mutex<Option<(String, HashSet<u64>)>>,
    pub(crate) error_metadata: Arc<Mutex<Option<serde_json::Value>>>,
    pub(crate) started_at: OnceLock<tokio::time::Instant>,
    pub(crate) request_id: OnceLock<String>,
    failed_models: Mutex<HashSet<String>>,
    prior_attempts: Mutex<Vec<KiroCredentialAttempt>>,
    reroutes: AtomicU32,
    pub(crate) has_alternatives: AtomicBool,
    reroute: OnceLock<Arc<Reroute>>,
}

impl std::fmt::Debug for ForcedDispatchState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ForcedDispatchState")
            .field("reroutes", &self.reroutes)
            .finish_non_exhaustive()
    }
}

impl ForcedDispatchState {
    pub(crate) fn set_reroute(&self, reroute: Arc<Reroute>) {
        let _ = self.reroute.set(reroute);
    }

    pub(crate) fn select(&self, model: String, allowed_ids: HashSet<u64>) {
        *self.selection.lock() = Some((model, allowed_ids));
    }

    pub(crate) fn selection(&self) -> Option<(String, HashSet<u64>)> {
        self.selection.lock().clone()
    }

    pub(crate) fn allows_credential(&self, id: u64) -> bool {
        self.selection
            .lock()
            .as_ref()
            .is_none_or(|(_, ids)| ids.contains(&id))
    }

    pub(crate) fn failed_models(&self) -> HashSet<String> {
        self.failed_models.lock().clone()
    }

    pub(crate) fn is_rerouted(&self) -> bool {
        self.reroutes.load(Ordering::Acquire) > 0
    }

    pub(crate) fn prior_attempts(&self) -> Vec<KiroCredentialAttempt> {
        self.prior_attempts.lock().clone()
    }

    pub(crate) async fn retry(
        &self,
        budget: Arc<InferenceAttemptBudget>,
        attempts: Vec<KiroCredentialAttempt>,
    ) -> Option<Response> {
        if budget.policy_stopped()
            || budget.snapshot().downstream_committed
            || budget.available_attempts(0) == 0
        {
            return None;
        }
        let model = self.selection.lock().as_ref()?.0.clone();
        let reroute = self.reroute.get()?.clone();
        if self.reroutes.fetch_add(1, Ordering::AcqRel) >= 16
            || !self.failed_models.lock().insert(model)
        {
            return None;
        }
        self.prior_attempts.lock().extend(attempts);
        reroute(budget).await
    }
}

/// Cancelling the parent request must cancel a model handoff too.
pub(crate) struct AbortOnDrop(pub(crate) tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
