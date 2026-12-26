use std::collections::BTreeMap;
use std::path::PathBuf;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use k8s_openapi::api::core::v1::ResourceRequirements;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
    #[error("skills: {0}")]
    Skills(String),
    #[error("claudeSettings are longer than {} KiB together", LONGEST_TEXT / 1024)]
    LongSettings,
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
    #[serde(default)]
    pub skills: Skills,
    /// What goes into Claude Code's own user settings.
    #[serde(default)]
    pub claude_settings: Map<String, Value>,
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

/// Skills that a session gets besides those in its repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Skills {
    #[serde(default)]
    pub plugins: Vec<Plugins>,
    #[serde(default)]
    pub repos: Vec<SkillRepo>,
    /// What is in SKILL.md, by the name of the skill.
    #[serde(default)]
    pub text: BTreeMap<String, String>,
}

/// What `claude plugin install <name> --marketplace <marketplace>` takes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plugins {
    pub marketplace: String,
    pub install: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillRepo {
    /// owner/name on GitHub, or an https:// address.
    pub repo: String,
    /// A branch, tag or commit.
    #[serde(default, rename = "ref")]
    pub git_ref: Option<String>,
    /// Only look for skills in this directory.
    #[serde(default)]
    pub path: Option<String>,
    /// Only these. All of them when empty.
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub token_secret: Option<SecretKey>,
}

impl SkillRepo {
    #[must_use]
    pub fn url(&self) -> String {
        match self.repo.parse::<Repo>() {
            Ok(repo) => format!("https://github.com/{repo}.git"),
            Err(_) => self.repo.clone(),
        }
    }
}

impl Skills {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty() && self.repos.is_empty() && self.text.is_empty()
    }

    fn extend(&mut self, other: Self) {
        self.plugins.extend(other.plugins);
        self.repos.extend(other.repos);
        self.text.extend(other.text);
    }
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
    #[serde(default)]
    skills: Skills,
    #[serde(default)]
    claude_settings: Map<String, Value>,
}

impl Config {
    pub fn parse(yaml: &str) -> Result<Self, ConfigError> {
        let mut file: ConfigFile = serde_yaml_ng::from_str(yaml)?;
        check_env(file.session.env.keys())?;
        check_settings(&file)?;
        // Only for the nulls, which Claude Code doesn't accept.
        let settings = std::mem::take(&mut file.session.claude_settings);
        merge(&mut file.session.claude_settings, &settings);
        check_skills(&file.session.skills)?;
        check_github(&file.session)?;
        let rules = file
            .rules
            .into_iter()
            .map(|rule| {
                check_env(rule.env.keys())?;
                check_skills(&rule.skills)?;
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
        spec.skills.extend(self.skills.clone());
        merge(&mut spec.claude_settings, &self.claude_settings);
        spec
    }
}

/// Puts settings on top of others the way Claude Code does: objects and lists
/// add up, the rest is replaced. A null takes a setting away.
fn merge(settings: &mut Map<String, Value>, more: &Map<String, Value>) {
    for (key, new) in more {
        match (settings.get_mut(key), new) {
            (_, Value::Null) => {
                settings.remove(key);
            }
            (Some(Value::Object(old)), Value::Object(new)) => merge(old, new),
            (Some(Value::Array(old)), Value::Array(new)) => {
                for item in new {
                    if !old.contains(item) {
                        old.push(item.clone());
                    }
                }
            }
            (_, Value::Object(new)) => {
                let mut object = Map::new();
                merge(&mut object, new);
                settings.insert(key.clone(), Value::Object(object));
            }
            _ => {
                settings.insert(key.clone(), new.clone());
            }
        }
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

/// Linux takes no environment variable of 128 KiB or more.
const LONGEST_TEXT: usize = 100 * 1024;

/// These become arguments and paths in the pod, where a mistake would only show
/// up in the log of a session.
fn check_skills(skills: &Skills) -> Result<(), ConfigError> {
    let fail = |what: String| Err(ConfigError::Skills(what));
    let is_word = |word: &str| {
        !word.is_empty()
            && !word.starts_with('-')
            && !word.contains(|c: char| c.is_whitespace() || c.is_control())
    };
    for Plugins {
        marketplace,
        install,
    } in &skills.plugins
    {
        if !is_word(marketplace) {
            return fail(format!("{marketplace:?} is not a marketplace"));
        }
        if install.is_empty() {
            return fail(format!("nothing to install from {marketplace}"));
        }
        if let Some(plugin) = install.iter().find(|plugin| !is_word(plugin)) {
            return fail(format!("{plugin:?} is not a plugin"));
        }
    }
    for source in &skills.repos {
        let repo = &source.repo;
        let is_url = repo.starts_with("https://") && is_word(repo);
        if !is_url && repo.parse::<Repo>().is_err() {
            return fail(format!(
                "{repo:?} is not a repository, as owner/name or https://..."
            ));
        }
        if source.git_ref.as_deref().is_some_and(|it| !is_word(it)) {
            return fail(format!("the ref of {repo} is not one"));
        }
        let leaves = |path: &str| path.starts_with('/') || path.split('/').any(|part| part == "..");
        if source.path.as_deref().is_some_and(leaves) {
            return fail(format!("the path of {repo} has to be inside it"));
        }
    }
    for (name, text) in &skills.text {
        let is_name = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if !is_word(name) || name.len() > 64 || !name.chars().all(is_name) {
            return fail(format!(
                "{name:?} is not a name: use a-z, 0-9 and -, at most 64"
            ));
        }
        if text.trim().is_empty() || text.contains('\0') {
            return fail(format!("{name} has no text"));
        }
        if text.len() > LONGEST_TEXT {
            return fail(format!(
                "{name} is longer than {} KiB, put it in a repository",
                LONGEST_TEXT / 1024
            ));
        }
    }
    Ok(())
}

/// What the settings mean is up to Claude Code, which tells the session.
fn check_settings(file: &ConfigFile) -> Result<(), ConfigError> {
    let rules = file.rules.iter().map(|rule| &rule.claude_settings);
    let mut length = 0;
    for settings in rules.chain([&file.session.claude_settings]) {
        if let Some(Value::Object(env)) = settings.get("env") {
            check_env(env.keys())?;
        }
        length += Value::Object(settings.clone()).to_string().len();
    }
    // They share one environment variable.
    if length > LONGEST_TEXT {
        return Err(ConfigError::LongSettings);
    }
    Ok(())
}

fn check_env<'a>(mut names: impl Iterator<Item = &'a String>) -> Result<(), ConfigError> {
    let reserved = |name: &&String| {
        name.starts_with("BERTH_")
            || matches!(
                name.as_str(),
                "HOME" | "GH_TOKEN" | "CLAUDE_SECURESTORAGE_CONFIG_DIR"
            )
    };
    match names.find(reserved) {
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
    fn a_rule_adds_skills() {
        let skills = |repos: &str| {
            format!(
                "  skills:
    plugins: [{{ marketplace: anthropics/skills, install: [document-skills] }}]
    repos: [{{ repo: 'git@github.com:my-org/skills.git' }}]
    text: {{ greet: Say hello, bye: Say goodbye }}
rules:
  - repos: [{repos}]
    skills:
      repos: [{{ repo: 'https://git.example.test/a/b.git', ref: v1, path: x/y, skills: [z] }}]
      text: {{ greet: Say hi }}
"
            )
        };
        assert!(config("").session.skills.is_empty());
        let config = config(&skills("octo/a"));
        let other = config.session_for(&repo("octo/b")).skills;
        assert_eq!(
            (other.repos.len(), other.text["greet"].as_str()),
            (1, "Say hello")
        );
        let both = config.session_for(&repo("octo/a")).skills;
        assert_eq!(both.plugins[0].install, ["document-skills"]);
        let urls: Vec<_> = both.repos.iter().map(SkillRepo::url).collect();
        assert_eq!(
            urls,
            [
                "https://github.com/my-org/skills.git",
                "https://git.example.test/a/b.git"
            ]
        );
        assert_eq!(both.text["greet"], "Say hi");
        assert_eq!(both.text["bye"], "Say goodbye");
    }

    #[test]
    fn mistakes_in_skills_are_errors_at_start() {
        let long = format!("text: {{ a: {} }}", "x".repeat(LONGEST_TEXT + 1));
        for skills in [
            "plugins: [{ marketplace: a/b, install: [] }]",
            "plugins: [{ marketplace: a/b }]",
            "plugins: [{ marketplace: --help, install: [x] }]",
            "plugins: [{ marketplace: a/b, install: ['x y'] }]",
            "repos: [{ repo: skills }]",
            "repos: [{ repo: 'git@example.test:a/b' }]",
            "repos: [{ repo: 'http://example.test/a' }]",
            "repos: [{ repo: a/b, ref: --upload-pack=x }]",
            "repos: [{ repo: a/b, path: ../x }]",
            "repos: [{ repo: a/b, path: /etc }]",
            "repos: [{ repo: a/b, token: x }]",
            "text: { ../x: hello }",
            "text: { Greet: hello }",
            "text: { greet: ' ' }",
            "skill: []",
            &long,
        ] {
            for yaml in [
                format!("{SESSION}  skills: {{ {skills} }}\n"),
                format!("{SESSION}rules: [{{ repos: [a/b], skills: {{ {skills} }} }}]\n"),
            ] {
                assert!(Config::parse(&yaml).is_err(), "{skills:.80}");
            }
        }
    }

    #[test]
    fn a_rule_adds_claude_settings() {
        let config = config(
            "  claudeSettings:
    model: opus
    theme: null
    attribution: { commit: '', pr: '', sessionUrl: false }
    permissions: { allow: [WebSearch], deny: [Read(.env)] }
rules:
  - repos: [octo/a]
    claudeSettings:
      model: null
      attribution: { pr: By a robot, commit: null }
      permissions: { deny: [WebFetch, Read(.env)], ask: null }
      sandbox: { enabled: true, network: null }
",
        );
        let settings = |name| Value::Object(config.session_for(&repo(name)).claude_settings);
        assert_eq!(
            settings("octo/b"),
            serde_json::json!({
                "model": "opus",
                "attribution": { "commit": "", "pr": "", "sessionUrl": false },
                "permissions": { "allow": ["WebSearch"], "deny": ["Read(.env)"] },
            })
        );
        assert_eq!(
            settings("octo/a"),
            serde_json::json!({
                "attribution": { "pr": "By a robot", "sessionUrl": false },
                "permissions": { "allow": ["WebSearch"], "deny": ["Read(.env)", "WebFetch"] },
                "sandbox": { "enabled": true },
            })
        );
    }

    #[test]
    fn mistakes_in_claude_settings_are_errors_at_start() {
        let long = format!("{{ a: {} }}", "x".repeat(LONGEST_TEXT));
        for settings in [
            "[]",
            "attribution",
            "{ env: { GH_TOKEN: x } }",
            "{ env: { BERTH_REPO: x } }",
            &long,
        ] {
            for yaml in [
                format!("{SESSION}  claudeSettings: {settings}\n"),
                format!("{SESSION}rules: [{{ repos: [a/b], claudeSettings: {settings} }}]\n"),
            ] {
                assert!(Config::parse(&yaml).is_err(), "{settings:.80}");
            }
        }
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
