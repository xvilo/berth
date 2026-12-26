use std::collections::BTreeMap;
use std::path::PathBuf;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use k8s_openapi::api::core::v1::ResourceRequirements;
use serde::Deserialize;

use crate::session::Repo;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid config: {0}")]
    Parse(#[from] serde_yaml_ng::Error),
    #[error("invalid repository pattern: {0}")]
    Pattern(#[from] globset::Error),
    #[error("env {0} is set by berth and can't be overridden")]
    ReservedEnv(String),
    #[error("session needs either githubTokenSecret or githubApp")]
    GitHubAuth,
    #[error("a rule turns docker on, but session.docker doesn't say which image to use")]
    NoDocker,
    #[error("githubApp needs a clientId, and an apiUrl that starts with https:// or http://")]
    GitHubApp,
}

#[derive(Debug, Clone)]
pub struct Config {
    allowed_repos: GlobSet,
    pub max_sessions: usize,
    pub session: SessionSpec,
    rules: Vec<(GlobSet, Rule)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    allowed_repos: Vec<String>,
    #[serde(default = "default_max_sessions")]
    max_sessions: usize,
    session: SessionSpec,
    #[serde(default)]
    rules: Vec<Rule>,
}

fn default_max_sessions() -> usize {
    5
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSpec {
    pub image: String,
    #[serde(default)]
    pub image_pull_policy: Option<String>,
    pub login_claim: String,
    /// None when berth makes a token for each session with its GitHub App.
    #[serde(default)]
    pub github_token_secret: Option<SecretKey>,
    #[serde(default)]
    pub github_app: Option<GitHubApp>,
    pub volume_size: String,
    #[serde(default)]
    pub storage_class: Option<String>,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default)]
    pub git_user_name: Option<String>,
    #[serde(default)]
    pub git_user_email: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_from_secrets: Vec<String>,
    #[serde(default)]
    pub resources: ResourceRequirements,
    #[serde(default)]
    pub node_selector: BTreeMap<String, String>,
    #[serde(default)]
    pub docker: Option<Docker>,
}

impl SessionSpec {
    /// Set when the session gets a Docker engine.
    #[must_use]
    pub fn docker(&self) -> Option<&Docker> {
        self.docker.as_ref().filter(|docker| docker.enabled)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Docker {
    #[serde(default)]
    pub enabled: bool,
    pub image: String,
    #[serde(default)]
    pub image_pull_policy: Option<String>,
    /// The most that images, containers and Docker's volumes may take.
    pub storage_size: String,
    #[serde(default)]
    pub resources: ResourceRequirements,
}

fn default_permission_mode() -> String {
    "default".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretKey {
    pub name: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitHubApp {
    pub client_id: String,
    pub private_key_file: PathBuf,
    #[serde(default = "default_api_url")]
    pub api_url: String,
}

fn default_api_url() -> String {
    "https://api.github.com".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    repos: Vec<String>,
    image: Option<String>,
    permission_mode: Option<String>,
    github_token_secret: Option<SecretKey>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    env_from_secrets: Vec<String>,
    resources: Option<ResourceRequirements>,
    docker: Option<bool>,
}

impl Config {
    pub fn parse(yaml: &str) -> Result<Self, ConfigError> {
        let file: ConfigFile = serde_yaml_ng::from_str(yaml)?;
        check_env(&file.session.env)?;
        check_github(&file.session)?;
        let rules = file
            .rules
            .into_iter()
            .map(|rule| {
                check_env(&rule.env)?;
                if rule.docker == Some(true) && file.session.docker.is_none() {
                    return Err(ConfigError::NoDocker);
                }
                Ok((patterns(&rule.repos)?, rule))
            })
            .collect::<Result<_, ConfigError>>()?;
        Ok(Self {
            allowed_repos: patterns(&file.allowed_repos)?,
            max_sessions: file.max_sessions,
            session: file.session,
            rules,
        })
    }

    #[must_use]
    pub fn allows(&self, repo: &Repo) -> bool {
        self.allowed_repos.is_match(repo.to_string())
    }

    #[must_use]
    pub fn session_for(&self, repo: &Repo) -> SessionSpec {
        let repo = repo.to_string();
        self.rules
            .iter()
            .filter(|(repos, _)| repos.is_match(&repo))
            .fold(self.session.clone(), |spec, (_, rule)| rule.apply(spec))
    }
}

impl Rule {
    fn apply(&self, mut spec: SessionSpec) -> SessionSpec {
        if let Some(image) = &self.image {
            spec.image.clone_from(image);
        }
        if let Some(mode) = &self.permission_mode {
            spec.permission_mode.clone_from(mode);
        }
        if let Some(secret) = &self.github_token_secret {
            spec.github_token_secret = Some(secret.clone());
        }
        if let Some(resources) = &self.resources {
            spec.resources = resources.clone();
        }
        if let (Some(enabled), Some(docker)) = (self.docker, &mut spec.docker) {
            docker.enabled = enabled;
        }
        spec.env.extend(self.env.clone());
        spec.env_from_secrets.extend(self.env_from_secrets.clone());
        spec
    }
}

fn patterns(globs: &[String]) -> Result<GlobSet, ConfigError> {
    let mut set = GlobSetBuilder::new();
    for glob in globs {
        set.add(
            GlobBuilder::new(glob)
                .literal_separator(true)
                .case_insensitive(true)
                .build()?,
        );
    }
    Ok(set.build()?)
}

fn check_github(session: &SessionSpec) -> Result<(), ConfigError> {
    match (&session.github_token_secret, &session.github_app) {
        (Some(_), None) => Ok(()),
        (None, Some(app)) => {
            let url = ["https://", "http://"].map(|scheme| app.api_url.starts_with(scheme));
            if app.client_id.is_empty() || !url.contains(&true) {
                return Err(ConfigError::GitHubApp);
            }
            Ok(())
        }
        _ => Err(ConfigError::GitHubAuth),
    }
}

fn check_env(env: &BTreeMap<String, String>) -> Result<(), ConfigError> {
    let reserved = |name: &&String| {
        name.starts_with("BERTH_")
            || matches!(
                name.as_str(),
                "HOME" | "GH_TOKEN" | "CLAUDE_SECURESTORAGE_CONFIG_DIR"
            )
    };
    match env.keys().find(reserved) {
        Some(name) => Err(ConfigError::ReservedEnv(name.clone())),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "
session:
  image: ghcr.io/xvilo/berth-session:1
  loginClaim: berth-login
  githubTokenSecret: { name: github, key: token }
  volumeSize: 20Gi
  env: { TZ: Europe/Amsterdam, LEVEL: base }
  envFromSecrets: [shared]
";

    const TOKEN: &str = "  githubTokenSecret: { name: github, key: token }\n";
    const APP: &str =
        "  githubApp: { clientId: Iv1.abc, privateKeyFile: /etc/berth-app/key.pem }\n";

    fn with_app(github: &str) -> String {
        SESSION.replace(TOKEN, github)
    }

    fn config(extra: &str) -> Config {
        Config::parse(&format!("{SESSION}{extra}")).unwrap()
    }

    fn repo(value: &str) -> Repo {
        value.parse().unwrap()
    }

    #[test]
    fn no_repo_is_allowed_unless_listed() {
        assert!(!config("").allows(&repo("octo/harbor")));
    }

    #[test]
    fn allowed_repos_are_globs_within_one_owner() {
        let config = config("allowedRepos: ['octo/*', 'acme-labs/app']");
        assert!(config.allows(&repo("octo/harbor")));
        assert!(config.allows(&repo("Octo/Harbor")));
        assert!(config.allows(&repo("acme-labs/app")));
        assert!(!config.allows(&repo("acme-labs/app2")));
        assert!(!config.allows(&repo("evil/octo")));
    }

    #[test]
    fn a_lone_star_does_not_cross_the_owner() {
        assert!(!config("allowedRepos: ['*']").allows(&repo("octo/harbor")));
        assert!(config("allowedRepos: ['*/*']").allows(&repo("octo/harbor")));
    }

    #[test]
    fn defaults_apply_without_a_matching_rule() {
        let config = config("rules: [{ repos: ['a/*'], image: other }]");
        let spec = config.session_for(&repo("octo/harbor"));
        assert_eq!(spec, config.session);
        assert_eq!(spec.permission_mode, "default");
        assert_eq!(config.max_sessions, 5);
    }

    #[test]
    fn a_rule_replaces_single_values_and_adds_to_env() {
        let config = config(
            "
rules:
  - repos: ['acme-labs/*']
    image: custom
    permissionMode: auto
    githubTokenSecret: { name: acme, key: pat }
    env: { LEVEL: rule, EXTRA: '1' }
    envFromSecrets: [acme-env]
    resources: { limits: { memory: 16Gi } }
",
        );
        let spec = config.session_for(&repo("acme-labs/app"));
        assert_eq!(spec.image, "custom");
        assert_eq!(spec.permission_mode, "auto");
        assert_eq!(spec.github_token_secret.unwrap().name, "acme");
        assert_eq!(spec.env["TZ"], "Europe/Amsterdam");
        assert_eq!(spec.env["LEVEL"], "rule");
        assert_eq!(spec.env["EXTRA"], "1");
        assert_eq!(spec.env_from_secrets, ["shared", "acme-env"]);
        assert_eq!(spec.resources.limits.unwrap()["memory"].0, "16Gi");
        assert_eq!(spec.volume_size, "20Gi");
    }

    #[test]
    fn a_later_matching_rule_wins() {
        let config = config("rules: [{ repos: ['x/*'], image: a }, { repos: ['x/y'], image: b }]");
        assert_eq!(config.session_for(&repo("x/y")).image, "b");
        assert_eq!(config.session_for(&repo("x/z")).image, "a");
    }

    #[test]
    fn an_app_takes_the_place_of_the_token_secret() {
        let config = Config::parse(&with_app(APP)).unwrap();
        let spec = config.session_for(&repo("octo/harbor"));
        assert_eq!(spec.github_token_secret, None);
        let app = config.session.github_app.unwrap();
        assert_eq!(app.client_id, "Iv1.abc");
        assert_eq!(
            app.private_key_file,
            PathBuf::from("/etc/berth-app/key.pem")
        );
        assert_eq!(app.api_url, "https://api.github.com");
    }

    #[test]
    fn a_rule_can_switch_repos_from_the_app_to_a_fixed_token() {
        let rule =
            "rules: [{ repos: ['acme-labs/*'], githubTokenSecret: { name: acme, key: pat } }]";
        let config = Config::parse(&format!("{}{rule}", with_app(APP))).unwrap();
        let token = |name| config.session_for(&repo(name)).github_token_secret;
        assert_eq!(token("acme-labs/app").unwrap().name, "acme");
        assert_eq!(token("octo/harbor"), None);
    }

    #[test]
    fn exactly_one_of_token_secret_and_app_is_needed() {
        for github in [String::new(), format!("{TOKEN}{APP}")] {
            let result = Config::parse(&with_app(&github));
            assert!(
                matches!(result, Err(ConfigError::GitHubAuth)),
                "{github:?}: {result:?}"
            );
        }
        for app in [
            "  githubApp: { clientId: Iv1.abc }\n",
            "  githubApp: { clientId: '', privateKeyFile: /key }\n",
            "  githubApp: { clientId: a, privateKeyFile: /key, installationId: 1 }\n",
            "  githubApp: { clientId: a, privateKeyFile: /key, apiUrl: api.github.com }\n",
        ] {
            assert!(Config::parse(&with_app(app)).is_err(), "{app}");
        }
    }

    #[test]
    fn docker_is_off_unless_the_session_or_a_rule_turns_it_on() {
        let docker = |enabled, rules| {
            let docker = format!("  docker: {{ {enabled}image: engine:1, storageSize: 20Gi }}\n");
            let config = config(&format!("{docker}{rules}"));
            ["octo/a", "octo/b"].map(|name| config.session_for(&repo(name)).docker().is_some())
        };
        assert!(config("").session.docker().is_none());
        assert_eq!(docker("", ""), [false, false]);
        assert_eq!(docker("enabled: true, ", ""), [true, true]);
        let on = "rules: [{ repos: [octo/a], docker: true }]";
        assert_eq!(docker("", on), [true, false]);
        let off = "rules: [{ repos: [octo/a], docker: false }]";
        assert_eq!(docker("enabled: true, ", off), [false, true]);
    }

    #[test]
    fn mistakes_are_errors_at_start() {
        for extra in [
            "allowedRepo: ['x/*']",
            "allowedRepos: ['x/[']",
            "rules: [{ repos: ['x/['] }]",
            "rules: [{ repos: ['x/*'], env: { GH_TOKEN: x } }]",
            "rules: [{ repos: ['x/*'], env: { BERTH_REPO: x } }]",
            "rules: [{ repos: ['x/*'], docker: true }]",
        ] {
            assert!(
                Config::parse(&format!("{SESSION}{extra}")).is_err(),
                "{extra}"
            );
        }
    }
}
