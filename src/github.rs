//! Short-lived tokens for single repositories, made with a GitHub App.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::{Body, to_bytes};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use http::{Method, Request, StatusCode, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use k8s_openapi::jiff::Timestamp;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::GitHubApp;
use crate::session::{GITHUB, Repo};

const API_VERSION: &str = "2026-03-10";
const TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_MAX: usize = 1024 * 1024;

/// What a session may do in its repository.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Everything the GitHub App was given.
    #[default]
    Write,
    /// Only read the code.
    Read,
}

impl Access {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Read => "read",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Write, Self::Read]
            .into_iter()
            .find(|access| access.as_str() == name)
    }
}

pub struct Token {
    secret: String,
    expires_at: SystemTime,
}

impl Token {
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }

    #[must_use]
    pub fn expires_within(&self, time: Duration) -> bool {
        self.expires_at <= SystemTime::now() + time
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("can't read the GitHub App's private key {0}: {1}")]
    Unreadable(String, rustls::pki_types::pem::Error),
    #[error("the GitHub App's private key is not an RSA key ring can use: {0}")]
    Key(String),
    #[error("no root certificates: {0}")]
    Roots(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "the GitHub App is not installed on {0}. Install it there, or add the repository to its \
         installation, and try again"
    )]
    NotInstalled(Repo),
    #[error("{0} was renamed or moved on GitHub; use its new name")]
    Moved(Repo),
    #[error("GitHub doesn't accept berth's App: check its client ID and private key")]
    Unauthorized,
    #[error("GitHub answered {0}: {1}")]
    Refused(StatusCode, String),
    #[error("GitHub can't be reached: {0}")]
    Unreachable(String),
    #[error("GitHub gave an answer berth doesn't understand")]
    Unexpected,
}

pub struct App {
    client_id: String,
    key: RsaKeyPair,
    api: String,
    /// GitHub Enterprise Server refuses versions it doesn't know, and is behind.
    /// Without one it takes the oldest, which has the same answers.
    version: Option<&'static str>,
    http: Client<HttpsConnector<HttpConnector>, Body>,
}

impl App {
    /// The App on one host.
    pub fn new(host: &str, config: &GitHubApp) -> Result<Self, SetupError> {
        let file = &config.private_key_file;
        let key = PrivateKeyDer::from_pem_file(file)
            .map_err(|err| SetupError::Unreadable(file.display().to_string(), err))?;
        let key = match &key {
            PrivateKeyDer::Pkcs1(der) => RsaKeyPair::from_der(der.secret_pkcs1_der()),
            other => RsaKeyPair::from_pkcs8(other.secret_der()),
        };
        // Deprecated for lack of post-quantum key exchange. The other provider
        // needs a C toolchain, and kube uses this one too.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        // http:// is for a stand-in in tests.
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(provider)?
            .https_or_http()
            .enable_http1()
            .build();
        Ok(Self {
            client_id: config.client_id.clone(),
            key: key.map_err(|err| SetupError::Key(err.to_string()))?,
            api: config.api_url(host),
            version: (host == GITHUB).then_some(API_VERSION),
            http: Client::builder(TokioExecutor::new()).build(connector),
        })
    }

    pub async fn token(&self, repo: &Repo, access: Access) -> Result<Token, Error> {
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
        }
        #[derive(Deserialize)]
        struct Minted {
            token: String,
            expires_at: Timestamp,
        }

        let jwt = self.jwt();
        let path = format!("/repos/{}/installation", repo.path());
        let found = self.send(Method::GET, &path, &jwt, None).await;
        let Installation { id } = parse(&found.map_err(|err| match err {
            Error::Refused(StatusCode::NOT_FOUND, _) => Error::NotInstalled(repo.clone()),
            // Its new name may not be in allowedRepos.
            Error::Refused(code, _) if code.is_redirection() => Error::Moved(repo.clone()),
            err => err,
        })?)?;

        let mut wanted = json!({ "repositories": [repo.name()] });
        if access == Access::Read {
            wanted["permissions"] = json!({ "contents": "read", "metadata": "read" });
        }
        let path = format!("/app/installations/{id}/access_tokens");
        let minted = self.send(Method::POST, &path, &jwt, Some(&wanted)).await?;
        let Minted { token, expires_at } = parse(&minted)?;
        Ok(Token {
            secret: token,
            expires_at: expires_at.into(),
        })
    }

    pub async fn revoke(&self, token: &Token) -> Result<(), Error> {
        let path = "/installation/token";
        match self.send(Method::DELETE, path, &token.secret, None).await {
            // It had ended already.
            Ok(_) | Err(Error::Unauthorized) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Proves to GitHub that berth is the App, for a few minutes.
    fn jwt(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        // GitHub allows ten minutes, and advises to allow for a clock that is off.
        let claims = json!({ "iat": now - 60, "exp": now + 9 * 60, "iss": self.client_id });
        let encode = |part: &[u8]| BASE64_URL_SAFE_NO_PAD.encode(part);
        let signed = format!(
            "{}.{}",
            encode(br#"{"alg":"RS256","typ":"JWT"}"#),
            encode(claims.to_string().as_bytes())
        );
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signed.as_bytes(),
                &mut signature,
            )
            .expect("the buffer has the size of the key");
        format!("{signed}.{}", encode(&signature))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<&Value>,
    ) -> Result<Vec<u8>, Error> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.api))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .header(header::ACCEPT, "application/vnd.github+json")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::USER_AGENT, "berth");
        if let Some(version) = self.version {
            request = request.header("x-github-api-version", version);
        }
        let request = request
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .map_err(|err| Error::Unreachable(err.to_string()))?;
        let answer = async {
            let response = self.http.request(request).await.map_err(|err| {
                let cause = std::error::Error::source(&err).map(ToString::to_string);
                Error::Unreachable(cause.unwrap_or_else(|| err.to_string()))
            })?;
            let status = response.status();
            let body = to_bytes(Body::new(response.into_body()), ANSWER_MAX).await;
            let body = body.map_err(|err| Error::Unreachable(err.to_string()))?;
            Ok((status, body.to_vec()))
        };
        let (status, body) = tokio::time::timeout(TIMEOUT, answer)
            .await
            .unwrap_or_else(|_| Err(Error::Unreachable("no answer in time".to_owned())))?;
        if status.is_success() {
            Ok(body)
        } else if status == StatusCode::UNAUTHORIZED {
            Err(Error::Unauthorized)
        } else {
            let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
            let message = answer["message"].as_str().unwrap_or("no reason given");
            Err(Error::Refused(status, message.to_owned()))
        }
    }
}

/// The error leaves out the answer, which may hold a token.
fn parse<'a, T: Deserialize<'a>>(answer: &'a [u8]) -> Result<T, Error> {
    serde_json::from_slice(answer).map_err(|_| Error::Unexpected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::github::{CLIENT_ID, FakeGitHub, KEY_FILE};

    fn config(api_url: &str) -> GitHubApp {
        GitHubApp {
            client_id: CLIENT_ID.to_owned(),
            private_key_file: KEY_FILE.into(),
            api_url: Some(api_url.to_owned()),
        }
    }

    fn app(github: &FakeGitHub) -> App {
        App::new(GITHUB, &config(&github.url)).unwrap()
    }

    fn harbor() -> Repo {
        "octo/harbor".parse().unwrap()
    }

    #[tokio::test]
    async fn a_token_covers_one_repository_with_all_the_app_may_do() {
        let github = FakeGitHub::start(&["octo/other", "octo/harbor"]).await;
        let token = app(&github).token(&harbor(), Access::Write).await.unwrap();
        assert_eq!(token.secret(), "ghs_0");
        assert_eq!(github.minted()[0], json!({ "repositories": ["harbor"] }));
        assert!(!token.expires_within(Duration::from_mins(59)));
        assert!(token.expires_within(Duration::from_mins(61)));
    }

    #[tokio::test]
    async fn a_read_token_can_only_read_the_code() {
        let github = FakeGitHub::start(&["octo/harbor"]).await;
        app(&github).token(&harbor(), Access::Read).await.unwrap();
        assert_eq!(
            github.minted()[0]["permissions"],
            json!({ "contents": "read", "metadata": "read" })
        );
    }

    #[tokio::test]
    async fn a_repository_without_the_app_says_so() {
        let github = FakeGitHub::start(&["octo/other"]).await;
        let err = app(&github)
            .token(&harbor(), Access::Write)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::NotInstalled(_)), "{err:?}");
        assert!(err.to_string().contains("octo/harbor"), "{err}");
    }

    #[tokio::test]
    async fn a_moved_repository_is_not_followed() {
        let github = FakeGitHub::start(&["octo/harbor"]).await;
        let moved = "octo/moved".parse().unwrap();
        let err = app(&github).token(&moved, Access::Write).await.unwrap_err();
        assert!(matches!(err, Error::Moved(_)), "{err:?}");
        assert_eq!(github.minted().len(), 0);
    }

    #[tokio::test]
    async fn a_wrong_client_id_is_told_apart() {
        let github = FakeGitHub::start(&["octo/harbor"]).await;
        let mut config = config(&github.url);
        config.client_id = "other".to_owned();
        let app = App::new(GITHUB, &config).unwrap();
        let err = app.token(&harbor(), Access::Write).await.unwrap_err();
        assert!(matches!(err, Error::Unauthorized), "{err:?}");
    }

    #[tokio::test]
    async fn other_failures_carry_what_github_said() {
        let github = FakeGitHub::start(&["octo/harbor"]).await;
        github.fail_for(&["octo/harbor"]);
        let err = app(&github)
            .token(&harbor(), Access::Write)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "GitHub answered 502 Bad Gateway: Server Error"
        );
        let app = App::new(GITHUB, &config("http://127.0.0.1:1")).unwrap();
        let err = app.token(&harbor(), Access::Write).await.unwrap_err();
        assert!(matches!(err, Error::Unreachable(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_token_revokes_itself() {
        let github = FakeGitHub::start(&["octo/harbor"]).await;
        let app = app(&github);
        let token = app.token(&harbor(), Access::Write).await.unwrap();
        app.revoke(&token).await.unwrap();
        app.revoke(&token).await.expect("it is gone already");
        assert_eq!(github.revoked(), ["ghs_0"]);
        github.fail_to_revoke();
        assert!(app.revoke(&token).await.is_err());
    }

    #[tokio::test]
    async fn a_token_is_not_in_its_debug_output() {
        let github = FakeGitHub::start(&["octo/harbor"]).await;
        let token = app(&github).token(&harbor(), Access::Write).await.unwrap();
        assert!(!format!("{token:?}").contains("ghs_"), "{token:?}");
    }

    #[test]
    fn both_key_formats_work_and_others_are_errors_at_start() {
        let mut config = config("https://api.github.com");
        assert!(App::new(GITHUB, &config).is_ok());
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/fake");
        config.private_key_file = format!("{dir}/app-key-pkcs8.pem").into();
        assert!(App::new(GITHUB, &config).is_ok());
        for file in ["missing.pem", "github.rs"] {
            config.private_key_file = format!("{dir}/{file}").into();
            let result = App::new(GITHUB, &config);
            assert!(matches!(result, Err(SetupError::Unreadable(..))), "{file}");
        }
    }
}
