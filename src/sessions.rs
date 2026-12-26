use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use kube::api::{Api, AttachParams, DeleteParams, ListParams, LogParams, PostParams};
use kube::{Client, Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

use crate::config::Config;
use crate::manifests::{BRANCH, CONTAINER, MANAGED_BY, REPO, SELECTOR, stateful_set};
use crate::metrics::Metrics;
use crate::session::{Branch, InvalidName, Repo, session_id};

mod observe;
pub(crate) use observe::Seen;

const LOG_LINES: i64 = 20;
const EXEC_TIMEOUT: Duration = Duration::from_secs(20);
/// Reasons a container waits that don't pass by themselves.
const FAILURES: [&str; 6] = [
    "CrashLoopBackOff",
    "CreateContainerConfigError",
    "CreateContainerError",
    "ErrImagePull",
    "ImagePullBackOff",
    "InvalidImageName",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Starting,
    WaitingForLogin,
    Connected,
    Failed,
    Stopping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Session {
    pub id: String,
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Status {
    #[serde(flatten)]
    pub session: Session,
    /// Work that `stop_session` would refuse to throw away.
    pub unsaved_work: Vec<String>,
    pub log: Vec<String>,
}

/// What `berth-session status` prints inside the pod.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Report {
    pub state: State,
    pub link: Option<String>,
    pub unsaved: Vec<String>,
}

pub trait Inside: Send + Sync {
    fn report<'a>(&'a self, pod: &'a str) -> BoxFuture<'a, Result<Report, String>>;
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    InvalidName(#[from] InvalidName),
    #[error("{0} is not in berth's allowedRepos")]
    NotAllowed(Repo),
    #[error("there are already {0} sessions, the most berth allows; stop one first")]
    LimitReached(usize),
    #[error("the previous session {0} is still being removed; try again in a minute")]
    StillStopping(String),
    #[error("there is no session {0}")]
    NotFound(String),
    #[error("{id} has work that isn't on GitHub: {}. Push it, or stop with discard_work", work.join("; "))]
    UnsavedWork { id: String, work: Vec<String> },
    #[error(
        "could not check {id} for unpushed work ({reason}). Stop with discard_work to remove it anyway"
    )]
    Unchecked { id: String, reason: String },
    #[error("Kubernetes: {0}")]
    Kube(#[from] kube::Error),
}

pub struct Sessions {
    config: Config,
    client: Client,
    namespace: String,
    inside: Arc<dyn Inside>,
    starting: Mutex<()>,
    metrics: Metrics,
}

impl Sessions {
    #[must_use]
    pub fn new(config: Config, client: Client, namespace: &str, inside: Arc<dyn Inside>) -> Self {
        Self {
            config,
            client,
            namespace: namespace.to_owned(),
            inside,
            starting: Mutex::new(()),
            metrics: Metrics::default(),
        }
    }

    pub(crate) fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    pub(crate) fn limit(&self) -> usize {
        self.config.max_sessions
    }

    pub async fn start(&self, repo: &Repo, branch: Option<&Branch>) -> Result<Session, Error> {
        if !self.config.allows(repo) {
            return Err(Error::NotAllowed(repo.clone()));
        }
        let id = session_id(repo, branch);
        let _starting = self.starting.lock().await;

        if let Some(set) = self.sets().get_opt(&id).await? {
            let pod = self.pods().get_opt(&pod_name(&id)).await?;
            let session = describe(&set, pod.as_ref());
            return if session.state == State::Stopping {
                Err(Error::StillStopping(id))
            } else {
                self.metrics.found_existing();
                Ok(session)
            };
        }
        let claims: Api<PersistentVolumeClaim> =
            Api::namespaced(self.client.clone(), &self.namespace);
        if claims.get_opt(&format!("home-{id}-0")).await?.is_some() {
            return Err(Error::StillStopping(id));
        }
        let max = self.config.max_sessions;
        let sets = self.sets().list(&ours()).await?;
        let running = sets
            .iter()
            .filter(|set| set.meta().deletion_timestamp.is_none());
        if running.count() >= max {
            return Err(Error::LimitReached(max));
        }

        let set = stateful_set(&id, repo, branch, &self.config.session_for(repo));
        let set = self.sets().create(&PostParams::default(), &set).await?;
        self.metrics.started(&id);
        tracing::info!(%id, %repo, "session started");
        Ok(describe(&set, None))
    }

    pub async fn list(&self) -> Result<Vec<Session>, Error> {
        let sets = self.sets().list(&ours()).await?;
        let pods = self.pods().list(&ours()).await?;
        Ok(sets
            .iter()
            .map(|set| {
                let name = pod_name(&set.name_any());
                describe(set, pods.iter().find(|pod| pod.name_any() == name))
            })
            .collect())
    }

    pub async fn status(&self, id: &str) -> Result<Status, Error> {
        let set = self.find(id).await?;
        let name = pod_name(id);
        let pod = self.pods().get_opt(&name).await?;
        let mut session = describe(&set, pod.as_ref());
        let mut unsaved_work = Vec::new();
        let mut log = Vec::new();
        if pod.is_some() {
            if let Ok(report) = self.inside.report(&name).await {
                if matches!(session.state, State::Starting | State::Connected) {
                    session.state = report.state;
                }
                session.link = report.link;
                unsaved_work = report.unsaved;
            }
            let params = LogParams {
                container: Some(CONTAINER.to_owned()),
                tail_lines: Some(LOG_LINES),
                ..LogParams::default()
            };
            if let Ok(text) = self.pods().logs(&name, &params).await {
                log = text.lines().map(str::to_owned).collect();
            }
        }
        Ok(Status {
            session,
            unsaved_work,
            log,
        })
    }

    pub async fn stop(&self, id: &str, discard_work: bool) -> Result<(), Error> {
        self.find(id).await?;
        if !discard_work {
            match self.inside.report(&pod_name(id)).await {
                Ok(report) if report.unsaved.is_empty() => {}
                Ok(report) => {
                    return Err(Error::UnsavedWork {
                        id: id.to_owned(),
                        work: report.unsaved,
                    });
                }
                Err(reason) => {
                    return Err(Error::Unchecked {
                        id: id.to_owned(),
                        reason,
                    });
                }
            }
        }
        self.sets().delete(id, &DeleteParams::foreground()).await?;
        self.metrics.stopped(id, discard_work);
        tracing::info!(%id, discard_work, "session stopped");
        Ok(())
    }

    async fn find(&self, id: &str) -> Result<StatefulSet, Error> {
        // The id becomes part of a URL.
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if id.is_empty() || !id.chars().all(plain) {
            return Err(Error::NotFound(id.to_owned()));
        }
        self.sets()
            .get_opt(id)
            .await?
            .filter(|set| set.labels().get(MANAGED_BY).is_some_and(|by| by == "berth"))
            .ok_or_else(|| Error::NotFound(id.to_owned()))
    }

    fn sets(&self) -> Api<StatefulSet> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    fn pods(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }
}

fn ours() -> ListParams {
    ListParams::default().labels(SELECTOR)
}

fn pod_name(id: &str) -> String {
    format!("{id}-0")
}

fn describe(set: &StatefulSet, pod: Option<&Pod>) -> Session {
    let (state, message) = if set.meta().deletion_timestamp.is_some() {
        (State::Stopping, None)
    } else {
        pod_state(pod)
    };
    Session {
        id: set.name_any(),
        repo: set.annotations().get(REPO).cloned().unwrap_or_default(),
        branch: set.annotations().get(BRANCH).cloned(),
        state,
        message,
        link: None,
        created_at: set.creation_timestamp().map(|time| time.0.to_string()),
    }
}

fn pod_state(pod: Option<&Pod>) -> (State, Option<String>) {
    let Some(status) = pod.and_then(|pod| pod.status.as_ref()) else {
        return (State::Starting, None);
    };
    let condition = |name: &str| {
        status
            .conditions
            .iter()
            .flatten()
            .find(|condition| condition.type_ == name)
    };
    if condition("Ready").is_some_and(|ready| ready.status == "True") {
        return (State::Connected, None);
    }
    if status.phase.as_deref() == Some("Failed") {
        return (State::Failed, status.message.clone());
    }
    let waiting = status
        .container_statuses
        .iter()
        .flatten()
        .find_map(|container| container.state.as_ref()?.waiting.as_ref());
    if let Some(waiting) = waiting {
        let reason = waiting.reason.as_deref().unwrap_or_default();
        if FAILURES.contains(&reason) {
            let message = waiting.message.as_deref().unwrap_or_default();
            return (State::Failed, Some(format!("{reason}: {message}")));
        }
    }
    let unscheduled = condition("PodScheduled")
        .filter(|scheduled| scheduled.status == "False")
        .and_then(|scheduled| scheduled.message.clone());
    (State::Starting, unscheduled)
}

/// Asks `berth-session` in the pod, over `kubectl exec`'s API.
pub struct Exec {
    pods: Api<Pod>,
}

impl Exec {
    #[must_use]
    pub fn new(client: Client, namespace: &str) -> Self {
        Self {
            pods: Api::namespaced(client, namespace),
        }
    }

    async fn ask(&self, pod: &str) -> Result<Report, String> {
        let params = AttachParams::default().container(CONTAINER).stderr(false);
        let mut process = self
            .pods
            .exec(pod, ["berth-session", "status"], &params)
            .await
            .map_err(|err| err.to_string())?;
        let mut output = String::new();
        if let Some(mut stdout) = process.stdout() {
            stdout
                .read_to_string(&mut output)
                .await
                .map_err(|err| err.to_string())?;
        }
        serde_json::from_str(&output).map_err(|err| format!("unexpected answer: {err}"))
    }
}

impl Inside for Exec {
    fn report<'a>(&'a self, pod: &'a str) -> BoxFuture<'a, Result<Report, String>> {
        Box::pin(async move {
            tokio::time::timeout(EXEC_TIMEOUT, self.ask(pod))
                .await
                .unwrap_or_else(|_| Err("no answer from the pod".to_owned()))
        })
    }
}

#[cfg(test)]
mod tests;
