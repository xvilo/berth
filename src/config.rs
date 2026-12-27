use std::collections::BTreeMap;
use std::path::PathBuf;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use k8s_openapi::api::core::v1::ResourceRequirements;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::session::{GITHUB, Repo, host_name};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid config: {0}")]
    Parse(#[from] serde_yaml_ng::Error),
    #[error("invalid repository pattern: {0}")]
    Pattern(#[from] globset::Error),
    #[error("env {0} is set by berth and can't be overridden")]
    ReservedEnv(String),
    #[error("session needs either githubTokenSecret or githubApp, or gitHosts")]
    GitHubAuth,
    #[error("gitHosts: {0}")]
    GitHosts(String),
    #[error("{0} is on {1}, which gitHosts doesn't have")]
    UnknownHost(String, String),
    #[error("a rule allows docker, but session.docker doesn't say which image to use")]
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
    allowed_repos: Patterns,
    pub max_sessions: usize,
    pub session: SessionSpec,
    git_hosts: BTreeMap<String, GitHost>,
    rules: Vec<(Patterns, Rule)>,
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
    git_hosts: BTreeMap<String, GitHost>,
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
    /// The login on github.com in the file, and after `session_for` that on the
    /// host of the repository. The Secret goes before the App.
    #[serde(default, rename = "githubTokenSecret")]
    pub token_secret: Option<SecretKey>,
    #[serde(default, rename = "githubApp")]
    pub app: Option<GitHubApp>,
    /// What runs on the host of the repository.
    #[serde(skip)]
    pub kind: HostKind,
    pub volume_size: String,
    #[serde(default)]
    pub storage_class: Option<String>,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default)]
    pub remote_control: RemoteControl,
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
    #[must_use]
    pub fn docker_mode(&self) -> DockerMode {
        let docker = self.docker.as_ref();
        docker.map_or(DockerMode::Never, |docker| docker.mode)
    }
}

/// Where repositories are, besides github.com.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitHost {
    #[serde(rename = "type")]
    pub kind: HostKind,
    #[serde(default)]
    pub token_secret: Option<SecretKey>,
    #[serde(default)]
    pub app: Option<GitHubApp>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostKind {
    #[default]
    GitHub,
    GitLab,
}

/// How Claude Code connects to claude.ai.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteControl {
    /// `claude remote-control`, where the app can start more sessions.
    #[default]
    Server,
    /// `claude --remote-control`, which also works where claude.ai asks for a
    /// trusted device.
    Single,
}

/// Which sessions get a Docker engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DockerMode {
    Never,
    /// Those that are started with one.
    #[default]
    OnRequest,
    Always,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Docker {
    #[serde(default)]
    pub mode: DockerMode,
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
    /// owner/name on github.com, host/group/name, or an https:// address.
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
            // Not every server has it under a name with .git too.
            Ok(repo) if repo.host() == GITHUB || !self.repo.starts_with("https://") => repo.url(),
            _ => self.repo.clone(),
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
    #[serde(default)]
    pub api_url: Option<String>,
}

impl GitHubApp {
    /// The address of the API that goes with a host.
    #[must_use]
    pub fn api_url(&self, host: &str) -> String {
        if let Some(url) = &self.api_url {
            return url.trim_end_matches('/').to_owned();
        }
        // GitHub Enterprise Cloud with a domain of its own is like github.com,
        // GitHub Enterprise Server isn't.
        if host == GITHUB || host.ends_with(".ghe.com") {
            format!("https://api.{host}")
        } else {
            format!("https://{host}/api/v3")
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    repos: Vec<String>,
    image: Option<String>,
    permission_mode: Option<String>,
    remote_control: Option<RemoteControl>,
    /// On whichever host the repository is.
    token_secret: Option<SecretKey>,
    /// Only for repositories on github.com.
    github_token_secret: Option<SecretKey>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    env_from_secrets: Vec<String>,
    resources: Option<ResourceRequirements>,
    docker: Option<DockerMode>,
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
        let git_hosts = check_hosts(file.git_hosts)?;
        check_skills(&file.session.skills, &git_hosts)?;
        check_github(&file.session, &git_hosts)?;
        let rules = file
            .rules
            .into_iter()
            .map(|rule| {
                check_env(rule.env.keys())?;
                check_skills(&rule.skills, &git_hosts)?;
                let allows = rule.docker.is_some_and(|mode| mode != DockerMode::Never);
                if allows && file.session.docker.is_none() {
                    return Err(ConfigError::NoDocker);
                }
                Ok((Patterns::new(&rule.repos, &git_hosts)?, rule))
            })
            .collect::<Result<_, ConfigError>>()?;
        Ok(Self {
            allowed_repos: Patterns::new(&file.allowed_repos, &git_hosts)?,
            max_sessions: file.max_sessions,
            session: file.session,
            git_hosts,
            rules,
        })
    }

    #[must_use]
    pub fn allows(&self, repo: &Repo) -> bool {
        self.allowed_repos.is_match(repo)
    }

    /// What runs on a host, or None when berth doesn't know it.
    #[must_use]
    pub fn host_kind(&self, host: &str) -> Option<HostKind> {
        if host == GITHUB {
            return Some(HostKind::GitHub);
        }
        self.git_hosts.get(host).map(|host| host.kind)
    }

    /// Every host berth knows.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(GITHUB).chain(self.git_hosts.keys().map(String::as_str))
    }

    /// The hosts where berth makes the tokens, with a GitHub App.
    pub fn apps(&self) -> impl Iterator<Item = (&str, &GitHubApp)> {
        let github = self.session.app.as_ref().map(|app| (GITHUB, app));
        let others = self.git_hosts.iter();
        github
            .into_iter()
            .chain(others.filter_map(|(host, it)| Some((host.as_str(), it.app.as_ref()?))))
    }

    #[must_use]
    pub fn session_for(&self, repo: &Repo) -> SessionSpec {
        let mut spec = self.session.clone();
        if repo.host() != GITHUB {
            // No token may reach a host that it isn't for.
            let host = self.git_hosts.get(repo.host());
            spec.token_secret = host.and_then(|host| host.token_secret.clone());
            spec.app = host.and_then(|host| host.app.clone());
            spec.kind = host.map_or(spec.kind, |host| host.kind);
        }
        self.rules
            .iter()
            .filter(|(repos, _)| repos.is_match(repo))
            .fold(spec, |spec, (_, rule)| rule.apply(spec, repo))
    }
}

impl Rule {
    fn apply(&self, mut spec: SessionSpec, repo: &Repo) -> SessionSpec {
        if let Some(image) = &self.image {
            spec.image.clone_from(image);
        }
        if let Some(mode) = &self.permission_mode {
            spec.permission_mode.clone_from(mode);
        }
        if let Some(way) = self.remote_control {
            spec.remote_control = way;
        }
        let on_github = self.github_token_secret.as_ref();
        let on_github = on_github.filter(|_| repo.host() == GITHUB);
        if let Some(secret) = self.token_secret.as_ref().or(on_github) {
            spec.token_secret = Some(secret.clone());
        }
        if let Some(resources) = &self.resources {
            spec.resources = resources.clone();
        }
        if let (Some(mode), Some(docker)) = (self.docker, &mut spec.docker) {
            docker.mode = mode;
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

type GitHosts = BTreeMap<String, GitHost>;

/// Globs for paths, by the host they are for. So stars never reach another host.
#[derive(Debug, Clone)]
struct Patterns(BTreeMap<String, GlobSet>);

impl Patterns {
    fn new(globs: &[String], hosts: &GitHosts) -> Result<Self, ConfigError> {
        let mut sets = BTreeMap::new();
        for glob in globs {
            let (host, path) = split_pattern(glob, hosts)?;
            sets.entry(host).or_insert_with(GlobSetBuilder::new).add(
                GlobBuilder::new(path)
                    .literal_separator(true)
                    .case_insensitive(true)
                    .build()?,
            );
        }
        let sets = sets
            .into_iter()
            .map(|(host, set)| Ok((host, set.build()?)))
            .collect::<Result<_, ConfigError>>()?;
        Ok(Self(sets))
    }

    fn is_match(&self, repo: &Repo) -> bool {
        let set = self.0.get(repo.host());
        set.is_some_and(|set| set.is_match(repo.path()))
    }
}

/// The host a pattern is for, which is github.com without one, and the rest.
fn split_pattern<'a>(glob: &'a str, hosts: &GitHosts) -> Result<(String, &'a str), ConfigError> {
    let (first, path) = glob.split_once('/').unwrap_or((glob, ""));
    let known = |host: &String| host == GITHUB || hosts.contains_key(host);
    if let Some(host) = host_name(first).filter(known) {
        return Ok((host, path));
    }
    // No owner on GitHub has these in its name.
    if first.contains(['.', ':']) {
        return Err(ConfigError::UnknownHost(glob.to_owned(), first.to_owned()));
    }
    Ok((GITHUB.to_owned(), glob))
}

fn check_hosts(hosts: GitHosts) -> Result<GitHosts, ConfigError> {
    let fail = |what: String| Err(ConfigError::GitHosts(what));
    let mut checked = GitHosts::new();
    for (name, host) in hosts {
        let Some(written) = host_name(&name) else {
            return fail(format!("{name:?} is not a host, such as gitlab.com"));
        };
        if written == GITHUB {
            return fail(format!("the login on {GITHUB} goes in session"));
        }
        if written.contains(':') && host.kind == HostKind::GitHub {
            // gh leaves the port out when it looks for the host among the remotes.
            return fail(format!("{name} has a port, which gh can't work with"));
        }
        if host.app.is_some() && host.kind != HostKind::GitHub {
            return fail(format!("{name} is not GitHub, so it has no app"));
        }
        if host.app.is_some() && host.token_secret.is_some() {
            return fail(format!("{name} has both tokenSecret and app"));
        }
        if let Some(app) = &host.app {
            check_app(app)?;
        }
        if checked.insert(written, host).is_some() {
            return fail(format!("{name} is there twice"));
        }
    }
    Ok(checked)
}

fn check_github(session: &SessionSpec, hosts: &GitHosts) -> Result<(), ConfigError> {
    match (&session.token_secret, &session.app) {
        (Some(_), None) => Ok(()),
        (None, Some(app)) => check_app(app),
        // Not everybody has something on github.com.
        (None, None) if !hosts.is_empty() => Ok(()),
        _ => Err(ConfigError::GitHubAuth),
    }
}

fn check_app(app: &GitHubApp) -> Result<(), ConfigError> {
    let is_url = |url: &String| url.starts_with("https://") || url.starts_with("http://");
    if app.client_id.is_empty() || !app.api_url.as_ref().is_none_or(is_url) {
        return Err(ConfigError::GitHubApp);
    }
    Ok(())
}

/// Linux takes no environment variable of 128 KiB or more.
const LONGEST_TEXT: usize = 100 * 1024;

/// These become arguments and paths in the pod, where a mistake would only show
/// up in the log of a session.
fn check_skills(skills: &Skills, hosts: &GitHosts) -> Result<(), ConfigError> {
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
        if !is_url {
            let Ok(repo) = repo.parse::<Repo>() else {
                return fail(format!(
                    "{repo:?} is not a repository, as owner/name or https://..."
                ));
            };
            if repo.host() != GITHUB && !hosts.contains_key(repo.host()) {
                let host = repo.host().to_owned();
                return Err(ConfigError::UnknownHost(repo.to_string(), host));
            }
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
            // In session.env those of berth win, but not from the ones in here.
            let hosts = [
                "GH_HOST",
                "GH_ENTERPRISE_TOKEN",
                "GITLAB_HOST",
                "GITLAB_TOKEN",
            ];
            if let Some(name) = hosts.iter().find(|name| env.contains_key(**name)) {
                return Err(ConfigError::ReservedEnv((*name).to_owned()));
            }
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
        assert_eq!(spec.token_secret.unwrap().name, "acme");
        assert_eq!(spec.env["TZ"], "Europe/Amsterdam");
        assert_eq!(spec.env["LEVEL"], "rule");
        assert_eq!(spec.env["EXTRA"], "1");
        assert_eq!(spec.env_from_secrets, ["shared", "acme-env"]);
        assert_eq!(spec.resources.limits.unwrap()["memory"].0, "16Gi");
        assert_eq!(spec.volume_size, "20Gi");
    }

    #[test]
    fn a_rule_can_change_how_a_session_connects() {
        let config = config("rules: [{ repos: ['x/*'], remoteControl: single }]");
        let way = |name| config.session_for(&repo(name)).remote_control;
        assert_eq!(way("x/y"), RemoteControl::Single);
        assert_eq!(way("octo/harbor"), RemoteControl::Server);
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
        assert_eq!(spec.token_secret, None);
        let app = config.session.app.unwrap();
        assert_eq!(app.client_id, "Iv1.abc");
        assert_eq!(
            app.private_key_file,
            PathBuf::from("/etc/berth-app/key.pem")
        );
        assert_eq!(app.api_url(GITHUB), "https://api.github.com");
    }

    #[test]
    fn a_rule_can_switch_repos_from_the_app_to_a_fixed_token() {
        let rule =
            "rules: [{ repos: ['acme-labs/*'], githubTokenSecret: { name: acme, key: pat } }]";
        let config = Config::parse(&format!("{}{rule}", with_app(APP))).unwrap();
        let token = |name| config.session_for(&repo(name)).token_secret;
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

    const HOSTS: &str = "
gitHosts:
  gitlab.com: { type: gitlab, tokenSecret: { name: gitlab, key: token } }
  Git.Example.Test: { type: github, app: { clientId: Iv1.ghe, privateKeyFile: /ghe } }
  bare.test: { type: gitlab }
";

    #[test]
    fn each_host_has_a_login_of_its_own() {
        let config = config(HOSTS);
        let login = |name| {
            let spec = config.session_for(&repo(name));
            let secret = spec.token_secret.map(|secret| secret.name);
            let app = spec.app.map(|app| app.client_id);
            (spec.kind, secret, app)
        };
        let some = |name: &str| Some(name.to_owned());
        assert_eq!(login("a/b"), (HostKind::GitHub, some("github"), None));
        assert_eq!(
            login("gitlab.com/a/b/c"),
            (HostKind::GitLab, some("gitlab"), None)
        );
        assert_eq!(
            login("git.example.test/a/b"),
            (HostKind::GitHub, None, some("Iv1.ghe"))
        );
        assert_eq!(login("bare.test/a/b"), (HostKind::GitLab, None, None));
        assert_eq!(login("other.test/a/b"), (HostKind::GitHub, None, None));

        let hosts: Vec<_> = config.hosts().collect();
        assert_eq!(
            hosts,
            ["github.com", "bare.test", "git.example.test", "gitlab.com"]
        );
        let apps: Vec<_> = config.apps().map(|(host, _)| host).collect();
        assert_eq!(apps, ["git.example.test"]);
        assert_eq!(config.host_kind("gitlab.com"), Some(HostKind::GitLab));
        assert_eq!(config.host_kind("other.test"), None);
    }

    #[test]
    fn a_pattern_without_a_host_is_about_github() {
        let config = config(&format!(
            "{HOSTS}allowedRepos: ['octo/*', github.com/acme/*, 'gitlab.com/group/*', bare.test/a/**]"
        ));
        for name in [
            "octo/a",
            "acme/a",
            "gitlab.com/Group/a",
            "bare.test/a/b",
            "bare.test/a/b/c",
        ] {
            assert!(config.allows(&repo(name)), "{name}");
        }
        for name in [
            "gitlab.com/octo/a",
            "bare.test/octo/a",
            "group/a",
            "gitlab.com/group/sub/a",
            "bare.test/b/a/c",
        ] {
            assert!(!config.allows(&repo(name)), "{name}");
        }
    }

    /// Whether a pattern matches, which has to be the same in a rule.
    fn matches(pattern: &str, name: &str) -> bool {
        let config = config(&format!(
            "{HOSTS}  git: {{ type: gitlab }}
allowedRepos: ['{pattern}']
rules: [{{ repos: ['{pattern}'], image: matched }}]"
        ));
        let allowed = config.allows(&repo(name));
        let ruled = config.session_for(&repo(name)).image == "matched";
        assert_eq!(allowed, ruled, "{pattern} {name}");
        allowed
    }

    #[test]
    fn stars_do_not_reach_another_host() {
        for pattern in ["**", "**/*", "*/**", "*/*", "g*/**", "{git,group}/**"] {
            assert!(matches(pattern, "group/app"), "{pattern}");
            for name in [
                "gitlab.com/group/app",
                "gitlab.com/group/sub/app",
                "git.example.test/group/app",
                "git/group/app",
            ] {
                assert!(!matches(pattern, name), "{pattern} {name}");
            }
        }
        assert!(matches("octo/**/*", "octo/a"));
        assert!(!matches("octo/**/*", "gitlab.com/octo/a"));
        assert!(!matches("*/group/*", "gitlab.com/group/a"));
    }

    #[test]
    fn a_pattern_with_a_host_is_about_that_host() {
        for (pattern, name) in [
            ("github.com/**", "octo/a"),
            ("GitHub.com/*/*", "octo/a"),
            ("gitlab.com/**", "gitlab.com/a/b"),
            ("gitlab.com/**", "gitlab.com/a/b/c"),
            ("GitLab.com:443/a/**", "gitlab.com/a/b/c"),
            ("Git.Example.Test/**", "git.example.test/a/b"),
            ("git/**", "git/a/b"),
            ("Git/a/*", "git/a/b"),
            // An owner with the name of a host needs the host too.
            ("github.com/git/*", "github.com/git/a"),
        ] {
            assert!(matches(pattern, name), "{pattern} {name}");
        }
        for (pattern, name) in [
            ("github.com/**", "gitlab.com/octo/a"),
            ("gitlab.com/**", "octo/a"),
            ("gitlab.com/**", "bare.test/a/b"),
            ("gitlab.com/*", "gitlab.com/a/b"),
            ("git/**", "github.com/git/a"),
        ] {
            assert!(!matches(pattern, name), "{pattern} {name}");
        }
    }

    #[test]
    fn a_pattern_on_an_unknown_host_is_an_error_at_start() {
        for pattern in [
            "typo.com",
            "typo.com/*",
            "typo.com/**",
            "typo.com/a/*",
            "typo.com/a/b/c",
            "gitlab.com:8443/**",
            "typo:8443/a/*",
            "*.com/**",
            "gitlab.*/a/*",
            "{gitlab.com,bare.test}/**",
            "https://gitlab.com/a/*",
        ] {
            for extra in [
                format!("allowedRepos: ['{pattern}']"),
                format!("rules: [{{ repos: ['{pattern}'] }}]"),
            ] {
                let result = Config::parse(&format!("{SESSION}{HOSTS}{extra}"));
                assert!(
                    matches!(result, Err(ConfigError::UnknownHost(..))),
                    "{extra}"
                );
            }
        }
    }

    #[test]
    fn a_github_token_in_a_rule_goes_to_no_other_host() {
        let config = config(&format!(
            "{HOSTS}rules:
  - {{ repos: ['**', gitlab.com/**], githubTokenSecret: {{ name: mine, key: token }} }}
  - {{ repos: ['bare.test/**'], tokenSecret: {{ name: bare, key: token }} }}
  - {{ repos: ['acme/*'], tokenSecret: {{ name: acme, key: token }} }}"
        ));
        for (name, secret) in [
            ("octo/a", "mine"),
            ("acme/a", "acme"),
            ("gitlab.com/a/b", "gitlab"),
            ("bare.test/a/b", "bare"),
        ] {
            let spec = config.session_for(&repo(name));
            assert_eq!(spec.token_secret.unwrap().name, secret, "{name}");
        }
    }

    #[test]
    fn github_is_not_needed_with_another_host() {
        let config = Config::parse(&format!("{}{HOSTS}", with_app(""))).unwrap();
        assert_eq!(config.session_for(&repo("a/b")).token_secret, None);
    }

    #[test]
    fn the_api_goes_with_the_host() {
        let app = |api_url: Option<&str>| GitHubApp {
            client_id: "a".to_owned(),
            private_key_file: PathBuf::new(),
            api_url: api_url.map(str::to_owned),
        };
        for (host, url) in [
            ("github.com", "https://api.github.com"),
            ("acme.ghe.com", "https://api.acme.ghe.com"),
            ("git.example.test", "https://git.example.test/api/v3"),
        ] {
            assert_eq!(app(None).api_url(host), url);
        }
        assert_eq!(app(Some("http://x/")).api_url(GITHUB), "http://x");
    }

    #[test]
    fn mistakes_in_hosts_are_errors_at_start() {
        let app = "app: { clientId: a, privateKeyFile: /key }";
        for extra in [
            "gitHosts: { gitlab.com: {} }",
            "gitHosts: { gitlab.com: { type: gitea } }",
            "gitHosts: { 'https://gitlab.com': { type: gitlab } }",
            "gitHosts: { github.com: { type: github } }",
            "gitHosts: { 'a.test:8443': { type: github } }",
            "gitHosts: { a.test: { type: gitlab }, A.test: { type: gitlab } }",
            "gitHosts: { a.test: { type: github, app: { clientId: '', privateKeyFile: /key } } }",
            &format!("gitHosts: {{ gitlab.com: {{ type: gitlab, {app} }} }}"),
            &format!(
                "gitHosts: {{ a.test: {{ type: github, tokenSecret: {{ name: a, key: b }}, {app} }} }}"
            ),
            "allowedRepos: ['gitlab.com/a/*']",
            "rules: [{ repos: ['gitlab.com/a/*'] }]",
        ] {
            assert!(
                Config::parse(&format!("{SESSION}{extra}")).is_err(),
                "{extra}"
            );
        }
    }

    #[test]
    fn a_rule_changes_who_gets_docker() {
        use DockerMode::{Always, Never, OnRequest};
        let modes = |mode, rules| {
            let docker = format!("  docker: {{ {mode}image: engine:1, storageSize: 20Gi }}\n");
            let config = config(&format!("{docker}{rules}"));
            ["octo/a", "octo/b"].map(|name| config.session_for(&repo(name)).docker_mode())
        };
        assert_eq!(config("").session.docker_mode(), Never);
        assert_eq!(modes("", ""), [OnRequest, OnRequest]);
        assert_eq!(modes("mode: always, ", ""), [Always, Always]);
        let never = "rules: [{ repos: [octo/a], docker: never }]";
        assert_eq!(modes("", never), [Never, OnRequest]);
        let on_request = "rules: [{ repos: [octo/a], docker: onRequest }]";
        assert_eq!(modes("mode: never, ", on_request), [OnRequest, Never]);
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
    fn skills_can_be_on_another_host() {
        let url = |repo: &str| {
            let skills = format!("  skills: {{ repos: [{{ repo: '{repo}' }}] }}\n");
            Config::parse(&format!("{SESSION}{skills}{HOSTS}"))
                .map(|config| config.session.skills.repos[0].url())
        };
        assert_eq!(
            url("gitlab.com/a/b/c").unwrap(),
            "https://gitlab.com/a/b/c.git"
        );
        assert_eq!(
            url("git@bare.test:a/b").unwrap(),
            "https://bare.test/a/b.git"
        );
        // As it was written: berth doesn't know what is there.
        assert_eq!(url("https://x.test/a/b").unwrap(), "https://x.test/a/b");
        assert!(url("x.test/a/b").is_err());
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
            "{ env: { GITLAB_TOKEN: x } }",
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
            "rules: [{ repos: ['x/*'], docker: always }]",
            "rules: [{ repos: ['x/*'], docker: onRequest }]",
            "rules: [{ repos: ['x/*'], docker: true }]",
        ] {
            assert!(
                Config::parse(&format!("{SESSION}{extra}")).is_err(),
                "{extra}"
            );
        }
    }
}
