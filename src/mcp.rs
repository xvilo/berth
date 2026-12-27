use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::github::Access;
use crate::session::{Branch, Repo};
use crate::sessions::{Error, Session, Sessions, Status};

/// `/mcp` behind the bearer token, and `/healthz`.
pub fn routes(sessions: Arc<Sessions>, token: &str) -> Router {
    // The Host check protects servers without authentication from DNS
    // rebinding. Here every request needs a token such a page can't have.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .disable_allowed_hosts();
    let service = StreamableHttpService::new(
        move || Ok(Berth(sessions.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(
            Arc::from(token),
            require_token,
        ))
        .route("/healthz", get(|| async { "ok" }))
}

async fn require_token(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
    let offered = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if offered.as_bytes().ct_eq(token.as_bytes()).into() {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "a bearer token is required",
        )
            .into_response()
    }
}

struct Berth(Arc<Sessions>);

#[derive(Deserialize, JsonSchema)]
struct Start {
    /// Repository, as owner/name on github.com. For one on another host, such
    /// as gitlab.com or a company's own GitHub or GitLab, its URL or
    /// host/group/name.
    repo: String,
    /// Branch to check out; made from the default branch if it doesn't exist.
    /// Leave out for the default branch.
    branch: Option<String>,
    /// "write", or "read" for a session that can't change anything
    /// in the repository; only berth's GitHub Apps can give that.
    #[serde(default)]
    access: Access,
    /// Give the session a Docker engine of its own, for docker run, docker
    /// build, compose and Testcontainers. Ask for it when the work needs
    /// containers, such as a database for the tests: a session that runs
    /// without can only get it by being stopped and started again.
    #[serde(default)]
    docker: bool,
}

#[derive(Deserialize, JsonSchema)]
struct Id {
    /// Session id, as the other tools return it.
    id: String,
}

#[derive(Deserialize, JsonSchema)]
struct Stop {
    /// Session id, as the other tools return it.
    id: String,
    /// Remove the session even if it has work that isn't pushed. Only
    /// after the user agreed to lose that work.
    #[serde(default)]
    discard_work: bool,
}

#[derive(Serialize, JsonSchema)]
struct SessionList {
    sessions: Vec<Session>,
}

#[derive(Serialize, JsonSchema)]
struct Stopped {
    stopped: String,
}

impl Berth {
    fn refusal(&self, err: &Error) -> CallToolResult {
        match err {
            Error::Kube(err) => {
                tracing::error!("{err}");
                self.0.metrics().tool_failed_on_kubernetes();
            }
            Error::GitHub(err) => tracing::warn!("{err}"),
            _ => {}
        }
        CallToolResult::error(vec![ContentBlock::text(err.to_string())])
    }

    async fn start(
        &self,
        repo: &str,
        branch: Option<&str>,
        access: Access,
        docker: bool,
    ) -> Result<Session, Error> {
        let repo: Repo = repo.parse()?;
        let branch: Option<Branch> = branch.map(str::parse).transpose()?;
        self.0.start(&repo, branch.as_ref(), access, docker).await
    }
}

#[tool_router]
impl Berth {
    #[tool(
        description = "Start a Claude Code session for a git repository in its own pod. Returns \
                       at once; the first start takes a few minutes. The session then shows up by \
                       itself in the user's Claude app and on claude.ai/code. If there already is \
                       one for this repository and branch, that one is returned, with the access \
                       it was started with."
    )]
    async fn start_session(
        &self,
        Parameters(Start {
            repo,
            branch,
            access,
            docker,
        }): Parameters<Start>,
    ) -> Result<Json<Session>, CallToolResult> {
        let started = self.start(&repo, branch.as_deref(), access, docker).await;
        started.map(Json).map_err(|err| {
            self.0.metrics().not_started(&err);
            self.refusal(&err)
        })
    }

    #[tool(
        description = "List the running sessions.",
        annotations(read_only_hint = true)
    )]
    async fn list_sessions(&self) -> Result<Json<SessionList>, CallToolResult> {
        let sessions = self.0.list().await;
        sessions
            .map(|sessions| Json(SessionList { sessions }))
            .map_err(|err| self.refusal(&err))
    }

    #[tool(
        description = "State of one session: starting, waiting_for_login (the user has to sign in \
                       to Claude in the pod), connected, failed or stopping, with its link, work \
                       that isn't pushed yet, the last log lines, and its Docker engine if it has \
                       one. When it failed, message says why and what the user can do.",
        annotations(read_only_hint = true)
    )]
    async fn session_status(
        &self,
        Parameters(Id { id }): Parameters<Id>,
    ) -> Result<Json<Status>, CallToolResult> {
        let status = self.0.status(&id).await;
        status.map(Json).map_err(|err| self.refusal(&err))
    }

    #[tool(
        description = "Stop a session and delete its pod and checkout. Refuses while there is work \
                       that isn't pushed.",
        annotations(destructive_hint = true)
    )]
    async fn stop_session(
        &self,
        Parameters(Stop { id, discard_work }): Parameters<Stop>,
    ) -> Result<Json<Stopped>, CallToolResult> {
        let stopped = self.0.stop(&id, discard_work).await;
        stopped
            .map(|()| Json(Stopped { stopped: id }))
            .map_err(|err| {
                self.0.metrics().not_stopped(&err);
                self.refusal(&err)
            })
    }
}

#[tool_handler]
#[allow(clippy::unused_async_trait_impl)] // written by the macro
impl ServerHandler for Berth {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool = request.name.clone();
        let asked = Instant::now();
        let call = ToolCallContext::new(self, request, context);
        let answer = Self::tool_router().call(call).await;
        let worked = matches!(
            &answer,
            Ok(CallToolResponse::Complete(result)) if result.is_error != Some(true)
        );
        self.0.metrics().called(&tool, worked, asked.elapsed());
        answer
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("berth", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "berth runs Claude Code sessions, each in its own pod with one git repository. \
                 The user opens them from the Claude app or claude.ai/code.",
            )
    }
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::config::Config;
    use crate::fake::Fake;
    use crate::fake::github::{CLIENT_ID, FakeGitHub, KEY_FILE};

    const CONFIG: &str = "
allowedRepos: ['octo/*']
session:
  image: session:1
  loginClaim: berth-login
  githubTokenSecret: { name: github, key: token }
  volumeSize: 20Gi
";

    fn sessions_with(fake: &Fake, config: &str) -> Arc<Sessions> {
        let config = Config::parse(config).unwrap();
        let inside = Arc::new(fake.clone());
        Arc::new(Sessions::new(config, fake.client(), "berth", inside).unwrap())
    }

    fn sessions(fake: &Fake) -> Arc<Sessions> {
        sessions_with(fake, CONFIG)
    }

    fn app_with(fake: &Fake, config: &str) -> Router {
        routes(sessions_with(fake, config), "secret")
    }

    async fn send(
        fake: &Fake,
        token: Option<&str>,
        method: &str,
        params: Value,
    ) -> (StatusCode, Value) {
        send_to(app_with(fake, CONFIG), token, method, params).await
    }

    async fn send_to(
        app: Router,
        token: Option<&str>,
        method: &str,
        params: Value,
    ) -> (StatusCode, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let mut request = Request::post("/mcp")
            .header("host", "berth.berth.svc:8080")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18");
        if let Some(token) = token {
            request = request.header("authorization", token);
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn call(fake: &Fake, tool: &str, arguments: Value) -> Value {
        let params = json!({ "name": tool, "arguments": arguments });
        let (status, answer) = send(fake, Some("Bearer secret"), "tools/call", params).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["result"].clone()
    }

    #[tokio::test]
    async fn a_request_without_the_token_is_refused() {
        let fake = Fake::default();
        for token in [None, Some("Bearer wrong"), Some("Bearer "), Some("secret")] {
            let (status, _) = send(&fake, token, "tools/list", json!({})).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
        }
    }

    #[tokio::test]
    async fn health_needs_no_token() {
        let request = Request::get("/healthz").body(Body::empty()).unwrap();
        let response = app_with(&Fake::default(), CONFIG)
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn the_four_tools_are_listed() {
        let (_, answer) = send(
            &Fake::default(),
            Some("Bearer secret"),
            "tools/list",
            json!({}),
        )
        .await;
        let mut names: Vec<_> = answer["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "list_sessions",
                "session_status",
                "start_session",
                "stop_session"
            ]
        );
    }

    #[tokio::test]
    async fn a_session_can_be_started_listed_and_stopped() {
        let fake = Fake::default();
        let started = call(
            &fake,
            "start_session",
            json!({ "repo": "octo/harbor", "branch": "dev" }),
        )
        .await;
        let session = &started["structuredContent"];
        assert_eq!(session["state"], "starting");
        assert_eq!(session["branch"], "dev");

        let list = call(&fake, "list_sessions", json!({})).await;
        assert_eq!(
            list["structuredContent"]["sessions"][0]["id"],
            session["id"]
        );

        let status = call(&fake, "session_status", json!({ "id": session["id"] })).await;
        assert_eq!(status["structuredContent"]["repo"], "octo/harbor");

        let refused = call(&fake, "stop_session", json!({ "id": session["id"] })).await;
        assert_eq!(refused["isError"], true);
        assert_eq!(fake.count(), 1);

        let stopped = call(
            &fake,
            "stop_session",
            json!({ "id": session["id"], "discard_work": true }),
        )
        .await;
        assert_ne!(stopped["isError"], true);
        assert_eq!(fake.count(), 0);
    }

    #[tokio::test]
    async fn access_can_be_chosen_and_is_shown() {
        let fake = Fake::default();
        let github = FakeGitHub::start(&["octo/harbor", "octo/pier"]).await;
        let secret = "githubTokenSecret: { name: github, key: token }";
        let app = format!(
            "githubApp: {{ clientId: {CLIENT_ID}, privateKeyFile: {KEY_FILE}, apiUrl: '{}' }}",
            github.url
        );
        let sessions = sessions_with(&fake, &CONFIG.replace(secret, &app));
        let router = routes(sessions.clone(), "secret");
        let start = |arguments| {
            let params = json!({ "name": "start_session", "arguments": arguments });
            send_to(router.clone(), Some("Bearer secret"), "tools/call", params)
        };
        let (_, read) = start(json!({ "repo": "octo/harbor", "access": "read" })).await;
        assert_eq!(read["result"]["structuredContent"]["access"], "read");
        let (_, write) = start(json!({ "repo": "octo/pier" })).await;
        assert_eq!(write["result"]["structuredContent"]["access"], "write");
        let (_, refused) = start(json!({ "repo": "octo/quay" })).await;
        assert_eq!(refused["result"]["isError"], true);
        assert!(!format!("{read}{write}{refused}").contains("ghs_"));
        let page = crate::metrics::render(&sessions);
        let failed = "berth_session_starts_total{outcome=\"github\"} 1";
        assert!(page.lines().any(|line| line == failed), "{page}");
    }

    #[tokio::test]
    async fn docker_can_be_asked_for() {
        let fake = Fake::default();
        let config = format!(
            "{CONFIG}  docker: {{ image: engine:1, storageSize: 20Gi }}\n\
             rules: [{{ repos: [octo/quay], docker: never }}]"
        );
        let sessions = sessions_with(&fake, &config);
        let router = routes(sessions.clone(), "secret");
        let call = async |tool: &str, arguments| {
            let params = json!({ "name": tool, "arguments": arguments });
            let answer = send_to(router.clone(), Some("Bearer secret"), "tools/call", params);
            answer.await.1["result"].clone()
        };
        let with = json!({ "repo": "octo/harbor", "docker": true });
        let id = call("start_session", with).await["structuredContent"]["id"].clone();
        let status = call("session_status", json!({ "id": id })).await;
        assert_eq!(status["structuredContent"]["docker"]["state"], "starting");

        call("start_session", json!({ "repo": "octo/pier" })).await;
        for (repo, says) in [("octo/pier", "stop that"), ("octo/quay", "allow Docker")] {
            let refused = call("start_session", json!({ "repo": repo, "docker": true })).await;
            assert_eq!(refused["isError"], true);
            let text = refused["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(says), "{text}");
        }
        let page = crate::metrics::render(&sessions);
        for outcome in ["docker_not_allowed", "without_docker"] {
            let line = format!("berth_session_starts_total{{outcome=\"{outcome}\"}} 1");
            assert!(page.lines().any(|it| it == line), "{page}");
        }
    }

    #[tokio::test]
    async fn mistakes_come_back_as_readable_tool_errors() {
        let fake = Fake::default();
        for (arguments, expected) in [
            (json!({ "repo": "evil/x" }), "allowedRepos"),
            (json!({ "repo": "harbor" }), "owner/name"),
            (json!({ "repo": "octo/a", "branch": "-x" }), "valid branch"),
            (json!({ "repo": "octo/a", "access": "read" }), "fixed token"),
        ] {
            let answer = call(&fake, "start_session", arguments).await;
            assert_eq!(answer["isError"], true);
            let text = answer["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected), "{text}");
        }
    }

    #[tokio::test]
    async fn every_tool_has_statistics() {
        let mut names: Vec<_> = Berth::tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        names.sort_unstable();
        assert_eq!(names, crate::metrics::TOOLS);
    }

    #[tokio::test]
    async fn calls_and_refusals_are_counted() {
        let fake = Fake::default();
        let sessions = sessions(&fake);
        let app = routes(sessions.clone(), "secret");
        for (tool, arguments) in [
            ("start_session", json!({ "repo": "evil/x" })),
            ("start_session", json!({ "repo": "no-owner" })),
            ("start_session", json!({ "repo": "octo/a" })),
            (
                "start_session",
                json!({ "repo": "octo/b", "access": "read" }),
            ),
            ("stop_session", json!({ "id": "missing" })),
            ("list_sessions", json!({})),
            ("made_up", json!({})),
        ] {
            let params = json!({ "name": tool, "arguments": arguments });
            send_to(app.clone(), Some("Bearer secret"), "tools/call", params).await;
        }
        fake.set_broken(true);
        let params = json!({ "name": "list_sessions", "arguments": {} });
        send_to(app, Some("Bearer secret"), "tools/call", params).await;

        let page = crate::metrics::render(&sessions);
        for line in [
            "berth_session_starts_total{outcome=\"not_allowed\"} 1",
            "berth_session_starts_total{outcome=\"invalid\"} 1",
            "berth_session_starts_total{outcome=\"access_not_limited\"} 1",
            "berth_session_starts_total{outcome=\"started\"} 1",
            "berth_session_stops_total{outcome=\"not_found\"} 1",
            "berth_mcp_calls_total{tool=\"start_session\",result=\"ok\"} 1",
            "berth_mcp_calls_total{tool=\"start_session\",result=\"error\"} 3",
            "berth_mcp_calls_total{tool=\"list_sessions\",result=\"ok\"} 1",
            "berth_mcp_calls_total{tool=\"list_sessions\",result=\"error\"} 1",
            "berth_mcp_calls_total{tool=\"session_status\",result=\"ok\"} 0",
            "berth_mcp_call_duration_seconds_count{tool=\"start_session\"} 4",
            "berth_kubernetes_errors_total{source=\"tools\"} 1",
        ] {
            assert!(page.lines().any(|found| found == line), "{line} in {page}");
        }
        assert!(!page.contains("made_up"), "{page}");
    }
}
