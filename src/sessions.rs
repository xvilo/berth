use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::{self, Arc};
use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod, Secret};
use kube::api::{Api, AttachParams, DeleteParams, ListParams, LogParams, PostParams};
use kube::{Client, Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

use crate::config::{Config, DockerMode, HostKind};
use crate::github::{self, Access, App, Token};
use crate::manifests::{
    ACCESS, BRANCH, CONTAINER, REPO, SELECTOR, home_claim_name, stateful_set, token_secret,
};
use crate::metrics::Metrics;
use crate::session::{Branch, InvalidName, Repo, session_id};

mod engines;
mod observe;
pub use engines::{Docker, DockerState};
pub(crate) use observe::Seen;

const LOG_LINES: i64 = 20;
const EXEC_TIMEOUT: Duration = Duration::from_secs(20);
/// Half of a token's hour, so a pod has a working one through half an hour
/// without berth or GitHub.
const RENEW_BEFORE: Duration = Duration::from_mins(30);
const RENEW_EVERY: Duration = Duration::from_mins(1);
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
    /// owner/name on github.com, and with the host in front elsewhere.
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// What the session may do in the repository. Absent when it uses a fixed
    /// token, which decides that by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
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
    /// The session's Docker engine. Absent when it was started without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker: Option<Docker>,
}

/// What `berth-session status` prints inside the pod.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Report {
    pub state: State,
    /// Why it failed. Sessions of an older berth don't send it.
    #[serde(default)]
    pub message: Option<String>,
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
    #[error("berth doesn't know the host of {repo}; it knows {}", hosts.join(", "))]
    UnknownHost { repo: Repo, hosts: Vec<String> },
    #[error("berth has no token for {} on {}", .0.path(), .0.host())]
    NoToken(Repo),
    #[error("there are already {0} sessions, the most berth allows; stop one first")]
    LimitReached(usize),
    #[error("the previous session {0} is still being removed; try again in a minute")]
    StillStopping(String),
    #[error("there is no session {0}")]
    NotFound(String),
    #[error("{id} has work that isn't pushed: {}. Push it, or stop with discard_work", work.join("; "))]
    UnsavedWork { id: String, work: Vec<String> },
    #[error(
        "could not check {id} for unpushed work ({reason}). Stop with discard_work to remove it anyway"
    )]
    Unchecked { id: String, reason: String },
    #[error(
        "{0} uses a fixed token, which berth can't limit to reading. Leave out access to \
         give the session what that token allows"
    )]
    AccessNotLimited(Repo),
    #[error(
        "berth's settings don't allow Docker for {0}. Leave out docker to start the session \
         without it"
    )]
    DockerNotAllowed(Repo),
    #[error(
        "{0} already runs without Docker, which can't be added to it. To get it, stop that \
         session and start it again with docker"
    )]
    WithoutDocker(String),
    #[error(transparent)]
    GitHub(#[from] github::Error),
    #[error("Kubernetes: {0}")]
    Kube(#[from] kube::Error),
}

pub struct Sessions {
    config: Config,
    client: Client,
    namespace: String,
    inside: Arc<dyn Inside>,
    /// By the host they are for.
    apps: BTreeMap<String, Arc<App>>,
    /// Tokens that may still work, per session and oldest first. Lost when
    /// berth restarts: then every session gets a new one.
    tokens: sync::Mutex<BTreeMap<String, Vec<Minted>>>,
    /// Held while a session is made, removed or given a new token.
    changing: Mutex<()>,
    metrics: Metrics,
}

/// A token, and the App that can revoke it.
struct Minted {
    token: Token,
    app: Arc<App>,
}

impl Sessions {
    pub fn new(
        config: Config,
        client: Client,
        namespace: &str,
        inside: Arc<dyn Inside>,
    ) -> Result<Self, github::SetupError> {
        let apps = config
            .apps()
            .map(|(host, app)| Ok((host.to_owned(), Arc::new(App::new(host, app)?))))
            .collect::<Result<_, github::SetupError>>()?;
        Ok(Self {
            apps,
            config,
            client,
            namespace: namespace.to_owned(),
            inside,
            tokens: sync::Mutex::default(),
            changing: Mutex::new(()),
            metrics: Metrics::default(),
        })
    }

    pub(crate) fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    pub(crate) fn limit(&self) -> usize {
        self.config.max_sessions
    }

    pub async fn start(
        &self,
        repo: &Repo,
        branch: Option<&Branch>,
        access: Access,
        docker: bool,
    ) -> Result<Session, Error> {
        match self.config.host_kind(repo.host()) {
            None => {
                return Err(Error::UnknownHost {
                    repo: repo.clone(),
                    hosts: self.config.hosts().map(str::to_owned).collect(),
                });
            }
            Some(HostKind::GitHub) if !repo.is_owner_and_name() => {
                return Err(InvalidName::Repo(repo.to_string()).into());
            }
            Some(_) => {}
        }
        if !self.config.allows(repo) {
            return Err(Error::NotAllowed(repo.clone()));
        }
        let mut spec = self.config.session_for(repo);
        let mode = spec.docker_mode();
        let id = session_id(repo, branch);
        let changing = self.changing.lock().await;

        if let Some(set) = self.sets().get_opt(&id).await? {
            drop(changing);
            return Box::pin(self.existing(&set, repo, access, docker, mode)).await;
        }
        if docker && mode == DockerMode::Never {
            return Err(Error::DockerNotAllowed(repo.clone()));
        }
        if !docker && mode != DockerMode::Always {
            spec.docker = None;
        }
        let claims: Api<PersistentVolumeClaim> =
            Api::namespaced(self.client.clone(), &self.namespace);
        if claims.get_opt(&home_claim_name(&id)).await?.is_some() {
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

        let set = if spec.token_secret.is_some() {
            if access == Access::Read {
                return Err(Error::AccessNotLimited(repo.clone()));
            }
            let set = stateful_set(&id, repo, branch, None, &spec);
            self.sets().create(&PostParams::default(), &set).await?
        } else if let Some(app) = self.apps.get(repo.host()) {
            let set = stateful_set(&id, repo, branch, Some(access), &spec);
            self.create_with_token(app, repo, access, &set).await?
        } else {
            return Err(Error::NoToken(repo.clone()));
        };
        self.metrics.started(&id);
        if let Some(docker) = &spec.docker {
            self.start_engine(&set, docker).await;
        }
        tracing::info!(%id, %repo, "session started");
        Ok(describe(&set, None))
    }

    /// The session there already is, if it is what was asked for.
    async fn existing(
        &self,
        set: &StatefulSet,
        repo: &Repo,
        access: Access,
        docker: bool,
        mode: DockerMode,
    ) -> Result<Session, Error> {
        let id = set.name_any();
        let pod = self.pods().get_opt(&pod_name(&id)).await?;
        let mut session = describe(set, pod.as_ref());
        if session.state == State::Stopping {
            return Err(Error::StillStopping(id));
        }
        if access == Access::Read && session.access.is_none() {
            return Err(Error::AccessNotLimited(repo.clone()));
        }
        if docker && !engines::has_docker(set) {
            return Err(match mode {
                DockerMode::Never => Error::DockerNotAllowed(repo.clone()),
                _ => Error::WithoutDocker(id),
            });
        }
        self.metrics.found_existing();
        self.ask_if_starting(&mut session, pod.as_ref()).await;
        Ok(session)
    }

    async fn create_with_token(
        &self,
        app: &Arc<App>,
        repo: &Repo,
        access: Access,
        set: &StatefulSet,
    ) -> Result<StatefulSet, Error> {
        let token = app.token(repo, access).await?;
        let set = match self.sets().create(&PostParams::default(), set).await {
            Ok(set) => set,
            Err(err) => {
                revoke(app, &set.name_any(), &token).await;
                return Err(err.into());
            }
        };
        // Only now is there a uid that makes the Secret go when the set goes.
        // The pod waits for it.
        let id = set.name_any();
        if let Err(err) = self.write_token(&set, &token).await {
            let removed = self.sets().delete(&id, &DeleteParams::foreground()).await;
            if let Err(err) = removed {
                tracing::error!(%id, "could not remove the session that got no token: {err}");
            }
            revoke(app, &id, &token).await;
            return Err(err.into());
        }
        self.keep(&id, app, token);
        Ok(set)
    }

    /// Replaces the Secret without reading it, which berth has no right to.
    async fn write_token(&self, set: &StatefulSet, token: &Token) -> Result<(), kube::Error> {
        let secrets: Api<Secret> = Api::namespaced(self.client.clone(), &self.namespace);
        let secret = token_secret(set, token.secret());
        let params = PostParams::default();
        match secrets.replace(&secret.name_any(), &params, &secret).await {
            Err(kube::Error::Api(status)) if status.is_not_found() => {
                secrets.create(&params, &secret).await?;
            }
            result => {
                result?;
            }
        }
        Ok(())
    }

    /// Renews tokens for as long as berth runs.
    pub async fn keep_tokens_fresh(&self) -> Infallible {
        loop {
            self.renew_tokens().await;
            tokio::time::sleep(RENEW_EVERY).await;
        }
    }

    /// Gives every session whose token is nearly over a new one, once.
    pub async fn renew_tokens(&self) {
        if self.apps.is_empty() {
            return;
        }
        let running = match self.sets().list(&ours()).await {
            Ok(sets) => sets.iter().map(ResourceExt::name_any).collect(),
            Err(err) => {
                tracing::error!("could not look for tokens to renew: {err}");
                BTreeSet::new()
            }
        };
        let known: Vec<_> = self.tokens().keys().cloned().collect();
        for id in running.into_iter().chain(known).collect::<BTreeSet<_>>() {
            if let Err(err) = self.renew_token(&id).await {
                tracing::warn!(%id, "could not renew the token, trying again soon: {err}");
            }
        }
    }

    async fn renew_token(&self, id: &str) -> Result<(), Error> {
        let changing = self.changing.lock().await;
        let set = self.sets().get_opt(id).await?;
        let Some(set) = set.filter(|set| set.meta().deletion_timestamp.is_none()) else {
            let tokens = self.take_tokens(id);
            drop(changing);
            revoke_all(id, &tokens).await;
            return Ok(());
        };
        let fresh = |tokens: &Vec<Minted>| {
            let newest = tokens.last();
            newest.is_some_and(|minted| !minted.token.expires_within(RENEW_BEFORE))
        };
        let Some(access) = access(&set) else {
            return Ok(());
        };
        if self.tokens().get(id).is_some_and(fresh) {
            return Ok(());
        }
        let repo = set.annotations().get(REPO).map_or("", String::as_str);
        let repo: Repo = repo.parse()?;
        let Some(app) = self.apps.get(repo.host()) else {
            return Ok(());
        };
        let token = app.token(&repo, access).await?;
        if let Err(err) = self.write_token(&set, &token).await {
            revoke(app, id, &token).await;
            return Err(err.into());
        }
        self.keep(id, app, token);
        tracing::info!(%id, "token renewed");
        Ok(())
    }

    fn keep(&self, id: &str, app: &Arc<App>, token: Token) {
        let mut tokens = self.tokens();
        let tokens = tokens.entry(id.to_owned()).or_default();
        tokens.retain(|minted| !minted.token.expires_within(Duration::ZERO));
        tokens.push(Minted {
            token,
            app: app.clone(),
        });
    }

    fn take_tokens(&self, id: &str) -> Vec<Minted> {
        self.tokens().remove(id).unwrap_or_default()
    }

    fn tokens(&self) -> sync::MutexGuard<'_, BTreeMap<String, Vec<Minted>>> {
        self.tokens
            .lock()
            .unwrap_or_else(sync::PoisonError::into_inner)
    }

    pub async fn list(&self) -> Result<Vec<Session>, Error> {
        let sets = self.sets().list(&ours()).await?;
        let pods = self.pods().list(&ours()).await?;
        let sessions = sets.iter().map(async |set| {
            let name = pod_name(&set.name_any());
            let pod = pods.iter().find(|pod| pod.name_any() == name);
            let mut session = describe(set, pod);
            self.ask_if_starting(&mut session, pod).await;
            session
        });
        Ok(join_all(sessions).await)
    }

    /// Kubernetes only knows that a session isn't ready. Whether it failed or
    /// waits for a login, only its pod can tell.
    async fn ask_if_starting(&self, session: &mut Session, pod: Option<&Pod>) {
        if session.state != State::Starting || !pod.is_some_and(observe::is_running) {
            return;
        }
        let name = pod_name(&session.id);
        let report = tokio::time::timeout(observe::ANSWER_TIMEOUT, self.inside.report(&name));
        if let Ok(Ok(report)) = report.await {
            session.state = report.state;
            session.message = report.message;
        }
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
                    session.message = report.message.or(session.message);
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
            docker: self.engine(&set).await?,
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
        let tokens = {
            let _changing = self.changing.lock().await;
            self.sets().delete(id, &DeleteParams::foreground()).await?;
            self.take_tokens(id)
        };
        self.metrics.stopped(id, discard_work);
        tracing::info!(%id, discard_work, "session stopped");
        revoke_all(id, &tokens).await;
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
            .filter(is_ours)
            .ok_or_else(|| Error::NotFound(id.to_owned()))
    }

    fn sets(&self) -> Api<StatefulSet> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    fn pods(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }
}

async fn revoke_all(id: &str, tokens: &[Minted]) {
    for Minted { token, app } in tokens {
        revoke(app, id, token).await;
    }
}

/// A token that can't be revoked is over within the hour anyway.
async fn revoke(app: &App, id: &str, token: &Token) {
    if let Err(err) = app.revoke(token).await {
        tracing::warn!(%id, "could not revoke a token: {err}");
    }
}

fn ours() -> ListParams {
    ListParams::default().labels(SELECTOR)
}

/// Whether it is a session: engines are berth's too.
fn is_ours(set: &StatefulSet) -> bool {
    SELECTOR.split(',').all(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or_default();
        set.labels().get(key).is_some_and(|label| label == value)
    })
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
        access: access(set),
        state,
        message,
        link: None,
        created_at: set.creation_timestamp().map(|time| time.0.to_string()),
    }
}

fn access(set: &StatefulSet) -> Option<Access> {
    Access::from_name(set.annotations().get(ACCESS)?)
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
mod engine_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod token_tests;
