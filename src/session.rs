use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

const OWNER_MAX: usize = 39;
const NAME_MAX: usize = 100;
/// Kubernetes adds a hash to the name for a label of at most 63 characters.
const ID_MAX: usize = 52;
const HASH_LEN: usize = 8;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InvalidName {
    #[error("{0:?} is not a GitHub repository; use owner/name")]
    Repo(String),
    #[error("{0:?} is not a valid branch name")]
    Branch(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    owner: String,
    name: String,
}

impl Repo {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl FromStr for Repo {
    type Err = InvalidName;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidName::Repo(value.to_owned());
        let path = ["https://github.com/", "git@github.com:"]
            .iter()
            .find_map(|prefix| value.strip_prefix(prefix))
            .map_or(value, |path| {
                let path = path.strip_suffix('/').unwrap_or(path);
                path.strip_suffix(".git").unwrap_or(path)
            });
        let (owner, name) = path.split_once('/').ok_or_else(invalid)?;
        let owner_ok = (1..=OWNER_MAX).contains(&owner.len())
            && !owner.starts_with('-')
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let name_ok = (1..=NAME_MAX).contains(&name.len())
            && !matches!(name, "." | "..")
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !owner_ok || !name_ok {
            return Err(invalid());
        }
        Ok(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

impl fmt::Display for Repo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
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
    let repo = repo.to_string().to_ascii_lowercase();
    // A repo name can't hold a colon, so no two pairs hash the same text.
    let key = branch.map_or_else(|| repo.clone(), |branch| format!("{repo}:{branch}"));
    let hash = Sha256::digest(key)
        .iter()
        .take(HASH_LEN / 2)
        .fold(String::new(), |hash, byte| format!("{hash}{byte:02x}"));

    let mut slug = String::new();
    for c in repo.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    if slug.starts_with(|c: char| c.is_ascii_digit()) {
        slug.insert_str(0, "s-");
    }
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
        for value in ["octo/harbor", "a/b", "acme-labs/app.web_2", "x/.github"] {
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
        ] {
            assert_eq!(repo(value).to_string(), "octo/harbor", "{value}");
        }
    }

    #[test]
    fn repo_rejects_anything_else() {
        for value in [
            "",
            "harbor",
            "octo/",
            "/harbor",
            "octo/harbor/tree",
            "octo/..",
            "octo/.",
            "-octo/harbor",
            "octo/st onker",
            "octo/$(id)",
            "octo/a;b",
            "octo/a\nb",
            "https://gitlab.com/octo/harbor",
            "https://github.com.evil.test/octo/harbor",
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
        for value in [long.as_str(), "x/.github", "x/_a_", "9/9"] {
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
