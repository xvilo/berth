//! An in-memory stand-in for the parts of GitHub's API berth uses, over HTTP.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use k8s_openapi::jiff::Timestamp;
use ring::signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey};
use rustls::pki_types::PrivatePkcs1KeyDer;
use rustls::pki_types::pem::PemObject;
use serde_json::{Value, json};

/// Made for these tests; it belongs to no App.
pub const KEY_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/fake/app-key.pem");
pub const CLIENT_ID: &str = "Iv1.abc";

#[derive(Clone)]
pub struct FakeGitHub {
    pub url: String,
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    installed: Vec<String>,
    valid_for: Duration,
    failing: Vec<String>,
    revoking_fails: bool,
    minted: Vec<Value>,
    revoked: Vec<String>,
    /// The API version of the last request.
    version: Option<String>,
}

impl FakeGitHub {
    /// With the App installed on these repositories.
    pub async fn start(installed: &[&str]) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            inner: Arc::new(Mutex::new(Inner {
                installed: installed.iter().map(ToString::to_string).collect(),
                valid_for: Duration::from_hours(1),
                failing: Vec::new(),
                revoking_fails: false,
                minted: Vec::new(),
                revoked: Vec::new(),
                version: None,
            })),
        };
        let router = Router::new()
            .route("/repos/{owner}/{name}/installation", get(installation))
            .route("/app/installations/{id}/access_tokens", post(mint))
            .route("/installation/token", delete(revoke))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        fake
    }

    pub fn tokens_last(&self, valid_for: Duration) {
        self.inner.lock().unwrap().valid_for = valid_for;
    }

    /// Repositories GitHub answers with a server error for.
    pub fn fail_for(&self, repos: &[&str]) {
        self.inner.lock().unwrap().failing = repos.iter().map(ToString::to_string).collect();
    }

    pub fn fail_to_revoke(&self) {
        self.inner.lock().unwrap().revoking_fails = true;
    }

    /// What was asked for each token, which are named `ghs_0`, `ghs_1` and so on.
    pub fn minted(&self) -> Vec<Value> {
        self.inner.lock().unwrap().minted.clone()
    }

    pub fn version(&self) -> Option<String> {
        self.inner.lock().unwrap().version.clone()
    }

    pub fn revoked(&self) -> Vec<String> {
        self.inner.lock().unwrap().revoked.clone()
    }
}

fn message(code: StatusCode, message: &str) -> Response {
    (code, Json(json!({ "message": message }))).into_response()
}

fn bearer(headers: &HeaderMap) -> &str {
    headers[header::AUTHORIZATION]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap()
}

fn is_the_app(headers: &HeaderMap) -> bool {
    assert!(headers.contains_key(header::USER_AGENT), "GitHub wants one");
    let (signed, signature) = bearer(headers).rsplit_once('.').unwrap();
    let decode = |part: &str| BASE64_URL_SAFE_NO_PAD.decode(part).unwrap();
    let json = |part: &str| serde_json::from_slice::<Value>(&decode(part)).unwrap();
    let (head, claims) = signed.split_once('.').unwrap();
    let (head, claims) = (json(head), json(claims));

    let key = PrivatePkcs1KeyDer::from_pem_file(KEY_FILE).unwrap();
    let key = RsaKeyPair::from_der(key.secret_pkcs1_der()).unwrap();
    let genuine = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key())
        .verify(signed.as_bytes(), &decode(signature))
        .is_ok();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = i64::try_from(now.as_secs()).unwrap();
    let issued = claims["iat"].as_i64().unwrap();
    let expires = claims["exp"].as_i64().unwrap();
    genuine
        && head["alg"] == "RS256"
        && claims["iss"] == CLIENT_ID
        && issued <= now
        && (now..=now + 600).contains(&expires)
}

async fn installation(
    State(fake): State<FakeGitHub>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_the_app(&headers) {
        return message(StatusCode::UNAUTHORIZED, "Bad credentials");
    }
    let repo = format!("{owner}/{name}");
    let inner = fake.inner.lock().unwrap();
    if inner.failing.contains(&repo) {
        return message(StatusCode::BAD_GATEWAY, "Server Error");
    }
    if name == "moved" {
        return (
            StatusCode::MOVED_PERMANENTLY,
            [(header::LOCATION, "/repos/octo/harbor/installation")],
        )
            .into_response();
    }
    match inner.installed.iter().position(|known| *known == repo) {
        Some(id) => Json(json!({ "id": id })).into_response(),
        None => message(StatusCode::NOT_FOUND, "Not Found"),
    }
}

async fn mint(
    State(fake): State<FakeGitHub>,
    Path(id): Path<usize>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    if !is_the_app(&headers) {
        return message(StatusCode::UNAUTHORIZED, "Bad credentials");
    }
    let mut inner = fake.inner.lock().unwrap();
    let version = headers.get("x-github-api-version");
    inner.version = version.map(|version| version.to_str().unwrap().to_owned());
    let repo = inner.installed[id].clone();
    if request["repositories"] != json!([repo.split_once('/').unwrap().1]) {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "no such repository");
    }
    let token = format!("ghs_{}", inner.minted.len());
    let expires = Timestamp::try_from(SystemTime::now() + inner.valid_for).unwrap();
    inner.minted.push(request);
    let answer = json!({ "token": token, "expires_at": expires.to_string() });
    (StatusCode::CREATED, Json(answer)).into_response()
}

async fn revoke(State(fake): State<FakeGitHub>, headers: HeaderMap) -> Response {
    let mut inner = fake.inner.lock().unwrap();
    if inner.revoking_fails {
        return message(StatusCode::BAD_GATEWAY, "Server Error");
    }
    let token = bearer(&headers).to_owned();
    if inner.revoked.contains(&token) {
        return message(StatusCode::UNAUTHORIZED, "Bad credentials");
    }
    inner.revoked.push(token);
    StatusCode::NO_CONTENT.into_response()
}
