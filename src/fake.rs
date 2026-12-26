//! An in-memory stand-in for the parts of the Kubernetes API berth uses.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::future::BoxFuture;
use kube::Client;
use serde_json::{Value, json};

use crate::sessions::{Inside, Report};

#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<Objects>>);

#[derive(Default)]
struct Objects {
    sets: BTreeMap<String, Value>,
    pods: BTreeMap<String, Value>,
    claims: Vec<String>,
    report: Option<Report>,
    hanging: Vec<String>,
    asked: Vec<String>,
    broken: bool,
    deletes: Vec<Value>,
}

impl Fake {
    pub fn client(&self) -> Client {
        let router = Router::new()
            .route(
                "/apis/apps/v1/namespaces/berth/statefulsets",
                get(list_sets).post(create_set),
            )
            .route(
                "/apis/apps/v1/namespaces/berth/statefulsets/{name}",
                get(get_set).delete(delete_set),
            )
            .route("/api/v1/namespaces/berth/pods", get(list_pods))
            .route("/api/v1/namespaces/berth/pods/{name}", get(get_pod))
            .route(
                "/api/v1/namespaces/berth/pods/{name}/log",
                get(|| async { "one\ntwo\n" }),
            )
            .route(
                "/api/v1/namespaces/berth/persistentvolumeclaims/{name}",
                get(get_claim),
            )
            .with_state(self.clone());
        let service = tower::ServiceExt::map_request(router, |request: http::Request<_>| {
            request.map(axum::body::Body::new)
        });
        Client::new(service, "berth")
    }

    pub fn put_set(&self, name: &str, set: Value) {
        self.0.lock().unwrap().sets.insert(name.to_owned(), set);
    }

    pub fn set(&self, name: &str) -> Option<Value> {
        self.0.lock().unwrap().sets.get(name).cloned()
    }

    pub fn count(&self) -> usize {
        self.0.lock().unwrap().sets.len()
    }

    pub fn put_pod(&self, session: &str, status: &Value) {
        let name = format!("{session}-0");
        let labels = json!({
            "app.kubernetes.io/managed-by": "berth",
            "app.kubernetes.io/name": "berth-session",
            "app.kubernetes.io/instance": session,
        });
        let pod = json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": name, "labels": labels },
            "status": status,
        });
        self.0.lock().unwrap().pods.insert(name, pod);
    }

    pub fn put_claim(&self, name: &str) {
        self.0.lock().unwrap().claims.push(name.to_owned());
    }

    pub fn put_report(&self, report: Report) {
        self.0.lock().unwrap().report = Some(report);
    }

    /// The pod takes the question and never answers.
    pub fn hang(&self, session: &str) {
        let pod = format!("{session}-0");
        self.0.lock().unwrap().hanging.push(pod);
    }

    /// The pods that were asked for a report.
    pub fn asked(&self) -> Vec<String> {
        self.0.lock().unwrap().asked.clone()
    }

    /// Whether the API refuses to list anything.
    pub fn set_broken(&self, broken: bool) {
        self.0.lock().unwrap().broken = broken;
    }

    pub fn deletes(&self) -> Vec<Value> {
        self.0.lock().unwrap().deletes.clone()
    }
}

impl Inside for Fake {
    fn report<'a>(&'a self, pod: &'a str) -> BoxFuture<'a, Result<Report, String>> {
        let mut objects = self.0.lock().unwrap();
        objects.asked.push(pod.to_owned());
        if objects.hanging.iter().any(|hanging| hanging == pod) {
            return Box::pin(std::future::pending());
        }
        let report = objects.report.clone();
        Box::pin(async move { report.ok_or_else(|| "container not found".to_owned()) })
    }
}

fn failure(code: StatusCode, reason: &str) -> Response {
    let body = json!({
        "apiVersion": "v1", "kind": "Status", "status": "Failure",
        "message": reason, "reason": reason, "code": code.as_u16(),
    });
    (code, Json(body)).into_response()
}

fn found(object: Option<&Value>) -> Response {
    object.map_or_else(
        || failure(StatusCode::NOT_FOUND, "NotFound"),
        |object| Json(object.clone()).into_response(),
    )
}

fn matching(objects: &BTreeMap<String, Value>, query: &BTreeMap<String, String>) -> Vec<Value> {
    let selector = query.get("labelSelector").map_or("", String::as_str);
    objects
        .values()
        .filter(|object| {
            selector
                .split(',')
                .filter(|pair| !pair.is_empty())
                .all(|pair| {
                    let (key, value) = pair.split_once('=').unwrap();
                    object["metadata"]["labels"][key] == value
                })
        })
        .cloned()
        .collect()
}

type Labels = Query<BTreeMap<String, String>>;

async fn list_sets(State(fake): State<Fake>, Query(query): Labels) -> Response {
    if fake.0.lock().unwrap().broken {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable");
    }
    let items = matching(&fake.0.lock().unwrap().sets, &query);
    Json(
        json!({ "apiVersion": "apps/v1", "kind": "StatefulSetList", "metadata": {}, "items": items }),
    )
    .into_response()
}

async fn list_pods(State(fake): State<Fake>, Query(query): Labels) -> Json<Value> {
    let items = matching(&fake.0.lock().unwrap().pods, &query);
    Json(json!({ "apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": items }))
}

async fn create_set(State(fake): State<Fake>, body: String) -> Response {
    let mut set: Value = serde_json::from_str(&body).unwrap();
    let name = set["metadata"]["name"].as_str().unwrap().to_owned();
    if fake.set(&name).is_some() {
        return failure(StatusCode::CONFLICT, "AlreadyExists");
    }
    set["metadata"]["creationTimestamp"] = "2026-12-26T10:00:00Z".into();
    fake.put_set(&name, set.clone());
    (StatusCode::CREATED, Json(set)).into_response()
}

async fn get_set(State(fake): State<Fake>, Path(name): Path<String>) -> Response {
    found(fake.0.lock().unwrap().sets.get(&name))
}

async fn get_pod(State(fake): State<Fake>, Path(name): Path<String>) -> Response {
    found(fake.0.lock().unwrap().pods.get(&name))
}

async fn get_claim(State(fake): State<Fake>, Path(name): Path<String>) -> Response {
    let claim = json!({ "apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": { "name": name } });
    let exists = fake.0.lock().unwrap().claims.contains(&name);
    found(exists.then_some(&claim))
}

async fn delete_set(State(fake): State<Fake>, Path(name): Path<String>, body: String) -> Response {
    let mut objects = fake.0.lock().unwrap();
    objects.deletes.push(serde_json::from_str(&body).unwrap());
    let set = objects.sets.remove(&name);
    found(set.as_ref())
}
