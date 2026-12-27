use serde_json::{Value, json};

use super::*;
use crate::fake::Fake;
use crate::session::engine_name;

const REFUSAL: &str = "berth: this pod has no user namespace of its own";

const RULES: &str = "
  docker: { image: engine:1, storageSize: 20Gi }
";

fn sessions(fake: &Fake) -> Sessions {
    sessions_with(fake, RULES)
}

fn sessions_with(fake: &Fake, rules: &str) -> Sessions {
    let config = Config::parse(&format!(
        "
allowedRepos: ['octo/*']
maxSessions: 2
session:
  image: session:1
  loginClaim: berth-login
  githubTokenSecret: {{ name: github, key: token }}
  volumeSize: 20Gi{rules}"
    ))
    .unwrap();
    Sessions::new(config, fake.client(), "berth", Arc::new(fake.clone())).unwrap()
}

async fn try_start(sessions: &Sessions, repo: &str, docker: bool) -> Result<Session, Error> {
    let repo = repo.parse().unwrap();
    sessions.start(&repo, None, Access::Write, docker).await
}

/// Starts a session with Docker.
async fn start(sessions: &Sessions, repo: &str) -> String {
    try_start(sessions, repo, true).await.unwrap().id
}

fn ready() -> Value {
    json!({ "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] })
}

fn waiting(reason: &str) -> Value {
    json!({
        "phase": "Pending",
        "containerStatuses": [{
            "name": "docker", "ready": false, "restartCount": 0, "image": "", "imageID": "",
            "state": { "waiting": { "reason": reason } }, "lastState": {},
        }],
    })
}

#[tokio::test]
async fn only_a_session_with_docker_gets_an_engine() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let without = try_start(&sessions, "octo/plain", false).await.unwrap().id;
    assert_eq!(fake.count(), 1);
    assert_eq!(sessions.status(&without).await.unwrap().docker, None);
    sessions.check_engines().await.unwrap();
    assert_eq!(fake.count(), 1);

    let with = start(&sessions, "octo/harbor").await;
    let engine = fake.set(&engine_name(&with)).unwrap();
    let owner = &engine["metadata"]["ownerReferences"][0];
    assert_eq!(owner["uid"], format!("uid-of-{with}"));
}

#[tokio::test]
async fn the_settings_go_before_what_is_asked() {
    let always = RULES.replace("{ image", "{ mode: always, image");
    let never = RULES.replace("{ image", "{ mode: never, image");
    // What there is with and without asking for Docker: sets, or a refusal.
    for (settings, asked, not_asked) in [
        (RULES, Some(2), 1),
        (&always, Some(2), 2),
        (&never, None, 1),
        ("", None, 1),
    ] {
        let fake = Fake::default();
        let started = try_start(&sessions_with(&fake, settings), "octo/harbor", true).await;
        if let Some(sets) = asked {
            assert_eq!(fake.count(), sets, "{settings}");
        } else {
            assert!(matches!(started, Err(Error::DockerNotAllowed(_))));
            assert_eq!(fake.count(), 0);
        }
        let fake = Fake::default();
        let started = try_start(&sessions_with(&fake, settings), "octo/harbor", false).await;
        started.unwrap();
        assert_eq!(fake.count(), not_asked, "{settings}");
    }
}

#[tokio::test]
async fn a_running_session_is_not_returned_without_the_docker_that_was_asked() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let without = try_start(&sessions, "octo/plain", false).await.unwrap().id;
    let refused = try_start(&sessions, "octo/plain", true).await;
    assert!(matches!(refused, Err(Error::WithoutDocker(id)) if id == without));
    assert_eq!(fake.count(), 1);

    let with = start(&sessions, "octo/harbor").await;
    assert_eq!(start(&sessions, "octo/harbor").await, with);
    let again = try_start(&sessions, "octo/harbor", false).await.unwrap();
    assert_eq!(again.id, with);

    let never = sessions_with(&fake, &RULES.replace("{ image", "{ mode: never, image"));
    let refused = try_start(&never, "octo/plain", true).await;
    assert!(matches!(refused, Err(Error::DockerNotAllowed(_))));
    assert_eq!(start(&never, "octo/harbor").await, with);
}

#[tokio::test]
async fn an_engine_is_not_a_session() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    // Two sessions are allowed, so the first engine didn't count as one.
    start(&sessions, "octo/ship").await;
    assert_eq!(fake.count(), 4);
    assert_eq!(sessions.list().await.unwrap().len(), 2);
    let engine = engine_name(&id);
    let stopped = sessions.stop(&engine, true).await;
    assert!(matches!(stopped, Err(Error::NotFound(_))), "{stopped:?}");
    assert!(matches!(
        sessions.status(&engine).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn an_engine_goes_with_its_session() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    sessions.stop(&id, true).await.unwrap();
    sessions.check_engines().await.unwrap();
    assert_eq!(fake.count(), 0);
}

#[tokio::test]
async fn a_missing_engine_is_started_once() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    let engine = engine_name(&id);
    fake.drop_set(&engine);
    sessions.check_engines().await.unwrap();
    assert!(fake.set(&engine).is_some());
    sessions.check_engines().await.unwrap();
    assert_eq!(fake.count(), 2);
    assert_eq!(fake.deletes(), Vec::<Value>::new());
}

#[tokio::test]
async fn an_engine_that_holds_the_volume_on_another_node_makes_way() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    let engine = engine_name(&id);
    fake.put_pod(&id, &json!({}));
    fake.put_engine_pod(&engine, &ready());
    fake.place(&pod_name(&engine), "a");
    // A pod that has no node yet may still come to this one.
    sessions.check_engines().await.unwrap();
    fake.place(&pod_name(&id), "a");
    sessions.check_engines().await.unwrap();
    assert_eq!(fake.deletes(), Vec::<Value>::new());

    fake.place(&pod_name(&id), "b");
    sessions.check_engines().await.unwrap();
    assert!(fake.set(&engine).is_none());
    assert!(fake.set(&id).is_some());
    sessions.check_engines().await.unwrap();
    assert!(fake.set(&engine).is_some());
}

#[tokio::test]
async fn status_says_where_to_look_when_the_engine_does_not_come() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    let engine = engine_name(&id);
    let docker = async || sessions.status(&id).await.unwrap().docker.unwrap();
    let points_at_kubernetes = |docker: &Docker| {
        let message = docker.message.as_deref().unwrap_or_default();
        docker.state == DockerState::Starting && message.contains(&format!("pod/{engine}-0"))
    };

    // Made hours ago, and never got a pod: refused by a Pod Security Standard.
    let refused = docker().await;
    assert!(points_at_kubernetes(&refused), "{refused:?}");
    // A node without user namespaces.
    let mut creating = waiting("ContainerCreating");
    fake.put_engine_pod(&engine, &creating);
    let stuck = docker().await;
    assert!(points_at_kubernetes(&stuck), "{stuck:?}");
    // One that runs only has to get ready.
    creating["containerStatuses"][0]["state"] = json!({ "running": {} });
    fake.put_engine_pod(&engine, &creating);
    assert_eq!(docker().await.message, None);

    let mut set = fake.set(&engine).unwrap();
    set["metadata"]["creationTimestamp"] = "2100-01-01T00:00:00Z".into();
    fake.put_set(&engine, set);
    fake.put_engine_pod(&engine, &waiting("ContainerCreating"));
    assert_eq!(docker().await.message, None);

    fake.drop_set(&engine);
    let missing = docker().await.message.unwrap();
    assert!(missing.contains("no engine"), "{missing}");
}

#[tokio::test]
async fn status_does_not_promise_an_engine_that_will_not_come() {
    let fake = Fake::default();
    let id = start(&sessions(&fake), "octo/harbor").await;
    fake.drop_set(&engine_name(&id));

    // berth was started again, with settings that have no Docker any more.
    for settings in ["", &RULES.replace("{ image", "{ mode: never, image")] {
        let without = sessions_with(&fake, settings);
        without.check_engines().await.unwrap();
        assert!(fake.set(&engine_name(&id)).is_none());
        let docker = without.status(&id).await.unwrap().docker.unwrap();
        let message = docker.message.unwrap();
        assert!(message.contains("no longer"), "{message}");
    }

    let mut set = fake.set(&id).unwrap();
    set["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    fake.put_set(&id, set);
    let stopping = sessions(&fake).status(&id).await.unwrap();
    assert_eq!(stopping.docker.unwrap().message, None);
}

#[tokio::test]
async fn status_tells_how_docker_is_doing() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    let engine = engine_name(&id);
    let docker = async || sessions.status(&id).await.unwrap().docker.unwrap();
    assert_eq!(docker().await.state, DockerState::Starting);
    fake.put_engine_pod(&engine, &ready());
    assert_eq!(docker().await.state, DockerState::Ready);
    let mut crashing = json!({
        "phase": "Running",
        "containerStatuses": [{
            "name": "docker", "ready": false, "restartCount": 3, "image": "", "imageID": "",
            "state": { "waiting": { "reason": "CrashLoopBackOff", "message": "back-off" } },
            "lastState": { "terminated": {
                "exitCode": 1, "reason": "Error", "message": format!("{REFUSAL}\n"),
            } },
        }],
    });
    fake.put_engine_pod(&engine, &crashing);
    let failed = docker().await;
    assert_eq!(failed.state, DockerState::Failed);
    assert_eq!(failed.message.as_deref(), Some(REFUSAL));

    crashing["containerStatuses"][0]["lastState"] = json!({ "terminated": {
        "exitCode": 137, "reason": "OOMKilled", "message": "level=info msg=\"API listen\"",
    } });
    fake.put_engine_pod(&engine, &crashing);
    let failed = docker().await;
    assert_eq!(failed.state, DockerState::Failed);
    let message = failed.message.unwrap();
    assert!(message.contains("memory"), "{message}");

    // The engine is soon back, but not the containers it had.
    crashing["conditions"] = ready()["conditions"].clone();
    crashing["containerStatuses"][0]["state"] = json!({ "running": {} });
    fake.put_engine_pod(&engine, &crashing);
    let back = docker().await;
    assert_eq!(back.state, DockerState::Ready);
    assert_eq!(back.message, Some(message));
}
