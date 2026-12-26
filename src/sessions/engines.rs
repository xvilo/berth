use std::convert::Infallible;
use std::time::Duration;

use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{DeleteParams, ListParams, PostParams};
use kube::{Resource, ResourceExt};
use serde::Serialize;

use super::{Error, Sessions, State, ours, pod_name, pod_state};
use crate::config;
use crate::manifests::{DOCKER, ENGINES, REPO, engine_set};
use crate::session::{Repo, engine_name};

const LOOK_EVERY: Duration = Duration::from_mins(1);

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
        let name = pod_name(&engine_name(&set.name_any()));
        Ok(Some(describe(self.pods().get_opt(&name).await?.as_ref())))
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
                let repo = set.annotations().get(REPO).map_or("", String::as_str);
                let Ok(repo) = repo.parse::<Repo>() else {
                    continue;
                };
                if let Some(docker) = &self.config.session_for(&repo).docker {
                    self.start_engine(set, docker).await;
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
}

fn has_docker(set: &StatefulSet) -> bool {
    set.annotations().contains_key(DOCKER)
}

fn node<'a>(pods: &'a [Pod], set: &str) -> Option<&'a str> {
    let name = pod_name(set);
    let pod = pods.iter().find(|pod| pod.name_any() == name)?;
    pod.spec.as_ref()?.node_name.as_deref()
}

fn describe(pod: Option<&Pod>) -> Docker {
    let (state, message) = pod_state(pod);
    let state = match state {
        State::Connected => DockerState::Ready,
        State::Failed => DockerState::Failed,
        _ => DockerState::Starting,
    };
    // "Back-off restarting failed container" doesn't say what went wrong.
    let said = || {
        let statuses = pod?.status.as_ref()?.container_statuses.as_ref()?;
        let last = statuses.first()?.last_state.as_ref()?;
        let message = last.terminated.as_ref()?.message.as_deref()?.trim();
        (!message.is_empty()).then(|| message.to_owned())
    };
    let message = match state {
        DockerState::Failed => said().or(message),
        _ => message,
    };
    Docker { state, message }
}
