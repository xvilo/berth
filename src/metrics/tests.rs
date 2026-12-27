use serde_json::{Value, json};

use super::*;
use crate::config::Config;
use crate::fake::Fake;
use crate::github::Access;
use crate::sessions::{Report, State};

fn sessions(fake: &Fake) -> Arc<Sessions> {
    let config = Config::parse(
        "
allowedRepos: ['octo/*']
maxSessions: 3
session:
  image: session:1
  loginClaim: berth-login
  githubTokenSecret: { name: github, key: token }
  volumeSize: 20Gi
",
    )
    .unwrap();
    let inside = Arc::new(fake.clone());
    Arc::new(Sessions::new(config, fake.client(), "berth", inside).unwrap())
}

/// Its set was made at 10:00:00, as the fake says of all of them.
async fn start(sessions: &Sessions, repo: &str) -> String {
    let session = sessions
        .start(&repo.parse().unwrap(), None, Access::Write, false)
        .await
        .unwrap();
    session.id
}

fn pod(ready_since: Option<&str>) -> Value {
    json!({
        "phase": "Running",
        "conditions": [{
            "type": "Ready",
            "status": if ready_since.is_some() { "True" } else { "False" },
            "lastTransitionTime": ready_since.unwrap_or("2026-12-26T10:00:01Z"),
        }],
        "containerStatuses": [{
            "name": "session", "ready": ready_since.is_some(), "restartCount": 0,
            "image": "", "imageID": "", "state": { "running": {} },
        }],
    })
}

fn pulling() -> Value {
    json!({
        "phase": "Pending",
        "containerStatuses": [{
            "name": "session", "ready": false, "restartCount": 0, "image": "", "imageID": "",
            "state": { "waiting": { "reason": "ContainerCreating" } },
        }],
    })
}

fn says(state: State) -> Report {
    Report {
        state,
        message: None,
        link: Some("https://claude.ai/code/secret-link".to_owned()),
        unsaved: Vec::new(),
    }
}

fn value(page: &str, series: &str) -> Option<String> {
    page.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .map(str::to_owned)
}

#[track_caller]
fn assert_value(page: &str, series: &str, expected: &str) {
    assert_eq!(value(page, series).as_deref(), Some(expected), "{page}");
}

#[tokio::test]
async fn sessions_are_counted_by_state() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let connected = start(&sessions, "octo/a").await;
    let waiting = start(&sessions, "octo/b").await;
    let pulled = start(&sessions, "octo/c").await;
    fake.put_pod(&connected, &pod(Some("2026-12-26T10:01:30Z")));
    fake.put_pod(&waiting, &pod(None));
    fake.put_pod(&pulled, &pulling());
    fake.put_report(says(State::WaitingForLogin));

    observe(&sessions).await;

    let page = render(&sessions);
    assert_value(&page, "berth_sessions_readable", "1");
    assert_value(&page, "berth_sessions{state=\"connected\"}", "1");
    assert_value(&page, "berth_sessions{state=\"waiting_for_login\"}", "1");
    assert_value(&page, "berth_sessions{state=\"starting\"}", "1");
    assert_value(&page, "berth_sessions{state=\"failed\"}", "0");
    assert_value(&page, "berth_sessions{state=\"unknown\"}", "0");
    assert_value(&page, "berth_session_limit", "3");
    let created = "1798279200";
    assert_value(
        &page,
        "berth_oldest_session_created_timestamp_seconds",
        created,
    );
    assert_eq!(fake.asked(), [format!("{waiting}-0")]);
}

#[tokio::test(start_paused = true)]
async fn a_pod_that_does_not_answer_is_unknown_and_holds_nothing_up() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let stuck = start(&sessions, "octo/a").await;
    let waiting = start(&sessions, "octo/b").await;
    fake.put_pod(&stuck, &pod(None));
    fake.put_pod(&waiting, &pod(None));
    fake.put_report(says(State::WaitingForLogin));
    fake.hang(&stuck);

    let before = Instant::now();
    observe(&sessions).await;

    assert!(before.elapsed() < INTERVAL);
    let page = render(&sessions);
    assert_value(&page, "berth_sessions{state=\"unknown\"}", "1");
    assert_value(&page, "berth_sessions{state=\"waiting_for_login\"}", "1");
}

#[tokio::test]
async fn sessions_that_cannot_be_listed_are_not_shown_as_none() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    start(&sessions, "octo/a").await;
    observe(&sessions).await;
    fake.set_broken(true);
    observe(&sessions).await;

    let page = render(&sessions);
    assert_value(&page, "berth_sessions_readable", "0");
    assert!(!page.contains("berth_sessions{"), "{page}");
    assert!(!page.contains("berth_oldest_session"), "{page}");
    let errors = "berth_kubernetes_errors_total{source=\"statistics\"}";
    assert_value(&page, errors, "1");

    fake.set_broken(false);
    observe(&sessions).await;
    assert_value(&render(&sessions), "berth_sessions_readable", "1");
}

#[tokio::test(start_paused = true)]
async fn an_old_observation_is_not_shown() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    start(&sessions, "octo/a").await;
    observe(&sessions).await;
    tokio::time::advance(INTERVAL * 4).await;
    let page = render(&sessions);
    assert_value(&page, "berth_sessions_readable", "0");
    assert!(!page.contains("berth_sessions{"), "{page}");
}

#[tokio::test]
async fn time_until_connected_is_counted_once() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/a").await;
    fake.put_pod(&id, &pod(None));
    fake.put_report(says(State::Starting));
    observe(&sessions).await;
    fake.put_pod(&id, &pod(Some("2026-12-26T10:01:30Z")));
    observe(&sessions).await;
    fake.put_pod(&id, &pod(Some("2026-12-26T12:00:00Z")));
    observe(&sessions).await;

    let page = render(&sessions);
    assert_value(&page, "berth_session_connect_seconds_count", "1");
    assert_value(&page, "berth_session_connect_seconds_sum", "90");
    let bucket = |le: &str| format!("berth_session_connect_seconds_bucket{{le=\"{le}\"}}");
    assert_value(&page, &bucket("60"), "0");
    assert_value(&page, &bucket("120"), "1");
    assert_value(&page, &bucket("1800"), "1");
    assert_value(&page, &bucket("+Inf"), "1");
}

#[tokio::test]
async fn a_session_that_connected_a_moment_before_its_pod_is_ready_still_counts() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/a").await;
    fake.put_pod(&id, &pod(None));
    fake.put_report(says(State::Connected));
    observe(&sessions).await;
    fake.put_pod(&id, &pod(Some("2026-12-26T10:00:40Z")));
    observe(&sessions).await;
    let page = render(&sessions);
    assert_value(&page, "berth_session_connect_seconds_sum", "40");
}

#[tokio::test]
async fn waiting_for_a_person_is_not_time_to_connect() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/a").await;
    fake.put_pod(&id, &pod(None));
    fake.put_report(says(State::WaitingForLogin));
    observe(&sessions).await;
    fake.put_pod(&id, &pod(Some("2026-12-26T18:00:00Z")));
    observe(&sessions).await;
    assert_value(
        &render(&sessions),
        "berth_session_connect_seconds_count",
        "0",
    );
}

#[tokio::test]
async fn a_session_from_before_berth_started_has_no_known_time_to_connect() {
    let fake = Fake::default();
    let id = start(&sessions(&fake), "octo/a").await;
    fake.put_pod(&id, &pod(Some("2026-12-26T12:00:00Z")));
    let restarted = sessions(&fake);
    observe(&restarted).await;
    let page = render(&restarted);
    assert_value(&page, "berth_sessions{state=\"connected\"}", "1");
    assert_value(&page, "berth_session_connect_seconds_count", "0");
}

#[tokio::test]
async fn starts_and_stops_are_counted_by_outcome() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let first = start(&sessions, "octo/a").await;
    start(&sessions, "octo/a").await;
    let second = start(&sessions, "octo/b").await;
    fake.put_report(says(State::Connected));
    sessions.stop(&first, false).await.unwrap();
    sessions.stop(&second, true).await.unwrap();

    let page = render(&sessions);
    let starts = |outcome: &str| format!("berth_session_starts_total{{outcome=\"{outcome}\"}}");
    let stops = |outcome: &str| format!("berth_session_stops_total{{outcome=\"{outcome}\"}}");
    assert_value(&page, &starts("started"), "2");
    assert_value(&page, &starts("existing"), "1");
    assert_value(&page, &stops("stopped"), "1");
    assert_value(&page, &stops("discarded"), "1");
    for outcome in ["invalid", "not_allowed", "limit_reached", "still_stopping"] {
        assert_value(&page, &starts(outcome), "0");
    }
    for outcome in ["not_found", "unsaved_work", "unchecked", "error"] {
        assert_value(&page, &stops(outcome), "0");
    }
}

#[tokio::test]
async fn the_page_tells_nothing_about_who_or_what() {
    let fake = Fake::default();
    let sessions = sessions(&fake);
    let id = start(&sessions, "octo/harbor").await;
    fake.put_pod(&id, &pod(None));
    fake.put_report(says(State::Starting));
    observe(&sessions).await;
    let page = render(&sessions);
    for private in ["octo", "harbor", "secret-link", "claude.ai"] {
        assert!(!page.contains(private), "{private} in {page}");
    }
}

#[tokio::test]
async fn the_page_is_served_as_prometheus_text() {
    use tower::ServiceExt;
    let request = axum::http::Request::get("/metrics")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = routes(sessions(&Fake::default()))
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[header::CONTENT_TYPE], CONTENT_TYPE);
}
