use serde_json::{Value, json};

use super::*;
use crate::fake::Fake;
use crate::session::session_id;

fn sessions(fake: &Fake) -> Sessions {
    let config = Config::parse(
        "
allowedRepos: ['octo/*']
maxSessions: 2
session:
  image: session:1
  loginClaim: berth-login
  githubTokenSecret: { name: github, key: token }
  volumeSize: 20Gi
",
    )
    .unwrap();
    Sessions::new(config, fake.client(), "berth", Arc::new(fake.clone())).unwrap()
}

fn repo(value: &str) -> Repo {
    value.parse().unwrap()
}

fn ready() -> Value {
    json!({
        "phase": "Running",
        "conditions": [{ "type": "Ready", "status": "True" }],
        "containerStatuses": [running(true)],
    })
}

fn running(ready: bool) -> Value {
    json!({
        "name": "session", "ready": ready, "restartCount": 0, "image": "", "imageID": "",
        "state": { "running": {} },
    })
}

fn waiting(reason: &str) -> Value {
    json!({
        "phase": "Pending",
        "containerStatuses": [{
            "name": "session", "ready": false, "restartCount": 0, "image": "", "imageID": "",
            "state": { "waiting": { "reason": reason, "message": "details" } },
        }],
    })
}

fn report(unsaved: &[&str]) -> Report {
    Report {
        state: State::Connected,
        message: None,
        link: Some("https://claude.ai/code/x".to_owned()),
        unsaved: unsaved.iter().map(ToString::to_string).collect(),
    }
}

#[tokio::test]
async fn start_creates_a_session() {
    let fake = Fake::default();
    let session = sessions(&fake)
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap();
    assert_eq!(session.repo, "octo/harbor");
    assert_eq!(session.state, State::Starting);
    assert_eq!(session.created_at.as_deref(), Some("2026-12-26T10:00:00Z"));
    assert!(fake.set(&session.id).is_some());
}

#[tokio::test]
async fn start_refuses_a_repo_that_is_not_allowed() {
    let fake = Fake::default();
    let result = sessions(&fake)
        .start(&repo("evil/harbor"), None, Access::Write, false)
        .await;
    assert!(matches!(result, Err(Error::NotAllowed(_))), "{result:?}");
    assert_eq!(fake.count(), 0);
}

#[tokio::test]
async fn starting_twice_returns_the_same_session() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let first = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap();
    fake.put_pod(&first.id, &ready());
    let second = sessions
        .start(&repo("octo/Harbor"), None, Access::Write, false)
        .await
        .unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.state, State::Connected);
    assert_eq!(fake.count(), 1);
}

#[tokio::test]
async fn an_existing_session_is_returned_even_at_the_limit() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    sessions
        .start(&repo("octo/a"), None, Access::Write, false)
        .await
        .unwrap();
    sessions
        .start(&repo("octo/b"), None, Access::Write, false)
        .await
        .unwrap();
    assert!(
        sessions
            .start(&repo("octo/a"), None, Access::Write, false)
            .await
            .is_ok()
    );
    let third = sessions
        .start(&repo("octo/c"), None, Access::Write, false)
        .await;
    assert!(matches!(third, Err(Error::LimitReached(2))), "{third:?}");
}

#[tokio::test]
async fn simultaneous_starts_stay_within_the_limit() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let repos = ["octo/a", "octo/b", "octo/c", "octo/d"].map(repo);
    futures_util::future::join_all(
        repos
            .iter()
            .map(|repo| sessions.start(repo, None, Access::Write, false)),
    )
    .await;
    assert_eq!(fake.count(), 2);
}

#[tokio::test]
async fn start_waits_for_the_old_volume_to_be_gone() {
    let fake = Fake::default();
    let id = session_id(&repo("octo/harbor"), None);
    fake.put_claim(&format!("home-{id}-0"));
    let result = sessions(&fake)
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await;
    assert!(matches!(result, Err(Error::StillStopping(_))), "{result:?}");
    assert_eq!(fake.count(), 0);
}

#[tokio::test]
async fn start_does_not_return_a_session_that_is_going_away() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    let mut set = fake.set(&id).unwrap();
    set["metadata"]["deletionTimestamp"] = "2026-12-26T11:00:00Z".into();
    fake.put_set(&id, set);
    let result = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await;
    assert!(matches!(result, Err(Error::StillStopping(_))), "{result:?}");
    assert_eq!(sessions.list().await.unwrap()[0].state, State::Stopping);
}

#[tokio::test]
async fn list_leaves_out_other_stateful_sets() {
    let fake = Fake::default();
    fake.put_set("database", json!({ "metadata": { "name": "database" } }));
    let sessions = sessions(&fake);
    let branch = "feat/x".parse().unwrap();
    let id = sessions
        .start(&repo("octo/harbor"), Some(&branch), Access::Write, false)
        .await
        .unwrap()
        .id;
    fake.put_pod(&id, &ready());
    let list = sessions.list().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].branch.as_deref(), Some("feat/x"));
    assert_eq!(list[0].state, State::Connected);
}

#[tokio::test]
async fn status_and_stop_do_not_touch_other_stateful_sets() {
    let fake = Fake::default();
    fake.put_set("database", json!({ "metadata": { "name": "database" } }));
    let sessions = sessions(&fake);
    for id in ["database", "nothing"] {
        assert!(matches!(sessions.status(id).await, Err(Error::NotFound(_))));
        assert!(matches!(
            sessions.stop(id, true).await,
            Err(Error::NotFound(_))
        ));
    }
    assert_eq!(fake.count(), 1);
}

#[tokio::test]
async fn status_adds_what_the_pod_reports() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    fake.put_pod(
        &id,
        &json!({ "phase": "Running", "containerStatuses": [running(false)] }),
    );
    fake.put_report(Report {
        state: State::WaitingForLogin,
        ..report(&["2 files"])
    });
    let status = sessions.status(&id).await.unwrap();
    assert_eq!(status.session.state, State::WaitingForLogin);
    assert_eq!(
        status.session.link.as_deref(),
        Some("https://claude.ai/code/x")
    );
    assert_eq!(status.unsaved_work, ["2 files"]);
    assert_eq!(status.log, ["one", "two"]);
}

#[tokio::test]
async fn every_tool_says_why_a_session_failed() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let harbor = repo("octo/harbor");
    let start = || sessions.start(&harbor, None, Access::Write, false);
    let id = start().await.unwrap().id;
    let running = json!({ "phase": "Running", "containerStatuses": [running(false)] });
    fake.put_pod(&id, &running);
    let message = Some("claude.ai refused".to_owned());
    fake.put_report(Report {
        state: State::Failed,
        message: message.clone(),
        link: None,
        ..report(&[])
    });
    for session in [
        sessions.status(&id).await.unwrap().session,
        sessions.list().await.unwrap().remove(0),
        start().await.unwrap(),
    ] {
        assert_eq!(
            (session.state, session.message),
            (State::Failed, message.clone())
        );
    }
}

#[test]
fn a_report_of_an_older_session_has_no_message() {
    let older = r#"{ "state": "connected", "link": null, "unsaved": [] }"#;
    let report: Report = serde_json::from_str(older).unwrap();
    assert_eq!(report.message, None);
}

#[tokio::test]
async fn status_works_before_there_is_a_pod() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    let status = sessions.status(&id).await.unwrap();
    assert_eq!(status.session.state, State::Starting);
    assert_eq!(status.log, Vec::<String>::new());
}

#[tokio::test]
async fn stop_refuses_to_lose_work() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    fake.put_pod(&id, &ready());
    fake.put_report(report(&["1 unpushed commit"]));
    let result = sessions.stop(&id, false).await;
    assert!(
        matches!(result, Err(Error::UnsavedWork { .. })),
        "{result:?}"
    );
    assert_eq!(fake.count(), 1);
}

#[tokio::test]
async fn stop_refuses_when_it_cannot_check() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    let result = sessions.stop(&id, false).await;
    assert!(matches!(result, Err(Error::Unchecked { .. })), "{result:?}");
    assert_eq!(fake.count(), 1);
}

#[tokio::test]
async fn stop_removes_a_clean_session_after_its_pod() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    fake.put_pod(&id, &ready());
    fake.put_report(report(&[]));
    sessions.stop(&id, false).await.unwrap();
    assert_eq!(fake.count(), 0);
    assert_eq!(fake.deletes()[0]["propagationPolicy"], "Foreground");
}

#[tokio::test]
async fn stop_can_discard_work() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/harbor"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    fake.put_report(report(&["1 unpushed commit"]));
    sessions.stop(&id, true).await.unwrap();
    assert_eq!(fake.count(), 0);
}

fn state_of(status: &Value) -> (State, Option<String>) {
    let pod: Pod = serde_json::from_value(json!({ "metadata": {}, "status": status })).unwrap();
    pod_state(Some(&pod))
}

#[test]
fn a_pod_that_cannot_run_has_failed() {
    for reason in [
        "ImagePullBackOff",
        "ErrImagePull",
        "CrashLoopBackOff",
        "CreateContainerConfigError",
    ] {
        let (state, message) = state_of(&waiting(reason));
        assert_eq!(state, State::Failed, "{reason}");
        assert_eq!(message, Some(format!("{reason}: details")));
    }
}

#[test]
fn a_pod_on_its_way_is_starting() {
    assert_eq!(pod_state(None), (State::Starting, None));
    assert_eq!(state_of(&waiting("ContainerCreating")).0, State::Starting);
    assert_eq!(
        state_of(&json!({ "containerStatuses": [running(false)] })).0,
        State::Starting
    );
}

#[test]
fn a_pod_without_a_node_says_why() {
    let status = json!({
        "phase": "Pending",
        "conditions": [{ "type": "PodScheduled", "status": "False", "message": "no memory" }],
    });
    assert_eq!(
        state_of(&status),
        (State::Starting, Some("no memory".to_owned()))
    );
}

#[tokio::test]
async fn a_session_that_is_going_away_does_not_count_toward_the_limit() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    sessions
        .start(&repo("octo/a"), None, Access::Write, false)
        .await
        .unwrap();
    let id = sessions
        .start(&repo("octo/b"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    let mut set = fake.set(&id).unwrap();
    set["metadata"]["deletionTimestamp"] = "2026-12-26T11:00:00Z".into();
    fake.put_set(&id, set);
    assert!(
        sessions
            .start(&repo("octo/c"), None, Access::Write, false)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_id_cannot_point_at_another_api_path() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = sessions
        .start(&repo("octo/a"), None, Access::Write, false)
        .await
        .unwrap()
        .id;
    for id in [
        "",
        "../statefulsets",
        &format!("{id}?x=1"),
        &format!("x/../{id}"),
        &format!("{id}/"),
    ] {
        let status = sessions.status(id).await;
        assert!(
            matches!(status, Err(Error::NotFound(_))),
            "{id:?}: {status:?}"
        );
        assert!(
            matches!(sessions.stop(id, true).await, Err(Error::NotFound(_))),
            "{id:?}"
        );
    }
    assert_eq!(fake.count(), 1);
}
