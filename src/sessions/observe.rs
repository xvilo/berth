use std::time::Duration;

use futures_util::future::join_all;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;

use super::{Error, Sessions, State, describe, ours, pod_name};

pub(super) const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// What the statistics need to know about a session. Times are in seconds
/// since 1970.
pub(crate) struct Seen {
    pub id: String,
    /// None when the pod didn't tell.
    pub state: Option<State>,
    pub created: Option<i64>,
    /// When the pod last became ready, if it is.
    pub connected: Option<i64>,
}

impl Sessions {
    /// Every session's state, asking only pods whose status doesn't tell it.
    pub(crate) async fn observe(&self) -> Result<Vec<Seen>, Error> {
        let sets = self.sets().list(&ours()).await?;
        let pods = self.pods().list(&ours()).await?;
        let seen = sets.iter().map(|set| {
            let id = set.name_any();
            let name = pod_name(&id);
            let pod = pods.iter().find(|pod| pod.name_any() == name);
            let mut state = Some(describe(set, pod).state);
            let created = set.creation_timestamp().map(|time| time.0.as_second());
            async move {
                if state == Some(State::Starting) && pod.is_some_and(is_running) {
                    let report = self.inside.report(&name);
                    state = tokio::time::timeout(ANSWER_TIMEOUT, report)
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|report| report.state);
                }
                Seen {
                    id,
                    state,
                    created,
                    connected: pod.and_then(ready_since),
                }
            }
        });
        Ok(join_all(seen).await)
    }
}

pub(super) fn is_running(pod: &Pod) -> bool {
    pod.status
        .iter()
        .flat_map(|status| status.container_statuses.iter().flatten())
        .any(|container| {
            container
                .state
                .as_ref()
                .is_some_and(|state| state.running.is_some())
        })
}

fn ready_since(pod: &Pod) -> Option<i64> {
    let conditions = pod.status.as_ref()?.conditions.as_ref()?;
    conditions
        .iter()
        .find(|condition| condition.type_ == "Ready" && condition.status == "True")?
        .last_transition_time
        .as_ref()
        .map(|time| time.0.as_second())
}
