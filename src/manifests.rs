use std::collections::BTreeMap;

use k8s_openapi::ByteString;
use k8s_openapi::api::apps::v1::{
    StatefulSet, StatefulSetPersistentVolumeClaimRetentionPolicy, StatefulSetSpec,
};
use k8s_openapi::api::core::v1::{
    Affinity, AppArmorProfile, Capabilities, Container, EmptyDirVolumeSource, EnvFromSource,
    EnvVar, EnvVarSource, ExecAction, KeyToPath, PersistentVolumeClaim, PersistentVolumeClaimSpec,
    PersistentVolumeClaimVolumeSource, PodAffinity, PodAffinityTerm, PodSecurityContext, PodSpec,
    PodTemplateSpec, Probe, SeccompProfile, Secret, SecretEnvSource, SecretKeySelector,
    SecretVolumeSource, SecurityContext, Volume, VolumeMount, VolumeResourceRequirements,
    WeightedPodAffinityTerm,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use kube::{Resource, ResourceExt};
use serde_json::json;

use crate::config::{Docker, HostKind, RemoteControl, SessionSpec, Skills};
use crate::github::Access;
use crate::session::{Branch, GITHUB, Repo, engine_name};

pub const MANAGED_BY: &str = "app.kubernetes.io/managed-by";
pub const NAME: &str = "app.kubernetes.io/name";
pub const SELECTOR: &str =
    "app.kubernetes.io/managed-by=berth,app.kubernetes.io/name=berth-session";
pub const REPO: &str = "berth/repo";
pub const BRANCH: &str = "berth/branch";
/// Only on sessions whose token berth makes, and keeps fresh.
pub const ACCESS: &str = "berth/access";
/// Only on sessions that have a Docker engine next to them.
pub const DOCKER: &str = "berth/docker";
pub const ENGINES: &str = "app.kubernetes.io/managed-by=berth,app.kubernetes.io/name=berth-docker";
pub const CONTAINER: &str = "session";

const HOME: &str = "/home/agent";
const LOGIN: &str = "/login";
const TOKEN_DIR: &str = "/run/berth/github";
/// A directory for the token of each repository with skills that has one.
const SKILL_TOKENS: &str = "/run/berth/skills";
const TOKEN_KEY: &str = "token";
const USER: i64 = 1000;
/// Where the two pods of a session with Docker find each other's sockets. In
/// the home volume, so there is no network between them.
const DOCKER_DIR: &str = "/home/agent/.berth/docker";

#[must_use]
pub fn stateful_set(
    id: &str,
    repo: &Repo,
    branch: Option<&Branch>,
    access: Option<Access>,
    spec: &SessionSpec,
) -> StatefulSet {
    let labels = session_labels("berth-session", id);
    let mut annotations = BTreeMap::from([(REPO.to_owned(), repo.to_string())]);
    if let Some(branch) = branch {
        annotations.insert(BRANCH.to_owned(), branch.to_string());
    }
    let mut pod = pod(repo, branch, spec);
    if let Some(access) = access {
        annotations.insert(ACCESS.to_owned(), access.as_str().to_owned());
        mount_token(&mut pod, id);
    }
    if !spec.skills.is_empty() {
        add_skills(&mut pod, &spec.skills);
    }
    if !spec.claude_settings.is_empty() {
        let settings = json!(spec.claude_settings).to_string();
        for container in &mut pod.containers {
            let env = container.env.get_or_insert_default();
            env.push(literal("BERTH_CLAUDE_SETTINGS", &settings));
        }
    }
    if spec.docker.is_some() {
        annotations.insert(DOCKER.to_owned(), "true".to_owned());
        use_docker(&mut pod, id);
    }

    StatefulSet {
        metadata: ObjectMeta {
            name: Some(id.to_owned()),
            labels: Some(labels.clone()),
            annotations: Some(annotations),
            ..ObjectMeta::default()
        },
        spec: StatefulSetSpec {
            replicas: Some(1),
            selector: LabelSelector {
                match_labels: Some(labels.clone()),
                ..LabelSelector::default()
            },
            persistent_volume_claim_retention_policy: Some(
                StatefulSetPersistentVolumeClaimRetentionPolicy {
                    when_deleted: Some("Delete".to_owned()),
                    when_scaled: Some("Retain".to_owned()),
                },
            ),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(labels),
                    ..ObjectMeta::default()
                }),
                spec: Some(pod),
            },
            volume_claim_templates: Some(vec![home_claim(spec)]),
            ..StatefulSetSpec::default()
        },
        ..StatefulSet::default()
    }
}

/// The token of one session, removed together with it.
#[must_use]
pub fn token_secret(set: &StatefulSet, token: &str) -> Secret {
    Secret {
        metadata: ObjectMeta {
            name: Some(token_secret_name(&set.name_any())),
            labels: set.metadata.labels.clone(),
            owner_references: set.owner_ref(&()).map(|owner| vec![owner]),
            ..ObjectMeta::default()
        },
        data: Some(BTreeMap::from([(
            TOKEN_KEY.to_owned(),
            ByteString(token.as_bytes().to_vec()),
        )])),
        ..Secret::default()
    }
}

fn token_secret_name(id: &str) -> String {
    format!("{id}-github")
}

fn mount_token(pod: &mut PodSpec, id: &str) {
    pod.volumes.get_or_insert_default().push(Volume {
        name: "github".to_owned(),
        secret: Some(SecretVolumeSource {
            secret_name: Some(token_secret_name(id)),
            default_mode: Some(0o440),
            ..SecretVolumeSource::default()
        }),
        ..Volume::default()
    });
    for container in &mut pod.containers {
        container
            .volume_mounts
            .get_or_insert_default()
            .push(VolumeMount {
                name: "github".to_owned(),
                mount_path: TOKEN_DIR.to_owned(),
                read_only: Some(true),
                ..VolumeMount::default()
            });
        container.env.get_or_insert_default().push(EnvVar {
            name: "BERTH_GITHUB_TOKEN_FILE".to_owned(),
            value: Some(format!("{TOKEN_DIR}/{TOKEN_KEY}")),
            value_from: None,
        });
    }
}

/// Tells the pod which skills to get. It does so itself, so berth needs no
/// access to them.
fn add_skills(pod: &mut PodSpec, skills: &Skills) {
    let mut volumes = Vec::new();
    let mut mounts = Vec::new();
    let mut repos = Vec::new();
    for (index, source) in skills.repos.iter().enumerate() {
        let token = source.token_secret.as_ref().map(|secret| {
            let name = format!("skills-{index}");
            let path = format!("{SKILL_TOKENS}/{index}");
            volumes.push(Volume {
                name: name.clone(),
                secret: Some(SecretVolumeSource {
                    secret_name: Some(secret.name.clone()),
                    items: Some(vec![KeyToPath {
                        key: secret.key.clone(),
                        path: TOKEN_KEY.to_owned(),
                        ..KeyToPath::default()
                    }]),
                    default_mode: Some(0o440),
                    // Without it only these skills are missing.
                    optional: Some(true),
                    ..SecretVolumeSource::default()
                }),
                ..Volume::default()
            });
            mounts.push(VolumeMount {
                read_only: Some(true),
                ..mount(&name, &path)
            });
            format!("{path}/{TOKEN_KEY}")
        });
        repos.push(json!({
            "url": source.url(),
            "ref": source.git_ref,
            "path": source.path,
            "skills": source.skills,
            "tokenFile": token,
        }));
    }
    let names: Vec<_> = skills.text.keys().collect();
    let all = json!({ "plugins": skills.plugins, "repos": repos, "text": names });
    let mut vars = vec![literal("BERTH_SKILLS", &all.to_string())];
    // Each in a variable of its own, because there is a limit to one.
    for (index, text) in skills.text.values().enumerate() {
        vars.push(literal(&format!("BERTH_SKILL_TEXT_{index}"), text));
    }

    pod.volumes.get_or_insert_default().extend(volumes);
    for container in &mut pod.containers {
        let all = container.volume_mounts.get_or_insert_default();
        all.extend(mounts.clone());
        container
            .env
            .get_or_insert_default()
            .extend(vars.iter().cloned());
    }
}

/// Kubernetes would fill in "$(HOME)", and make "$$" one "$".
fn literal(name: &str, value: &str) -> EnvVar {
    var(name, &value.replace('$', "$$"))
}

fn use_docker(pod: &mut PodSpec, id: &str) {
    // The engine holds the volume on its node, so a new pod had better go
    // there. Only "better": at the start there is no engine yet.
    pod.affinity = Some(Affinity {
        pod_affinity: Some(PodAffinity {
            preferred_during_scheduling_ignored_during_execution: Some(vec![
                WeightedPodAffinityTerm {
                    weight: 100,
                    pod_affinity_term: same_node_as("berth-docker", id),
                },
            ]),
            ..PodAffinity::default()
        }),
        ..Affinity::default()
    });
    for container in &mut pod.containers {
        container.env.get_or_insert_default().extend([
            var("BERTH_DOCKER_DIR", DOCKER_DIR),
            var("DOCKER_HOST", &format!("unix://{DOCKER_DIR}/docker.sock")),
            // Testcontainers mounts the socket in a container of its own, and
            // that one sees the paths of the engine's pod.
            var(
                "TESTCONTAINERS_DOCKER_SOCKET_OVERRIDE",
                "/var/run/docker.sock",
            ),
        ]);
    }
}

fn same_node_as(name: &str, id: &str) -> PodAffinityTerm {
    PodAffinityTerm {
        topology_key: "kubernetes.io/hostname".to_owned(),
        label_selector: Some(LabelSelector {
            match_labels: Some(session_labels(name, id)),
            ..LabelSelector::default()
        }),
        ..PodAffinityTerm::default()
    }
}

/// The Docker engine of a session: a pod on the same node with the same home
/// volume, removed together with the session.
#[must_use]
pub fn engine_set(set: &StatefulSet, docker: &Docker) -> StatefulSet {
    let id = set.name_any();
    let labels = session_labels("berth-docker", &id);
    StatefulSet {
        metadata: ObjectMeta {
            name: Some(engine_name(&id)),
            labels: Some(labels.clone()),
            owner_references: set.owner_ref(&()).map(|owner| vec![owner]),
            ..ObjectMeta::default()
        },
        spec: StatefulSetSpec {
            replicas: Some(1),
            selector: LabelSelector {
                match_labels: Some(labels.clone()),
                ..LabelSelector::default()
            },
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(labels),
                    ..ObjectMeta::default()
                }),
                spec: Some(engine_pod(&id, docker)),
            },
            ..StatefulSetSpec::default()
        },
        ..StatefulSet::default()
    }
}

fn engine_pod(id: &str, docker: &Docker) -> PodSpec {
    PodSpec {
        automount_service_account_token: Some(false),
        enable_service_links: Some(false),
        // Root in this pod is nobody on the node. berth-engine doesn't start
        // Docker when a node ignores this.
        host_users: Some(false),
        affinity: Some(Affinity {
            pod_affinity: Some(PodAffinity {
                required_during_scheduling_ignored_during_execution: Some(vec![same_node_as(
                    "berth-session",
                    id,
                )]),
                ..PodAffinity::default()
            }),
            ..Affinity::default()
        }),
        containers: vec![Container {
            name: "docker".to_owned(),
            image: Some(docker.image.clone()),
            image_pull_policy: docker.image_pull_policy.clone(),
            env: Some(vec![var("BERTH_DOCKER_DIR", DOCKER_DIR)]),
            // Everything Docker needs within the user namespace. Not
            // privileged: that adds the devices and cgroups of the node.
            security_context: Some(SecurityContext {
                run_as_user: Some(0),
                capabilities: Some(Capabilities {
                    add: Some(vec!["ALL".to_owned()]),
                    drop: None,
                }),
                proc_mount: Some("Unmasked".to_owned()),
                seccomp_profile: Some(SeccompProfile {
                    type_: "Unconfined".to_owned(),
                    ..SeccompProfile::default()
                }),
                app_armor_profile: Some(AppArmorProfile {
                    type_: "Unconfined".to_owned(),
                    ..AppArmorProfile::default()
                }),
                ..SecurityContext::default()
            }),
            readiness_probe: Some(Probe {
                exec: Some(ExecAction {
                    command: Some(vec!["berth-engine".to_owned(), "ready".to_owned()]),
                }),
                period_seconds: Some(5),
                timeout_seconds: Some(5),
                ..Probe::default()
            }),
            // So that berth can say why it doesn't start.
            termination_message_policy: Some("FallbackToLogsOnError".to_owned()),
            resources: Some(docker.resources.clone()),
            volume_mounts: Some(vec![
                mount("home", HOME),
                mount("docker", "/var/lib/docker"),
            ]),
            ..Container::default()
        }],
        volumes: Some(vec![
            Volume {
                name: "home".to_owned(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: home_claim_name(id),
                    read_only: None,
                }),
                ..Volume::default()
            },
            Volume {
                name: "docker".to_owned(),
                empty_dir: Some(EmptyDirVolumeSource {
                    size_limit: Some(Quantity(docker.storage_size.clone())),
                    ..EmptyDirVolumeSource::default()
                }),
                ..Volume::default()
            },
        ]),
        ..PodSpec::default()
    }
}

/// The claim Kubernetes makes from the session's template.
#[must_use]
pub fn home_claim_name(id: &str) -> String {
    format!("home-{id}-0")
}

fn session_labels(name: &str, id: &str) -> BTreeMap<String, String> {
    labels([
        (MANAGED_BY, "berth"),
        (NAME, name),
        ("app.kubernetes.io/instance", id),
    ])
}

fn var(name: &str, value: &str) -> EnvVar {
    EnvVar {
        name: name.to_owned(),
        value: Some(value.to_owned()),
        value_from: None,
    }
}

fn mount(name: &str, path: &str) -> VolumeMount {
    VolumeMount {
        name: name.to_owned(),
        mount_path: path.to_owned(),
        ..VolumeMount::default()
    }
}

fn labels<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
    pairs
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .into()
}

fn pod(repo: &Repo, branch: Option<&Branch>, spec: &SessionSpec) -> PodSpec {
    PodSpec {
        automount_service_account_token: Some(false),
        enable_service_links: Some(false),
        node_selector: Some(spec.node_selector.clone()),
        security_context: Some(PodSecurityContext {
            run_as_non_root: Some(true),
            run_as_user: Some(USER),
            run_as_group: Some(USER),
            fs_group: Some(USER),
            fs_group_change_policy: Some("OnRootMismatch".to_owned()),
            seccomp_profile: Some(SeccompProfile {
                type_: "RuntimeDefault".to_owned(),
                ..SeccompProfile::default()
            }),
            ..PodSecurityContext::default()
        }),
        containers: vec![container(repo, branch, spec)],
        volumes: Some(vec![Volume {
            name: "login".to_owned(),
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: spec.login_claim.clone(),
                read_only: None,
            }),
            ..Volume::default()
        }]),
        ..PodSpec::default()
    }
}

fn container(repo: &Repo, branch: Option<&Branch>, spec: &SessionSpec) -> Container {
    Container {
        name: CONTAINER.to_owned(),
        image: Some(spec.image.clone()),
        image_pull_policy: spec.image_pull_policy.clone(),
        env: Some(env(repo, branch, spec)),
        env_from: Some(
            spec.env_from_secrets
                .iter()
                .map(|name| EnvFromSource {
                    secret_ref: Some(SecretEnvSource {
                        name: name.clone(),
                        optional: None,
                    }),
                    ..EnvFromSource::default()
                })
                .collect(),
        ),
        readiness_probe: Some(Probe {
            exec: Some(ExecAction {
                command: Some(vec!["berth-session".to_owned(), "ready".to_owned()]),
            }),
            period_seconds: Some(5),
            timeout_seconds: Some(5),
            ..Probe::default()
        }),
        resources: Some(spec.resources.clone()),
        volume_mounts: Some(vec![mount("home", HOME), mount("login", LOGIN)]),
        ..Container::default()
    }
}

fn env(repo: &Repo, branch: Option<&Branch>, spec: &SessionSpec) -> Vec<EnvVar> {
    let mut vars: Vec<_> = spec
        .env
        .iter()
        .map(|(name, value)| var(name, value))
        .collect();
    vars.extend([
        var("HOME", HOME),
        var("CLAUDE_SECURESTORAGE_CONFIG_DIR", LOGIN),
        var("BERTH_REPO", repo.path()),
        var("BERTH_PERMISSION_MODE", &spec.permission_mode),
    ]);
    let optional = [
        ("BERTH_BRANCH", branch.map(ToString::to_string)),
        (
            "BERTH_REMOTE_CONTROL",
            (spec.remote_control == RemoteControl::Single).then(|| "single".to_owned()),
        ),
        ("BERTH_GIT_USER_NAME", spec.git_user_name.clone()),
        ("BERTH_GIT_USER_EMAIL", spec.git_user_email.clone()),
    ];
    vars.extend(
        optional
            .into_iter()
            .filter_map(|(name, value)| Some(var(name, &value?))),
    );
    let token = token_var(repo, spec.kind);
    if repo.host() != GITHUB {
        let tool = match spec.kind {
            HostKind::GitHub => "GH_HOST",
            HostKind::GitLab => "GITLAB_HOST",
        };
        vars.extend([
            var("BERTH_GIT_HOST", repo.host()),
            var("BERTH_GIT_TOKEN_VAR", token),
            var(tool, repo.host()),
        ]);
    }
    vars.extend(spec.token_secret.as_ref().map(|secret| EnvVar {
        name: token.to_owned(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name: secret.name.clone(),
                key: secret.key.clone(),
                optional: None,
            }),
            ..EnvVarSource::default()
        }),
    }));
    vars
}

/// The variable in which `gh` or `glab` looks for the token of this host.
fn token_var(repo: &Repo, kind: HostKind) -> &'static str {
    match kind {
        HostKind::GitLab => "GITLAB_TOKEN",
        HostKind::GitHub if repo.host() == GITHUB || repo.host().ends_with(".ghe.com") => {
            "GH_TOKEN"
        }
        HostKind::GitHub => "GH_ENTERPRISE_TOKEN",
    }
}

fn home_claim(spec: &SessionSpec) -> PersistentVolumeClaim {
    PersistentVolumeClaim {
        metadata: ObjectMeta {
            name: Some("home".to_owned()),
            ..ObjectMeta::default()
        },
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".to_owned()]),
            storage_class_name: spec.storage_class.clone(),
            resources: Some(VolumeResourceRequirements {
                requests: Some(BTreeMap::from([(
                    "storage".to_owned(),
                    Quantity(spec.volume_size.clone()),
                )])),
                limits: None,
            }),
            ..PersistentVolumeClaimSpec::default()
        }),
        ..PersistentVolumeClaim::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    const CONFIG: &str = "
allowedRepos: ['octo/*']
session:
  image: session:1
  loginClaim: berth-login
  githubTokenSecret: { name: github, key: token }
  volumeSize: 20Gi
  storageClass: longhorn
  gitUserName: Ada
  gitUserEmail: ada@example.test
  env: { TZ: Europe/Amsterdam }
  envFromSecrets: [shared]
  nodeSelector: { kubernetes.io/arch: amd64 }
  resources: { requests: { memory: 1Gi } }
";

    fn build(branch: Option<&str>) -> StatefulSet {
        let repo: Repo = "octo/harbor".parse().unwrap();
        let branch = branch.map(|branch| branch.parse().unwrap());
        let spec = Config::parse(CONFIG).unwrap().session_for(&repo);
        stateful_set("octo-harbor-1234abcd", &repo, branch.as_ref(), None, &spec)
    }

    fn build_with_app(access: Access) -> StatefulSet {
        let repo: Repo = "octo/harbor".parse().unwrap();
        let config = CONFIG.replace(
            "githubTokenSecret: { name: github, key: token }",
            "githubApp: { clientId: a, privateKeyFile: /key }",
        );
        let spec = Config::parse(&config).unwrap().session_for(&repo);
        stateful_set("octo-harbor-1234abcd", &repo, None, Some(access), &spec)
    }

    fn pod(set: &StatefulSet) -> PodSpec {
        set.spec.clone().template.spec.unwrap()
    }

    fn container(set: &StatefulSet) -> Container {
        pod(set).containers.remove(0)
    }

    fn env(set: &StatefulSet, name: &str) -> Option<String> {
        let vars = container(set).env.unwrap();
        vars.into_iter().find(|var| var.name == name)?.value
    }

    #[test]
    fn the_volume_goes_when_the_session_goes() {
        let spec = build(None).spec;
        let policy = spec.persistent_volume_claim_retention_policy.unwrap();
        assert_eq!(policy.when_deleted.as_deref(), Some("Delete"));
        assert_eq!(policy.when_scaled.as_deref(), Some("Retain"));
        assert_eq!(spec.replicas, Some(1));
    }

    #[test]
    fn the_selector_matches_the_pod_of_this_session_only() {
        let spec = build(None).spec;
        let labels = spec.template.metadata.unwrap().labels.unwrap();
        let selector = spec.selector.match_labels.unwrap();
        assert!(
            selector
                .iter()
                .all(|(key, value)| labels.get(key) == Some(value))
        );
        assert_eq!(
            selector["app.kubernetes.io/instance"],
            "octo-harbor-1234abcd"
        );
    }

    #[test]
    fn labels_fit_the_selector_used_to_list_sessions() {
        let labels = build(None).metadata.labels.unwrap();
        for pair in SELECTOR.split(',') {
            let (key, value) = pair.split_once('=').unwrap();
            assert_eq!(labels[key], value);
        }
    }

    #[test]
    fn repo_and_branch_are_kept_as_annotations_and_env() {
        let set = build(Some("feat/x"));
        let annotations = set.metadata.annotations.clone().unwrap();
        assert_eq!(annotations[REPO], "octo/harbor");
        assert_eq!(annotations[BRANCH], "feat/x");
        assert_eq!(env(&set, "BERTH_REPO").as_deref(), Some("octo/harbor"));
        assert_eq!(env(&set, "BERTH_BRANCH").as_deref(), Some("feat/x"));
    }

    #[test]
    fn no_branch_leaves_no_trace_of_one() {
        let set = build(None);
        assert!(
            !set.metadata
                .annotations
                .clone()
                .unwrap()
                .contains_key(BRANCH)
        );
        assert_eq!(env(&set, "BERTH_BRANCH"), None);
    }

    fn vars_on(repo: &str, host: &str) -> BTreeMap<String, String> {
        let repo: Repo = repo.parse().unwrap();
        let spec = Config::parse(&format!("{CONFIG}gitHosts: {{ {host} }}"));
        let spec = spec.unwrap().session_for(&repo);
        let set = stateful_set("x", &repo, None, None, &spec);
        assert_eq!(set.annotations()[REPO], repo.to_string());
        let vars = container(&set).env.unwrap().into_iter();
        vars.map(|var| {
            let secret = var.value_from.and_then(|from| from.secret_key_ref);
            let value = secret.map(|secret| format!("from {}", secret.name));
            (var.name, value.or(var.value).unwrap())
        })
        .collect()
    }

    #[test]
    fn a_session_on_another_host_has_only_the_token_of_that_host() {
        let gitlab = "git.test: { type: gitlab, tokenSecret: { name: other, key: token } }";
        let github = &gitlab.replace("gitlab", "github");
        let cloud = &github.replace("git.test", "acme.ghe.com");
        for (repo, host, tool, token) in [
            ("git.test/a/b/c", gitlab, "GITLAB_HOST", "GITLAB_TOKEN"),
            ("git.test/a/b", github, "GH_HOST", "GH_ENTERPRISE_TOKEN"),
            ("acme.ghe.com/a/b", cloud, "GH_HOST", "GH_TOKEN"),
        ] {
            let vars = vars_on(repo, host);
            let (name, path) = repo.split_once('/').unwrap();
            assert_eq!(vars["BERTH_REPO"], path);
            assert_eq!(vars["BERTH_GIT_HOST"], name);
            assert_eq!(vars["BERTH_GIT_TOKEN_VAR"], token);
            assert_eq!(vars[tool], name);
            assert_eq!(vars[token], "from other");
            let tokens = vars.values().filter(|value| value.starts_with("from "));
            assert_eq!(tokens.count(), 1, "{vars:?}");
        }
    }

    #[test]
    fn sessions_on_github_dont_change_when_there_are_other_hosts() {
        let vars = vars_on("octo/harbor", "gitlab.com: { type: gitlab }");
        assert_eq!(vars["GH_TOKEN"], "from github");
        for name in ["BERTH_GIT_HOST", "BERTH_GIT_TOKEN_VAR", "GH_HOST"] {
            assert!(!vars.contains_key(name), "{name}");
        }
    }

    #[test]
    fn the_github_token_comes_from_the_secret() {
        let vars = container(&build(None)).env.unwrap();
        let token = vars.into_iter().find(|var| var.name == "GH_TOKEN").unwrap();
        let source = token.value_from.unwrap().secret_key_ref.unwrap();
        assert_eq!(
            (source.name.as_str(), source.key.as_str()),
            ("github", "token")
        );
    }

    #[test]
    fn a_token_of_the_app_comes_from_a_file_that_can_change() {
        let set = build_with_app(Access::Read);
        let container = container(&set);
        assert!(!container.env.unwrap().iter().any(|v| v.name == "GH_TOKEN"));
        let volumes = pod(&set).volumes.unwrap();
        let volume = volumes.iter().find(|v| v.name == "github").unwrap();
        let secret = volume.secret.clone().unwrap();
        assert_eq!(
            secret.secret_name.as_deref(),
            Some("octo-harbor-1234abcd-github")
        );
        let mounts = container.volume_mounts.unwrap();
        let mount = mounts.iter().find(|m| m.name == "github").unwrap();
        assert_eq!(mount.read_only, Some(true));
        // A subPath mount never sees a new token.
        assert_eq!(mount.sub_path, None);
        assert_eq!(
            env(&set, "BERTH_GITHUB_TOKEN_FILE"),
            Some(format!("{}/token", mount.mount_path))
        );
    }

    fn with_skills(skills: &str) -> StatefulSet {
        let repo: Repo = "octo/harbor".parse().unwrap();
        let config = Config::parse(&format!("{CONFIG}  skills: {skills}\n")).unwrap();
        let spec = config.session_for(&repo);
        stateful_set("octo-harbor-1234abcd", &repo, None, None, &spec)
    }

    #[test]
    fn no_skills_leave_no_trace_of_them() {
        assert_eq!(
            with_skills("{ plugins: [], repos: [], text: {} }"),
            build(None)
        );
    }

    #[test]
    fn the_pod_learns_which_skills_to_get() {
        let set = with_skills(
            "
    plugins: [{ marketplace: anthropics/skills, install: [document-skills] }]
    repos:
      - { repo: octo/open }
      - { repo: octo/own, ref: v1, path: a, skills: [b], tokenSecret: { name: own, key: pat } }
    text: { cost: '$(HOME) costs $$5', greet: Say hello }",
        );
        let skills: serde_json::Value =
            serde_json::from_str(&env(&set, "BERTH_SKILLS").unwrap()).unwrap();
        let token = "/run/berth/skills/1/token";
        assert_eq!(
            skills,
            json!({
                "plugins": [{ "marketplace": "anthropics/skills", "install": ["document-skills"] }],
                "repos": [
                    { "url": "https://github.com/octo/open.git", "ref": null, "path": null,
                      "skills": [], "tokenFile": null },
                    { "url": "https://github.com/octo/own.git", "ref": "v1", "path": "a",
                      "skills": ["b"], "tokenFile": token },
                ],
                "text": ["cost", "greet"],
            })
        );
        // Kubernetes makes this the original again.
        assert_eq!(
            env(&set, "BERTH_SKILL_TEXT_0").as_deref(),
            Some("$$(HOME) costs $$$$5")
        );
        assert_eq!(
            env(&set, "BERTH_SKILL_TEXT_1").as_deref(),
            Some("Say hello")
        );

        let volumes = pod(&set).volumes.unwrap();
        let secrets: Vec<_> = volumes.iter().filter_map(|v| v.secret.as_ref()).collect();
        assert_eq!(secrets.len(), 1);
        assert_eq!(secrets[0].secret_name.as_deref(), Some("own"));
        assert_eq!(secrets[0].items.as_ref().unwrap()[0].key, "pat");
        assert_eq!(secrets[0].optional, Some(true));
        let mounts = container(&set).volume_mounts.unwrap();
        let mount = mounts.iter().find(|m| m.name == "skills-1").unwrap();
        assert_eq!(format!("{}/token", mount.mount_path), token);
    }

    #[test]
    fn the_pod_learns_the_claude_settings() {
        let with = |settings: &str| {
            let repo: Repo = "octo/harbor".parse().unwrap();
            let yaml = format!("{CONFIG}  claudeSettings: {settings}\n");
            let spec = Config::parse(&yaml).unwrap().session_for(&repo);
            stateful_set("octo-harbor-1234abcd", &repo, None, None, &spec)
        };
        assert_eq!(with("{}"), build(None));
        let set = with("{ attribution: { commit: 'for $(HOME)', pr: '' } }");
        assert_eq!(
            env(&set, "BERTH_CLAUDE_SETTINGS").as_deref(),
            Some(r#"{"attribution":{"commit":"for $$(HOME)","pr":""}}"#)
        );
    }

    #[test]
    fn the_access_of_an_app_session_is_kept_as_annotation() {
        for access in [Access::Read, Access::Write] {
            let annotations = build_with_app(access).metadata.annotations.unwrap();
            assert_eq!(annotations[ACCESS], access.as_str());
        }
        let annotations = build(None).metadata.annotations.unwrap();
        assert!(!annotations.contains_key(ACCESS));
    }

    #[test]
    fn a_fixed_token_session_has_no_token_file() {
        let set = build(None);
        assert_eq!(env(&set, "BERTH_GITHUB_TOKEN_FILE"), None);
        assert_eq!(pod(&set).volumes.unwrap().len(), 1);
        assert_eq!(container(&set).volume_mounts.unwrap().len(), 2);
    }

    #[test]
    fn the_token_secret_goes_when_the_session_goes() {
        let mut set = build_with_app(Access::Write);
        set.metadata.uid = Some("uid-1".to_owned());
        let secret = token_secret(&set, "ghs_x");
        assert_eq!(
            secret.metadata.name.as_deref(),
            Some("octo-harbor-1234abcd-github")
        );
        assert_eq!(secret.metadata.labels, set.metadata.labels);
        let owner = secret.metadata.owner_references.unwrap().remove(0);
        assert_eq!(
            (owner.api_version.as_str(), owner.kind.as_str()),
            ("apps/v1", "StatefulSet")
        );
        assert_eq!(
            (owner.name.as_str(), owner.uid.as_str()),
            ("octo-harbor-1234abcd", "uid-1")
        );
        assert_eq!(secret.data.unwrap()["token"].0, b"ghs_x");
    }

    fn build_with_docker() -> (StatefulSet, StatefulSet) {
        let repo: Repo = "octo/harbor".parse().unwrap();
        let docker = "  docker: { image: engine:1, storageSize: 10Gi, \
                      resources: { limits: { memory: 4Gi } } }\n";
        let spec = Config::parse(&format!("{CONFIG}{docker}"))
            .unwrap()
            .session_for(&repo);
        let mut set = stateful_set("octo-harbor-1234abcd", &repo, None, None, &spec);
        set.metadata.uid = Some("uid-1".to_owned());
        let engine = engine_set(&set, spec.docker.as_ref().unwrap());
        (set, engine)
    }

    fn affinity(set: &StatefulSet) -> PodAffinity {
        pod(set).affinity.unwrap().pod_affinity.unwrap()
    }

    #[test]
    fn both_pods_have_the_same_volume_at_the_same_path() {
        let (set, engine) = build_with_docker();
        for set in [&set, &engine] {
            let mounts = container(set).volume_mounts.unwrap();
            let home = mounts.iter().find(|mount| mount.name == "home").unwrap();
            assert_eq!(home.mount_path, "/home/agent");
            assert_eq!(env(set, "BERTH_DOCKER_DIR").as_deref(), Some(DOCKER_DIR));
        }
        assert_eq!(
            env(&set, "DOCKER_HOST"),
            Some(format!("unix://{DOCKER_DIR}/docker.sock"))
        );
        let volumes = pod(&engine).volumes.unwrap();
        let claim = volumes[0].persistent_volume_claim.clone().unwrap();
        assert_eq!(claim.claim_name, "home-octo-harbor-1234abcd-0");
        let storage = volumes[1].empty_dir.clone().unwrap();
        assert_eq!(storage.size_limit.unwrap().0, "10Gi");
    }

    #[test]
    fn the_engine_runs_where_its_session_runs() {
        let (set, engine) = build_with_docker();
        let labels = |set: &StatefulSet| {
            let labels = set.spec.template.metadata.clone().unwrap().labels;
            labels.unwrap()
        };
        let selects = |term: &PodAffinityTerm| {
            let selector = term.label_selector.clone().unwrap();
            selector.match_labels.unwrap()
        };
        let required = affinity(&engine)
            .required_during_scheduling_ignored_during_execution
            .unwrap();
        assert_eq!(selects(&required[0]), labels(&set));
        let preferred = affinity(&set)
            .preferred_during_scheduling_ignored_during_execution
            .unwrap();
        assert_eq!(selects(&preferred[0].pod_affinity_term), labels(&engine));
    }

    #[test]
    fn the_engine_is_not_root_on_the_node() {
        let (_, engine) = build_with_docker();
        let pod = pod(&engine);
        assert_eq!(pod.host_users, Some(false));
        assert_eq!(pod.automount_service_account_token, Some(false));
        assert_eq!(pod.host_network, None);
        assert_eq!(pod.host_pid, None);
        let security = pod.containers[0].security_context.clone().unwrap();
        assert_eq!(security.privileged, None);
    }

    #[test]
    fn the_engine_sees_no_login_and_no_token() {
        let (_, engine) = build_with_docker();
        let volumes = pod(&engine).volumes.unwrap();
        let names: Vec<_> = volumes.iter().map(|volume| volume.name.as_str()).collect();
        assert_eq!(names, ["home", "docker"]);
        let container = container(&engine);
        assert_eq!(container.env.unwrap().len(), 1);
        assert_eq!(container.env_from, None);
    }

    #[test]
    fn the_engine_goes_with_its_session_but_is_not_one() {
        let (set, engine) = build_with_docker();
        let owner = engine.metadata.owner_references.unwrap().remove(0);
        assert_eq!(owner.uid, "uid-1");
        let labels = engine.metadata.labels.unwrap();
        let matches = |selector: &str| {
            selector.split(',').all(|pair| {
                let (key, value) = pair.split_once('=').unwrap();
                labels[key] == value
            })
        };
        assert!(matches(ENGINES));
        assert!(!matches(SELECTOR));
        assert_eq!(set.metadata.annotations.unwrap()[DOCKER], "true");
        assert_eq!(engine.metadata.name.as_deref(), Some("docker--1234abcd"));
    }

    #[test]
    fn the_shared_login_is_mounted_apart_from_the_home_volume() {
        let set = build(None);
        let mounts = container(&set).volume_mounts.unwrap();
        let mount = |name: &str| mounts.iter().find(|mount| mount.name == name).unwrap();
        assert_eq!(mount("login").mount_path, "/login");
        assert_eq!(mount("home").mount_path, "/home/agent");
        assert_eq!(env(&set, "HOME").as_deref(), Some("/home/agent"));
        let login = pod(&set).volumes.unwrap().remove(0);
        assert_eq!(
            login.persistent_volume_claim.unwrap().claim_name,
            "berth-login"
        );
    }

    #[test]
    fn the_home_volume_has_the_configured_size_and_class() {
        let mut claims = build(None).spec.volume_claim_templates.unwrap();
        let claim = claims.remove(0).spec.unwrap();
        assert_eq!(claim.storage_class_name.as_deref(), Some("longhorn"));
        assert_eq!(
            claim.resources.unwrap().requests.unwrap()["storage"].0,
            "20Gi"
        );
        assert_eq!(claim.access_modes.unwrap(), ["ReadWriteOnce"]);
    }

    #[test]
    fn the_pod_is_unprivileged_and_has_no_cluster_access() {
        let pod = pod(&build(None));
        assert_eq!(pod.automount_service_account_token, Some(false));
        assert_eq!(pod.enable_service_links, Some(false));
        let security = pod.security_context.unwrap();
        assert_eq!(security.run_as_non_root, Some(true));
        assert_eq!(security.run_as_user, Some(1000));
        assert_eq!(security.fs_group, Some(1000));
    }

    #[test]
    fn only_a_single_session_says_how_it_connects() {
        assert_eq!(env(&build(None), "BERTH_REMOTE_CONTROL"), None);
        let spec = Config::parse(&format!("{CONFIG}  remoteControl: single\n"))
            .unwrap()
            .session;
        let set = stateful_set("id", &"octo/harbor".parse().unwrap(), None, None, &spec);
        assert_eq!(env(&set, "BERTH_REMOTE_CONTROL").as_deref(), Some("single"));
    }

    #[test]
    fn config_reaches_the_container() {
        let set = build(None);
        assert_eq!(env(&set, "TZ").as_deref(), Some("Europe/Amsterdam"));
        assert_eq!(
            env(&set, "BERTH_PERMISSION_MODE").as_deref(),
            Some("default")
        );
        assert_eq!(env(&set, "BERTH_GIT_USER_NAME").as_deref(), Some("Ada"));
        assert_eq!(
            env(&set, "BERTH_GIT_USER_EMAIL").as_deref(),
            Some("ada@example.test")
        );
        let container = container(&set);
        assert_eq!(container.image.as_deref(), Some("session:1"));
        assert_eq!(
            container.env_from.unwrap()[0]
                .secret_ref
                .as_ref()
                .unwrap()
                .name,
            "shared"
        );
        assert_eq!(
            container.resources.unwrap().requests.unwrap()["memory"].0,
            "1Gi"
        );
        assert_eq!(
            pod(&set).node_selector.unwrap()["kubernetes.io/arch"],
            "amd64"
        );
    }
}
