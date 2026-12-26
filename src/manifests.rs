use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{
    StatefulSet, StatefulSetPersistentVolumeClaimRetentionPolicy, StatefulSetSpec,
};
use k8s_openapi::api::core::v1::{
    Container, EnvFromSource, EnvVar, EnvVarSource, ExecAction, PersistentVolumeClaim,
    PersistentVolumeClaimSpec, PersistentVolumeClaimVolumeSource, PodSecurityContext, PodSpec,
    PodTemplateSpec, Probe, SeccompProfile, SecretEnvSource, SecretKeySelector, Volume,
    VolumeMount, VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};

use crate::config::SessionSpec;
use crate::session::{Branch, Repo};

pub const MANAGED_BY: &str = "app.kubernetes.io/managed-by";
pub const SELECTOR: &str =
    "app.kubernetes.io/managed-by=berth,app.kubernetes.io/name=berth-session";
pub const REPO: &str = "berth/repo";
pub const BRANCH: &str = "berth/branch";
pub const CONTAINER: &str = "session";

const HOME: &str = "/home/agent";
const LOGIN: &str = "/login";
const USER: i64 = 1000;

#[must_use]
pub fn stateful_set(
    id: &str,
    repo: &Repo,
    branch: Option<&Branch>,
    spec: &SessionSpec,
) -> StatefulSet {
    let labels = labels([
        (MANAGED_BY, "berth"),
        ("app.kubernetes.io/name", "berth-session"),
        ("app.kubernetes.io/instance", id),
    ]);
    let mut annotations = BTreeMap::from([(REPO.to_owned(), repo.to_string())]);
    if let Some(branch) = branch {
        annotations.insert(BRANCH.to_owned(), branch.to_string());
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
                spec: Some(pod(repo, branch, spec)),
            },
            volume_claim_templates: Some(vec![home_claim(spec)]),
            ..StatefulSetSpec::default()
        },
        ..StatefulSet::default()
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
    let mount = |name: &str, path: &str| VolumeMount {
        name: name.to_owned(),
        mount_path: path.to_owned(),
        ..VolumeMount::default()
    };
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
    let var = |name: &str, value: &str| EnvVar {
        name: name.to_owned(),
        value: Some(value.to_owned()),
        value_from: None,
    };
    let mut vars: Vec<_> = spec
        .env
        .iter()
        .map(|(name, value)| var(name, value))
        .collect();
    vars.extend([
        var("HOME", HOME),
        var("CLAUDE_SECURESTORAGE_CONFIG_DIR", LOGIN),
        var("BERTH_REPO", &repo.to_string()),
        var("BERTH_PERMISSION_MODE", &spec.permission_mode),
    ]);
    let optional = [
        ("BERTH_BRANCH", branch.map(ToString::to_string)),
        ("BERTH_GIT_USER_NAME", spec.git_user_name.clone()),
        ("BERTH_GIT_USER_EMAIL", spec.git_user_email.clone()),
    ];
    vars.extend(
        optional
            .into_iter()
            .filter_map(|(name, value)| Some(var(name, &value?))),
    );
    vars.push(EnvVar {
        name: "GH_TOKEN".to_owned(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name: spec.github_token_secret.name.clone(),
                key: spec.github_token_secret.key.clone(),
                optional: None,
            }),
            ..EnvVarSource::default()
        }),
    });
    vars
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
        stateful_set("octo-harbor-1234abcd", &repo, branch.as_ref(), &spec)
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
