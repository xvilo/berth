//! Sessions whose GitHub tokens berth makes with its App.

use serde_json::json;

use super::*;
use crate::fake::Fake;
use crate::fake::github::{CLIENT_ID, FakeGitHub, KEY_FILE};

const HOUR: Duration = Duration::from_hours(1);
const NEARLY_OVER: Duration = Duration::from_mins(10);

struct World {
    kube: Fake,
    github: FakeGitHub,
    sessions: Sessions,
}

impl World {
    async fn new() -> Self {
        let kube = Fake::default();
        let github = FakeGitHub::start(&["octo/a", "octo/b", "acme-labs/app"]).await;
        let sessions = berth(&kube, &github);
        Self {
            kube,
            github,
            sessions,
        }
    }

    async fn start(&self, repo: &str, access: Access) -> Result<Session, Error> {
        let repo = repo.parse().unwrap();
        self.sessions.start(&repo, None, access, false).await
    }

    fn restart_berth(&mut self) {
        self.sessions = berth(&self.kube, &self.github);
    }

    fn work_in_session(&self, unsaved: &[&str]) {
        self.kube.put_report(Report {
            state: State::Connected,
            message: None,
            link: None,
            unsaved: unsaved.iter().map(ToString::to_string).collect(),
        });
    }
}

fn berth(kube: &Fake, github: &FakeGitHub) -> Sessions {
    let config = format!(
        "
allowedRepos: ['octo/*', 'acme-labs/*']
maxSessions: 2
session:
  image: session:1
  loginClaim: berth-login
  githubApp: {{ clientId: {CLIENT_ID}, privateKeyFile: {KEY_FILE}, apiUrl: '{}' }}
  volumeSize: 20Gi
rules: [{{ repos: ['acme-labs/*'], githubTokenSecret: {{ name: acme, key: pat }} }}]
",
        github.url
    );
    let config = Config::parse(&config).unwrap();
    Sessions::new(config, kube.client(), "berth", Arc::new(kube.clone())).unwrap()
}

#[tokio::test]
async fn start_gives_the_session_a_token_of_its_own() {
    let world = World::new().await;
    let a = world.start("octo/a", Access::Write).await.unwrap();
    let b = world.start("octo/b", Access::Read).await.unwrap();
    assert_eq!(world.kube.token(&a.id).as_deref(), Some("ghs_0"));
    assert_eq!(world.kube.token(&b.id).as_deref(), Some("ghs_1"));
    assert_eq!(a.access, Some(Access::Write));
    assert_eq!(b.access, Some(Access::Read));
    let minted = world.github.minted();
    assert_eq!(minted[0]["repositories"], json!(["a"]));
    assert_eq!(minted[1]["permissions"]["contents"], "read");
}

#[tokio::test]
async fn nothing_is_made_for_a_repo_without_the_app() {
    let world = World::new().await;
    let result = world.start("octo/elsewhere", Access::Write).await;
    assert!(
        matches!(
            result,
            Err(Error::GitHub(crate::github::Error::NotInstalled(_)))
        ),
        "{result:?}"
    );
    assert_eq!(world.kube.count(), 0);
}

#[tokio::test]
async fn a_token_is_revoked_when_the_session_cannot_be_made() {
    let world = World::new().await;
    world.kube.refuse(&["statefulsets"]);
    let result = world.start("octo/a", Access::Write).await;
    assert!(matches!(result, Err(Error::Kube(_))), "{result:?}");
    assert_eq!(world.github.revoked(), ["ghs_0"]);
}

#[tokio::test]
async fn a_session_without_its_token_is_removed_again() {
    let world = World::new().await;
    world.kube.refuse(&["secrets"]);
    let result = world.start("octo/a", Access::Write).await;
    assert!(matches!(result, Err(Error::Kube(_))), "{result:?}");
    assert_eq!(world.kube.count(), 0);
    assert_eq!(world.github.revoked(), ["ghs_0"]);
}

#[tokio::test]
async fn no_token_is_made_beyond_the_limit() {
    let world = World::new().await;
    world.start("octo/a", Access::Write).await.unwrap();
    world.start("octo/b", Access::Write).await.unwrap();
    let result = world.start("octo/c", Access::Write).await;
    assert!(matches!(result, Err(Error::LimitReached(2))), "{result:?}");
    assert_eq!(world.github.minted().len(), 2);
}

#[tokio::test]
async fn an_existing_session_keeps_the_access_it_has() {
    let world = World::new().await;
    let id = world.start("octo/a", Access::Read).await.unwrap().id;
    let again = world.start("octo/a", Access::Write).await.unwrap();
    assert_eq!(again.access, Some(Access::Read));
    assert_eq!(world.github.minted().len(), 1);
    assert_eq!(
        world.sessions.list().await.unwrap()[0].access,
        Some(Access::Read)
    );
    let status = world.sessions.status(&id).await.unwrap();
    assert_eq!(status.session.access, Some(Access::Read));
}

#[tokio::test]
async fn a_fixed_token_cannot_be_limited_to_reading() {
    let world = World::new().await;
    let refused = |result| matches!(result, Err(Error::AccessNotLimited(_)));
    assert!(refused(world.start("acme-labs/app", Access::Read).await));
    assert_eq!(world.kube.count(), 0);

    let session = world.start("acme-labs/app", Access::Write).await.unwrap();
    assert_eq!(session.access, None);
    assert_eq!(world.kube.token(&session.id), None);
    assert!(refused(world.start("acme-labs/app", Access::Read).await));

    world.sessions.renew_tokens().await;
    assert_eq!(world.github.minted().len(), 0);
}

#[tokio::test]
async fn only_tokens_that_are_nearly_over_are_renewed() {
    let world = World::new().await;
    let a = world.start("octo/a", Access::Write).await.unwrap().id;
    world.github.tokens_last(NEARLY_OVER);
    let b = world.start("octo/b", Access::Read).await.unwrap().id;
    world.github.tokens_last(HOUR);
    world.sessions.renew_tokens().await;
    world.sessions.renew_tokens().await;
    assert_eq!(world.kube.token(&a).as_deref(), Some("ghs_0"));
    assert_eq!(world.kube.token(&b).as_deref(), Some("ghs_2"));
    let minted = world.github.minted();
    assert_eq!(minted.len(), 3);
    assert_eq!(minted[2], minted[1]);
    // The pod may take a minute to see the new one.
    assert_eq!(world.github.revoked().len(), 0);
}

#[tokio::test]
async fn all_tokens_are_renewed_after_berth_restarts() {
    let mut world = World::new().await;
    let a = world.start("octo/a", Access::Write).await.unwrap().id;
    let b = world.start("octo/b", Access::Read).await.unwrap().id;
    world.restart_berth();
    world.sessions.renew_tokens().await;
    let mut tokens = [&a, &b].map(|id| world.kube.token(id).unwrap());
    tokens.sort();
    assert_eq!(tokens, ["ghs_2", "ghs_3"]);
}

#[tokio::test]
async fn a_failed_renewal_does_not_stop_the_others_and_is_tried_again() {
    let mut world = World::new().await;
    let a = world.start("octo/a", Access::Write).await.unwrap().id;
    let b = world.start("octo/b", Access::Write).await.unwrap().id;
    world.restart_berth();
    world.github.fail_for(&["octo/a"]);
    world.sessions.renew_tokens().await;
    assert_eq!(world.kube.token(&a).as_deref(), Some("ghs_0"));
    assert_eq!(world.kube.token(&b).as_deref(), Some("ghs_2"));
    world.github.fail_for(&[]);
    world.sessions.renew_tokens().await;
    assert_eq!(world.kube.token(&a).as_deref(), Some("ghs_3"));
    assert_eq!(world.kube.token(&b).as_deref(), Some("ghs_2"));
}

#[tokio::test]
async fn a_token_that_cannot_be_stored_is_revoked_and_made_again() {
    let mut world = World::new().await;
    let a = world.start("octo/a", Access::Write).await.unwrap().id;
    world.restart_berth();
    world.kube.refuse(&["secrets"]);
    world.sessions.renew_tokens().await;
    assert_eq!(world.github.revoked(), ["ghs_1"]);
    world.kube.refuse(&[]);
    world.kube.drop_secrets();
    world.sessions.renew_tokens().await;
    assert_eq!(world.kube.token(&a).as_deref(), Some("ghs_2"));
}

#[tokio::test]
async fn stop_revokes_every_token_the_session_still_has() {
    let world = World::new().await;
    world.github.tokens_last(NEARLY_OVER);
    let id = world.start("octo/a", Access::Write).await.unwrap().id;
    world.github.tokens_last(HOUR);
    world.sessions.renew_tokens().await;

    world.work_in_session(&["1 unpushed commit"]);
    assert!(world.sessions.stop(&id, false).await.is_err());
    assert_eq!(world.github.revoked().len(), 0);

    world.work_in_session(&[]);
    world.sessions.stop(&id, false).await.unwrap();
    assert_eq!(world.github.revoked(), ["ghs_0", "ghs_1"]);
    assert_eq!(world.kube.token(&id), None);
}

#[tokio::test]
async fn a_failed_revoke_does_not_hold_up_a_stop() {
    let world = World::new().await;
    let id = world.start("octo/a", Access::Write).await.unwrap().id;
    world.github.fail_to_revoke();
    world.sessions.stop(&id, true).await.unwrap();
    assert_eq!(world.kube.count(), 0);
}

#[tokio::test]
async fn a_session_removed_behind_berths_back_loses_its_token() {
    let world = World::new().await;
    let id = world.start("octo/a", Access::Write).await.unwrap().id;
    world.start("octo/b", Access::Write).await.unwrap();
    let mut set = world.kube.set(&id).unwrap();
    set["metadata"]["deletionTimestamp"] = "2026-12-26T11:00:00Z".into();
    world.kube.put_set(&id, set);
    world.sessions.renew_tokens().await;
    world.sessions.renew_tokens().await;
    assert_eq!(world.github.revoked(), ["ghs_0"]);
    assert_eq!(world.github.minted().len(), 2);
}

#[tokio::test]
async fn no_error_shows_a_token() {
    let world = World::new().await;
    world.kube.refuse(&["secrets"]);
    let err = world.start("octo/a", Access::Write).await.unwrap_err();
    assert!(!format!("{err} {err:?}").contains("ghs_"), "{err:?}");
}

/// An App on github.com and another on a server of a company, and GitLab with a
/// fixed token.
fn berth_on_three(kube: &Fake, github: &FakeGitHub, company: &FakeGitHub) -> Sessions {
    let app = |url: &str| {
        format!("{{ clientId: {CLIENT_ID}, privateKeyFile: {KEY_FILE}, apiUrl: '{url}' }}")
    };
    let config = format!(
        "
allowedRepos: ['octo/*', 'git.test/octo/*', 'gitlab.com/**', 'bare.test/**']
session:
  image: session:1
  loginClaim: berth-login
  githubApp: {}
  volumeSize: 20Gi
gitHosts:
  git.test: {{ type: github, app: {} }}
  gitlab.com: {{ type: gitlab, tokenSecret: {{ name: gitlab, key: token }} }}
  bare.test: {{ type: gitlab }}
",
        app(&github.url),
        app(&company.url)
    );
    let config = Config::parse(&config).unwrap();
    Sessions::new(config, kube.client(), "berth", Arc::new(kube.clone())).unwrap()
}

#[tokio::test]
async fn each_host_has_its_own_app() {
    let kube = Fake::default();
    let github = FakeGitHub::start(&["octo/a"]).await;
    let company = FakeGitHub::start(&["octo/b", "octo/a"]).await;
    let mut sessions = berth_on_three(&kube, &github, &company);
    let mut ids = Vec::new();
    for name in ["octo/a", "git.test/octo/a"] {
        let repo = name.parse().unwrap();
        let session = sessions
            .start(&repo, None, Access::Write, false)
            .await
            .unwrap();
        assert_eq!(session.repo, name);
        ids.push(session.id);
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!((github.minted().len(), company.minted().len()), (1, 1));
    // A server may not know the version that github.com has.
    assert!(github.version().is_some());
    assert_eq!(company.version(), None);

    sessions = berth_on_three(&kube, &github, &company);
    sessions.renew_tokens().await;
    assert_eq!((github.minted().len(), company.minted().len()), (2, 2));

    sessions.stop(&ids[1], true).await.unwrap();
    assert_eq!(company.revoked(), ["ghs_1"]);
    assert_eq!(github.revoked().len(), 0);
}

#[tokio::test]
async fn a_host_without_an_app_uses_its_fixed_token() {
    let kube = Fake::default();
    let github = FakeGitHub::start(&[]).await;
    let sessions = berth_on_three(&kube, &github, &github);
    let start = |name: &str, access| {
        let repo: Repo = name.parse().unwrap();
        let sessions = &sessions;
        async move { sessions.start(&repo, None, access, false).await }
    };
    let session = start("gitlab.com/a/b/c", Access::Write).await.unwrap();
    assert_eq!(
        (session.repo.as_str(), session.access),
        ("gitlab.com/a/b/c", None)
    );

    let result = start("gitlab.com/a/d", Access::Read).await;
    assert!(
        matches!(result, Err(Error::AccessNotLimited(_))),
        "{result:?}"
    );
    let result = start("git.test/octo/sub/a", Access::Write).await;
    assert!(matches!(result, Err(Error::InvalidName(_))), "{result:?}");
    let result = start("bare.test/a/b", Access::Write).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "berth has no token for a/b on bare.test"
    );
    let result = start("group/sub/app", Access::Write).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "berth doesn't know the host of group/sub/app; \
         it knows github.com, bare.test, git.test, gitlab.com"
    );
    assert_eq!(kube.count(), 1);
    assert_eq!(github.minted().len(), 0);
}
