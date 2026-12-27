use std::convert::Infallible;
use std::time::{Duration, SystemTime};

use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{DeleteParams, ListParams, PostParams};
use kube::{Resource, ResourceExt};
use serde::Serialize;

use super::{Error, Sessions, State, ours, pod_name, pod_state};
use crate::config::{self, DockerMode};
use crate::manifests::{DOCKER, ENGINES, REPO, engine_set};
use crate::session::{Repo, engine_name};

const LOOK_EVERY: Duration = Duration::from_mins(1);
/// After this long without a container, status says where to look. It can be
/// no more than a slow download.
const SLOW: Duration = Duration::from_mins(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DockerState {
    Starting,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Docker {
    pub state: DockerState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Sessions {
    /// A session works without its engine, and `keep_engines` tries again, so
    /// a failure is only logged.
    pub(super) async fn start_engine(&self, set: &StatefulSet, docker: &config::Docker) {
        let engine = engine_set(set, docker);
        let id = set.name_any();
        match self.sets().create(&PostParams::default(), &engine).await {
            Ok(_) => tracing::info!(%id, "Docker engine started"),
            Err(err) => tracing::warn!(%id, "could not start the Docker engine: {err}"),
        }
    }

    pub(super) async fn engine(&self, set: &StatefulSet) -> Result<Option<Docker>, Error> {
        if !has_docker(set) {
            return Ok(None);
        }
        let name = engine_name(&set.name_any());
        let engine = self.sets().get_opt(&name).await?;
        let pod = self.pods().get_opt(&pod_name(&name)).await?;
        let mut docker = describe(pod.as_ref());
        if docker.state == DockerState::Starting && docker.message.is_none() {
            docker.message = match &engine {
                None if set.meta().deletion_timestamp.is_some() => None,
                None if self.docker_for(set).is_none() => Some(
                    "there is no engine, and berth's settings no longer allow one. Stop this \
                     session and start it again to go on without Docker"
                        .to_owned(),
                ),
                None => Some(
                    "there is no engine at the moment. berth tries to start one every minute, \
                     and its log says so if that fails"
                        .to_owned(),
                ),
                Some(engine) if !has_run(pod.as_ref()) && is_slow(engine, pod.as_ref()) => {
                    Some(format!(
                        "not running after {} minutes. Kubernetes says why in: kubectl -n {} \
                         describe statefulset/{name} pod/{name}-0",
                        SLOW.as_secs() / 60,
                        self.namespace,
                    ))
                }
                Some(_) => None,
            };
        }
        Ok(Some(docker))
    }

    /// Looks after the Docker engines for as long as berth runs.
    pub async fn keep_engines(&self) -> Infallible {
        loop {
            if let Err(err) = self.check_engines().await {
                tracing::error!("could not check the Docker engines: {err}");
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    /// Starts engines that are missing, and removes those that keep their
    /// session from starting. The next check starts them again.
    pub async fn check_engines(&self) -> Result<(), Error> {
        let _changing = self.changing.lock().await;
        let sets = self.sets().list(&ours()).await?;
        let with_docker: Vec<_> = sets
            .iter()
            .filter(|set| has_docker(set) && set.meta().deletion_timestamp.is_none())
            .collect();
        if with_docker.is_empty() {
            return Ok(());
        }
        let engines = ListParams::default().labels(ENGINES);
        let engine_pods = self.pods().list(&engines).await?;
        let engines = self.sets().list(&engines).await?;
        let session_pods = self.pods().list(&ours()).await?;

        for set in with_docker {
            let id = set.name_any();
            let name = engine_name(&id);
            let Some(engine) = engines.iter().find(|engine| engine.name_any() == name) else {
                if let Some(docker) = self.docker_for(set) {
                    self.start_engine(set, &docker).await;
                }
                continue;
            };
            let session_node = node(&session_pods.items, &id);
            let engine_node = node(&engine_pods.items, &name);
            // The volume can only be on one node, and the engine holds it.
            let apart =
                session_node.is_some() && engine_node.is_some() && session_node != engine_node;
            if apart && engine.meta().deletion_timestamp.is_none() {
                tracing::warn!(%id, "the Docker engine is on another node, starting it again");
                let removed = self.sets().delete(&name, &DeleteParams::foreground()).await;
                if let Err(err) = removed {
                    tracing::error!(%id, "could not remove the Docker engine: {err}");
                }
            }
        }
        Ok(())
    }

    /// The settings for a new engine, if the session may still have one.
    fn docker_for(&self, set: &StatefulSet) -> Option<config::Docker> {
        let repo: Repo = set.annotations().get(REPO)?.parse().ok()?;
        let docker = self.config.session_for(&repo).docker?;
        (docker.mode != DockerMode::Never).then_some(docker)
    }
}

pub(super) fn has_docker(set: &StatefulSet) -> bool {
    set.annotations().contains_key(DOCKER)
}

fn node<'a>(pods: &'a [Pod], set: &str) -> Option<&'a str> {
    let name = pod_name(set);
    let pod = pods.iter().find(|pod| pod.name_any() == name)?;
    pod.spec.as_ref()?.node_name.as_deref()
}

fn has_run(pod: Option<&Pod>) -> bool {
    let statuses = pod
        .and_then(|pod| pod.status.as_ref())
        .and_then(|status| status.container_statuses.as_ref());
    statuses.into_iter().flatten().any(|container| {
        // Kubernetes sends an empty lastState when there was none.
        [&container.state, &container.last_state]
            .into_iter()
            .flatten()
            .any(|state| state.running.is_some() || state.terminated.is_some())
    })
}

fn is_slow(engine: &StatefulSet, pod: Option<&Pod>) -> bool {
    let created = pod
        .and_then(ResourceExt::creation_timestamp)
        .or_else(|| engine.creation_timestamp());
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let (Some(created), Ok(now)) = (created, now) else {
        return false;
    };
    let age = now.as_secs().cast_signed() - created.0.as_second();
    age > SLOW.as_secs().cast_signed()
}

fn describe(pod: Option<&Pod>) -> Docker {
    let (state, message) = pod_state(pod);
    let state = match state {
        State::Connected => DockerState::Ready,
        State::Failed => DockerState::Failed,
        _ => DockerState::Starting,
    };
    let last = || {
        let statuses = pod?.status.as_ref()?.container_statuses.as_ref()?;
        statuses.first()?.last_state.as_ref()?.terminated.as_ref()
    };
    let last = last();
    // Said for as long as the pod is there, also once the engine is back: its
    // containers are not. The message of the end is only what was logged last.
    if last.is_some_and(|last| last.reason.as_deref() == Some("OOMKilled")) {
        let message = "the engine and all its containers were stopped, because together they \
                       used more memory than session.docker.resources allows";
        return Docker {
            state,
            message: Some(message.to_owned()),
        };
    }
    // "Back-off restarting failed container" doesn't say what went wrong.
    let said = last
        .and_then(|last| last.message.as_deref())
        .map(str::trim)
        .filter(|said| !said.is_empty());
    let message = match state {
        DockerState::Failed => said.map(str::to_owned).or(message),
        _ => message,
    };
    Docker { state, message }
}
