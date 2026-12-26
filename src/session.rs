use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

/// The host of a repository that is given as just owner/name.
pub const GITHUB: &str = "github.com";
const OWNER_MAX: usize = 39;
const NAME_MAX: usize = 100;
/// GitLab's limit for each part.
const PART_MAX: usize = 255;
const HOST_MAX: usize = 253;
/// Kubernetes adds a hash to the name for a label of at most 63 characters.
const ID_MAX: usize = 52;
const HASH_LEN: usize = 8;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InvalidName {
    #[error(
        "{0:?} is not a repository; use owner/name for one on github.com, and else its URL or \
         host/group/name"
    )]
    Repo(String),
    #[error("{0:?} is not a valid branch name")]
    Branch(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// In lower case, with the port if it has one of its own.
    host: String,
    /// owner/name, or on GitLab also group/subgroup/name.
    path: String,
}

impl Repo {
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }

    #[must_use]
    pub fn url(&self) -> String {
        format!("https://{}/{}.git", self.host, self.path)
    }

    /// Whether GitHub could have it, where there are no groups in groups.
    #[must_use]
    pub fn is_owner_and_name(&self) -> bool {
        self.path.split('/').count() == 2
    }
}

impl FromStr for Repo {
    type Err = InvalidName;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidName::Repo(value.to_owned());
        let (host, path) = match split_host(value).ok_or_else(invalid)? {
            (None, path) => (GITHUB.to_owned(), path),
            (Some(host), path) => {
                let path = path.strip_suffix('/').unwrap_or(path);
                let path = path.strip_suffix(".git").unwrap_or(path);
                (host_name(host).ok_or_else(invalid)?, path)
            }
        };
        let ok = if host == GITHUB {
            is_github_path(path)
        } else {
            path.contains('/') && path.split('/').all(is_part)
        };
        if !ok {
            return Err(invalid());
        }
        Ok(Self {
            host,
            path: path.to_owned(),
        })
    }
}

/// The host, unless it is left out, and the path.
fn split_host(value: &str) -> Option<(Option<&str>, &str)> {
    let (host, path) = if let Some(url) = value.strip_prefix("https://") {
        url.split_once('/')?
    } else if let Some(url) = value.strip_prefix("ssh://git@") {
        // The port is that of SSH.
        let (host, path) = url.split_once('/')?;
        (host.split(':').next()?, path)
    } else if let Some(address) = value.strip_prefix("git@") {
        address.split_once(':')?
    } else if value.split('/').count() > 2 {
        value.split_once('/')?
    } else {
        return Some((None, value));
    };
    Some((Some(host), path))
}

/// A host as berth writes it, or None if it isn't one.
#[must_use]
pub fn host_name(value: &str) -> Option<String> {
    let host = value.to_ascii_lowercase();
    let host = host.strip_suffix(":443").unwrap_or(&host);
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(name, port)| (name, Some(port)));
    let name_ok = name.len() <= HOST_MAX
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    let port_ok = port.is_none_or(|port| {
        port.chars().all(|c| c.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port > 0)
    });
    (name_ok && port_ok).then(|| host.to_owned())
}

fn is_github_path(path: &str) -> bool {
    let Some((owner, name)) = path.split_once('/') else {
        return false;
    };
    // Accounts that a company manages have an underscore.
    (1..=OWNER_MAX).contains(&owner.len())
        && !owner.starts_with('-')
        && owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        && (1..=NAME_MAX).contains(&name.len())
        && is_plain(name)
}

fn is_part(part: &str) -> bool {
    (1..=PART_MAX).contains(&part.len()) && !part.starts_with('-') && is_plain(part)
}

fn is_plain(name: &str) -> bool {
    !matches!(name, "." | "..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// How berth names it everywhere: without the host when that is github.com.
impl fmt::Display for Repo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host != GITHUB {
            write!(f, "{}/", self.host)?;
        }
        f.write_str(&self.path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch(String);

impl FromStr for Branch {
    type Err = InvalidName;
    /// The rules of `git check-ref-format --branch`.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let forbidden = |c: char| c.is_ascii_control() || " ~^:?*[\\".contains(c);
        let ok = !value.starts_with('-')
            && !value.ends_with('.')
            && value != "@"
            && !value.contains("..")
            && !value.contains("@{")
            && !value.contains(forbidden)
            && value.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && std::path::Path::new(part)
                        .extension()
                        .is_none_or(|ext| ext != "lock")
            });
        if ok {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidName::Branch(value.to_owned()))
        }
    }
}

impl fmt::Display for Branch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[must_use]
pub fn session_id(repo: &Repo, branch: Option<&Branch>) -> String {
    // After its first slash a repo can't hold a colon, so no two pairs hash the
    // same text.
    let key = repo.to_string().to_ascii_lowercase();
    let key = branch.map_or_else(|| key.clone(), |branch| format!("{key}:{branch}"));
    let hash = Sha256::digest(key)
        .iter()
        .take(HASH_LEN / 2)
        .fold(String::new(), |hash, byte| format!("{hash}{byte:02x}"));

    let mut slug = String::new();
    // Without the host, which would leave little room for the rest.
    for c in repo.path.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    // A name has to start with a letter, and a group may start with a dot.
    let slug = slug.trim_start_matches('-');
    let mut slug = if slug.starts_with(|c: char| c.is_ascii_alphabetic()) {
        slug.to_owned()
    } else {
        format!("s-{slug}")
    };
    slug.truncate(ID_MAX - HASH_LEN - 1);
    format!("{}-{hash}", slug.trim_end_matches('-'))
}

/// The name of what runs a session's Docker engine. An id can already be as
/// long as a name may be, so this has only the hash of it. An id never has two
/// hyphens in a row, so no session can have this name.
#[must_use]
pub fn engine_name(id: &str) -> String {
    format!("docker--{}", id.rsplit('-').next().unwrap_or(id))
}

#[cfg(test)]
mod tests {

    use super::*;

    fn repo(value: &str) -> Repo {
        value.parse().unwrap()
    }

    fn branch(value: &str) -> Branch {
        value.parse().unwrap()
    }

    #[test]
    fn repo_accepts_owner_and_name() {
        for value in [
            "octo/harbor",
            "a/b",
            "acme-labs/app.web_2",
            "x/.github",
            "me_acme/a",
        ] {
            assert_eq!(repo(value).to_string(), value);
        }
    }

    #[test]
    fn repo_accepts_a_github_url() {
        for value in [
            "https://github.com/octo/harbor",
            "https://github.com/octo/harbor/",
            "https://github.com/octo/harbor.git",
            "git@github.com:octo/harbor.git",
            "ssh://git@github.com/octo/harbor.git",
            "GitHub.com/octo/harbor",
        ] {
            assert_eq!(repo(value).to_string(), "octo/harbor", "{value}");
        }
    }

    #[test]
    fn a_repo_can_be_on_another_host() {
        for value in [
            "gitlab.com/group/sub/app",
            "https://gitlab.com/group/sub/app",
            "https://GitLab.com/group/sub/app.git/",
            "https://gitlab.com:443/group/sub/app.git",
            "git@gitlab.com:group/sub/app.git",
            "ssh://git@gitlab.com:2222/group/sub/app.git",
        ] {
            let repo = repo(value);
            assert_eq!(repo.to_string(), "gitlab.com/group/sub/app", "{value}");
            assert_eq!((repo.host(), repo.name()), ("gitlab.com", "app"));
            assert_eq!(repo.path(), "group/sub/app");
            assert_eq!(repo.url(), "https://gitlab.com/group/sub/app.git");
            assert_eq!(repo.to_string().parse(), Ok(repo));
        }
        let port = repo("https://git.example.test:8443/a/b");
        assert_eq!(port.to_string(), "git.example.test:8443/a/b");
        assert_eq!(port.to_string().parse(), Ok(port));
    }

    #[test]
    fn a_host_is_one() {
        for host in ["gitlab.com", "git", "a-b.test:8443", "10.0.0.1"] {
            assert_eq!(host_name(host).as_deref(), Some(host));
        }
        for host in [
            "",
            ".",
            "a..b",
            "-a.test",
            "a_b.test",
            "a b",
            "a:",
            "a:x",
            "a:0",
            "a:+1",
            "a:99999",
            "a:1:2",
            "me@a.test",
            "https://a.test",
            "a.test/x",
        ] {
            assert_eq!(host_name(host), None, "{host:?}");
        }
    }

    #[test]
    fn repo_rejects_anything_else() {
        for value in [
            "",
            "harbor",
            "octo/",
            "/harbor",
            "https://github.com/octo/harbor/tree/main",
            "github.com/octo",
            "gitlab.com/a/../b",
            "gitlab.com/a//b",
            "gitlab.com/a/b/-/tree/main",
            "https://gitlab.com/app",
            "https://me:secret@gitlab.com/a/b",
            "http://gitlab.com/a/b",
            "git@gitlab.com/a/b",
            "git@gitlab.com",
            "octo/..",
            "octo/.",
            "-octo/harbor",
            "octo/st onker",
            "octo/$(id)",
            "octo/a;b",
            "octo/a\nb",
            "https://gitlab.com/octo/harbor?x=$(id)",
        ] {
            assert!(value.parse::<Repo>().is_err(), "{value:?}");
        }
    }

    #[test]
    fn repo_rejects_names_longer_than_github_allows() {
        assert!(format!("{}/a", "o".repeat(40)).parse::<Repo>().is_err());
        assert!(format!("o/{}", "a".repeat(101)).parse::<Repo>().is_err());
    }

    #[test]
    fn no_session_can_have_the_name_of_an_engine() {
        for name in ["docker/x", "docker/_", "docker/-", "x--y/z--"] {
            let id = session_id(&repo(name), None);
            assert!(!id.contains("--"), "{id}");
            assert!(engine_name(&id).starts_with("docker--"));
        }
    }

    #[test]
    fn branch_accepts_usual_names() {
        for value in [
            "main",
            "feat/voice-choice",
            "release-1.2",
            "user@fix",
            "x#1",
        ] {
            assert_eq!(branch(value).to_string(), value);
        }
    }

    #[test]
    fn branch_rejects_what_git_rejects_and_options() {
        for value in [
            "",
            "-b",
            "--upload-pack=x",
            "a..b",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[",
            "a\\b",
            "/a",
            "a/",
            "a//b",
            ".a",
            "a/.b",
            "a.",
            "a.lock",
            "a.lock/b",
            "a@{1}",
            "@",
            "a\nb",
        ] {
            assert!(value.parse::<Branch>().is_err(), "{value:?}");
        }
    }

    #[test]
    fn session_id_is_readable_and_stable() {
        let id = session_id(&repo("octo/harbor"), None);
        assert!(id.starts_with("octo-harbor-"), "{id}");
        assert_eq!(id, session_id(&repo("octo/harbor"), None));
    }

    #[test]
    fn session_ids_on_github_stay_as_they_are() {
        // Sessions that run while berth is upgraded are found by these.
        let main = branch("main");
        assert_eq!(
            session_id(&repo("octo/harbor"), None),
            "octo-harbor-8e7b731e"
        );
        assert_eq!(
            session_id(&repo("octo/harbor"), Some(&main)),
            "octo-harbor-532ffa66"
        );
    }

    #[test]
    fn session_id_differs_between_hosts() {
        let [here, there] = ["octo/harbor", "gitlab.com/octo/harbor"].map(|name| {
            let id = session_id(&repo(name), None);
            assert!(id.starts_with("octo-harbor-"), "{id}");
            id
        });
        assert_ne!(here, there);
    }

    #[test]
    fn session_id_ignores_the_case_of_the_repo_like_github() {
        assert_eq!(
            session_id(&repo("Octo/Harbor"), None),
            session_id(&repo("octo/harbor"), None)
        );
    }

    #[test]
    fn session_id_differs_where_the_slug_would_not() {
        let ids = [
            session_id(&repo("a/b-c"), None),
            session_id(&repo("a-b/c"), None),
            session_id(&repo("a/b_c"), None),
            session_id(&repo("a/b-c"), Some(&branch("main"))),
            session_id(&repo("a/b-c"), Some(&branch("Main"))),
        ];
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
    }

    #[test]
    fn session_id_is_a_valid_stateful_set_name() {
        let long = format!("{}/{}", "o".repeat(39), "a".repeat(100));
        for value in [
            long.as_str(),
            "x/.github",
            "x/_a_",
            "9/9",
            "_/_",
            "gitlab.com/_team/app",
            "gitlab.com/.team/app",
            "gitlab.com/_9/app",
            "gitlab.com/_/_",
        ] {
            let id = session_id(&repo(value), None);
            assert!(id.len() <= 52, "{id}");
            assert!(id.starts_with(|c: char| c.is_ascii_lowercase()), "{id}");
            assert!(!id.ends_with('-') && !id.contains("--"), "{id}");
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{id}"
            );
        }
    }
}
