//! Real loopback HTTP regressions for both MCP eras and workspace readiness.
use super::*;
use crate::mcp_protocol::{
    CLIENT_CAPABILITIES_META, MODERN_PROTOCOL_VERSION, PROTOCOL_VERSION_META, SERVER_INFO_META,
};
use crate::state::{AppState, Mode, ToolMode, ui_event_channel};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::sync::Mutex;

struct Fixture {
    app: SharedState,
    client: reqwest::Client,
    base: String,
    workspace_id: WorkspaceId,
    workspace_url: String,
    worker_url: String,
    root: PathBuf,
    workspace: PathBuf,
    server: tokio::task::JoinHandle<()>,
    ui_receiver: crate::state::UiEventReceiver,
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("moondesk-protocol-{}", Uuid::new_v4()));
        let workspace = root.join("workspace-a");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(workspace.join("fixture.txt"), "café 界").unwrap();
        let mut app = AppState::new_for_test(
            0,
            workspace.to_string_lossy().into_owned(),
            root.join("config/config.toml"),
        )
        .unwrap();
        app.mode = Mode::Computer;
        app.tool_mode = ToolMode::MultiTools;
        let workspace_id = app.workspaces[0].id.clone();
        let slug = app.workspaces[0].mcp_slug.clone();
        let worker_slug = app.worker_mcp_slug.clone();
        let jobs = app.command_jobs.clone();
        let app = Arc::new(Mutex::new(app));
        let (ui_events, ui_receiver) = ui_event_channel();
        // No TUI consumer is needed: authoritative connection state must not
        // depend on draining the best-effort log/animation channel.
        let router = router(
            app.clone(),
            None,
            jobs,
            ui_events,
            Arc::from("test-protocol-host-token"),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            workspace_url: format!("{base}/{slug}/mcp"),
            worker_url: format!("{base}/worker/{worker_slug}/mcp"),
            app,
            client: reqwest::Client::new(),
            base,
            workspace_id,
            root,
            workspace,
            server,
            ui_receiver,
        }
    }

    fn take_logs(&mut self) -> Vec<(Option<WorkspaceId>, String)> {
        let mut logs = Vec::new();
        while let Ok(event) = self.ui_receiver.try_recv() {
            if let ServerUiEvent::Log {
                workspace_id,
                message,
                ..
            } = event
            {
                logs.push((workspace_id, message));
            }
        }
        logs
    }

    async fn send(&self, url: &str, body: Value, headers: HeaderMap) -> reqwest::Response {
        self.client
            .post(url)
            .headers(headers)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(body.to_string())
            .send()
            .await
            .unwrap()
    }

    async fn modern(&self, method: &str, params: Value) -> Value {
        let name = params.get("name").and_then(Value::as_str);
        let headers = modern_headers(method, name);
        let response = self
            .send(&self.workspace_url, modern_body(method, params), headers)
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        body(response).await
    }

    async fn ready(&self) -> bool {
        self.app
            .lock()
            .await
            .workspace_connection_ready(&self.workspace_id)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn modern_headers(method: &str, name: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(MODERN_PROTOCOL_VERSION),
    );
    headers.insert("mcp-method", HeaderValue::from_str(method).unwrap());
    if let Some(name) = name {
        // Exercise the standard encoded-header path through the real HTTP stack.
        headers.insert(
            "mcp-name",
            HeaderValue::from_str(&format!("=?base64?{}?=", STANDARD.encode(name))).unwrap(),
        );
    }
    headers
}

fn modern_body(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        PROTOCOL_VERSION_META: MODERN_PROTOCOL_VERSION,
        CLIENT_CAPABILITIES_META: {}
    });
    json!({ "jsonrpc": "2.0", "id": "modern-request", "method": method, "params": params })
}

async fn body(response: reqwest::Response) -> Value {
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

#[tokio::test]
async fn modern_http_works_without_handshake_or_discovery_and_stays_ready() {
    let fixture = Fixture::new().await;
    let result = fixture
        .modern(
            "tools/call",
            json!({
                "name": "read", "arguments": { "path": "fixture.txt" }
            }),
        )
        .await;
    assert_eq!(result["result"]["structuredContent"]["text"], "café 界");
    assert_eq!(result["result"]["resultType"], "complete");
    assert_eq!(
        result["result"]["_meta"][SERVER_INFO_META]["name"],
        "moondesk"
    );
    assert!(fixture.ready().await);
    let discovery = fixture.modern("server/discover", json!({})).await;
    assert_eq!(discovery["result"]["ttlMs"], 0);
    assert_eq!(discovery["result"]["cacheScope"], "private");
    let catalog = fixture.modern("tools/list", json!({})).await;
    assert_eq!(catalog["result"]["resultType"], "complete");
    assert_eq!(catalog["result"]["cacheScope"], "private");
    let missing = fixture
        .modern(
            "tools/call",
            json!({
                "name": "read", "arguments": { "path": "missing.txt" }
            }),
        )
        .await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(fixture.ready().await);
    let mut app = fixture.app.lock().await;
    app.last_remote_activity_ms = Some(0);
    app.prune_closed_flows();
    assert!(app.workspace_connection_ready(&fixture.workspace_id));
    assert!(app.remote_connected);
    assert!(app.flows.iter().all(|flow| !flow.bootstrap_status_active));
    assert!(
        app.flows
            .iter()
            .all(|flow| !flow.events.iter().any(|event| event == "initialize"))
    );
}

#[tokio::test]
async fn legacy_handshake_repetition_and_mixed_protocol_requests_do_not_reset_ready() {
    let fixture = Fixture::new().await;
    for iteration in 0..3 {
        let initialize = fixture
            .send(
                &fixture.workspace_url,
                json!({
                    "jsonrpc": "2.0", "id": iteration, "method": "initialize",
                    "params": { "protocolVersion": "2025-11-25", "capabilities": {} }
                }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(initialize.status(), StatusCode::OK);
        let initialize = body(initialize).await;
        assert_eq!(initialize["result"]["protocolVersion"], "2025-11-25");
        assert!(initialize["result"].get("resultType").is_none());
        assert_eq!(
            fixture.ready().await,
            iteration > 0,
            "a repeated initialize must preserve READY before the notification"
        );
        let notification = fixture
            .send(
                &fixture.workspace_url,
                json!({
                    "jsonrpc": "2.0", "method": "notifications/initialized"
                }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(notification.status(), StatusCode::ACCEPTED);
        assert!(notification.bytes().await.unwrap().is_empty());
        assert!(
            fixture.ready().await,
            "tools/list is optional for establishing readiness"
        );
        fixture.modern("ping", json!({})).await;
        let app = fixture.app.lock().await;
        assert!(app.flows.iter().all(|flow| !flow.bootstrap_status_active));
    }
    let legacy = fixture.send(
        &fixture.workspace_url,
        json!({
            "jsonrpc": "2.0", "id": "legacy", "method": "tools/list"
        }),
        HeaderMap::new(),
    );
    let modern = fixture.send(
        &fixture.workspace_url,
        modern_body("tools/list", json!({})),
        modern_headers("tools/list", None),
    );
    let (legacy, modern) = tokio::join!(legacy, modern);
    assert!(body(legacy).await["result"].get("resultType").is_none());
    assert_eq!(body(modern).await["result"]["resultType"], "complete");
    assert!(fixture.ready().await);
}

#[tokio::test]
async fn modern_initialized_notification_does_not_complete_legacy_setup() {
    let fixture = Fixture::new().await;
    let response = fixture
        .send(
            &fixture.workspace_url,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-11-25", "capabilities": {} }
            }),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!fixture.ready().await);
    let before = {
        let app = fixture.app.lock().await;
        let flow = app
            .flows
            .iter()
            .find(|flow| flow.workspace_id == fixture.workspace_id)
            .unwrap();
        assert!(flow.bootstrap_status_active);
        (
            app.request_count,
            flow.events.clone(),
            flow.bootstrap_completed_steps,
            flow.bootstrap_pending_steps.clone(),
            flow.bootstrap_status_active,
        )
    };
    let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let mut modern = HeaderMap::new();
    modern.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(MODERN_PROTOCOL_VERSION),
    );
    let response = fixture
        .send(&fixture.workspace_url, notification.clone(), modern)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(response.bytes().await.unwrap().is_empty());
    assert!(!fixture.ready().await);
    let after = {
        let app = fixture.app.lock().await;
        let flow = app
            .flows
            .iter()
            .find(|flow| flow.workspace_id == fixture.workspace_id)
            .unwrap();
        (
            app.request_count,
            flow.events.clone(),
            flow.bootstrap_completed_steps,
            flow.bootstrap_pending_steps.clone(),
            flow.bootstrap_status_active,
        )
    };
    assert_eq!(
        after, before,
        "modern notification must not advance legacy setup"
    );
    let response = fixture
        .send(&fixture.workspace_url, notification, HeaderMap::new())
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(
        fixture.ready().await,
        "the legacy notification must still complete setup"
    );
}

#[tokio::test]
async fn modern_workspace_notifications_keep_workspace_log_attribution() {
    let mut fixture = Fixture::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(MODERN_PROTOCOL_VERSION),
    );
    let response = fixture
        .send(
            &fixture.workspace_url,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            headers,
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(response.bytes().await.unwrap().is_empty());
    assert!(!fixture.ready().await);
    let logs = fixture.take_logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].0.as_ref(), Some(&fixture.workspace_id));
    assert!(logs[0].1.contains("notifications/initialized"));
    assert!(!logs[0].1.contains("Worker gateway"));
    {
        let app = fixture.app.lock().await;
        assert_eq!(app.request_count, 0);
        assert!(app.flows.is_empty());
    }

    let response = fixture
        .send(
            &fixture.worker_url,
            modern_body("server/discover", json!({})),
            modern_headers("server/discover", None),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = body(response).await;
    let logs = fixture.take_logs();
    assert_eq!(logs.len(), 2);
    for (workspace_id, message) in logs {
        assert!(workspace_id.is_none());
        assert!(message.starts_with("POST workspace=Worker gateway "));
    }
    assert!(!fixture.ready().await);
}

#[tokio::test]
async fn partial_modern_routing_headers_cannot_execute_legacy_mutations() {
    let fixture = Fixture::new().await;
    for (name, value) in [("mcp-method", "tools/call"), ("mcp-name", "write")] {
        let mut partial = HeaderMap::new();
        partial.insert(name, HeaderValue::from_static(value));
        let response = fixture
            .send(
                &fixture.workspace_url,
                json!({
                    "jsonrpc": "2.0", "id": name, "method": "tools/call",
                    "params": { "name": "write", "arguments": {
                        "path": "must-not-exist.txt", "content": "bad"
                    }}
                }),
                partial,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let payload = body(response).await;
        assert_eq!(payload["id"], name);
        assert_eq!(payload["error"]["code"], -32602);
        assert!(!fixture.workspace.join("must-not-exist.txt").exists());
    }
    assert!(!fixture.ready().await);
    let app = fixture.app.lock().await;
    assert_eq!(app.request_count, 0);
    assert!(!app.remote_connected);
    assert!(app.flows.is_empty());
}

#[tokio::test]
async fn malformed_modern_requests_cannot_run_tools_or_establish_connection() {
    let fixture = Fixture::new().await;
    let write = modern_body(
        "tools/call",
        json!({
            "name": "write", "arguments": { "path": "must-not-exist.txt", "content": "bad" }
        }),
    );
    let response = fixture
        .send(
            &fixture.workspace_url,
            write,
            modern_headers("tools/call", Some("read")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let payload = body(response).await;
    assert_eq!(payload["id"], "modern-request");
    assert_eq!(payload["error"]["code"], -32020);
    assert!(!fixture.workspace.join("must-not-exist.txt").exists());
    let mut missing_metadata = modern_body("tools/list", json!({}));
    missing_metadata["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove(CLIENT_CAPABILITIES_META);
    let response = fixture
        .send(
            &fixture.workspace_url,
            missing_metadata,
            modern_headers("tools/list", None),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body(response).await["error"]["code"], -32602);
    let response = fixture
        .send(
            &fixture.workspace_url,
            json!({
                "jsonrpc": "1.0", "id": 1, "method": "initialize"
            }),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(!fixture.ready().await);
    let app = fixture.app.lock().await;
    assert_eq!(app.request_count, 0);
    assert!(!app.remote_connected);
    assert!(app.flows.is_empty());
}

#[tokio::test]
async fn modern_error_statuses_preserve_ids_and_do_not_erase_ready_connections() {
    let fixture = Fixture::new().await;
    fixture.modern("ping", json!({})).await;
    let mut unsupported = modern_body("tools/list", json!({}));
    unsupported["params"]["_meta"][PROTOCOL_VERSION_META] = json!("2099-01-01");
    let mut headers = modern_headers("tools/list", None);
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static("2099-01-01"),
    );
    let response = fixture
        .send(&fixture.workspace_url, unsupported, headers)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let payload = body(response).await;
    assert_eq!(payload["id"], "modern-request");
    assert_eq!(payload["error"]["code"], -32022);
    assert!(
        payload["error"]["data"]["supported"]
            .as_array()
            .unwrap()
            .contains(&json!(MODERN_PROTOCOL_VERSION))
    );
    for method in ["unknown/method", "initialize"] {
        let response = fixture
            .send(
                &fixture.workspace_url,
                modern_body(method, json!({})),
                modern_headers(method, None),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(body(response).await["error"]["code"], -32601);
    }
    assert!(fixture.ready().await);
    assert!(
        fixture
            .app
            .lock()
            .await
            .flows
            .iter()
            .all(|flow| !flow.bootstrap_status_active)
    );
}

#[tokio::test]
async fn discovery_authority_and_workspace_status_remain_isolated() {
    let fixture = Fixture::new().await;
    for method in ["server/discover", "tools/list"] {
        let response = fixture
            .send(
                &fixture.worker_url,
                modern_body(method, json!({})),
                modern_headers(method, None),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            body(response).await["result"]["_meta"][SERVER_INFO_META]["name"],
            "moondesk-worker-gateway"
        );
        assert!(!fixture.ready().await);
        assert!(!fixture.app.lock().await.remote_connected);
    }
    let workspace_b = fixture.root.join("workspace-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    let added = add_workspace(&fixture.app, "Workspace B".into(), workspace_b)
        .await
        .unwrap();
    let response = fixture
        .send(
            &format!("{}/{}/mcp", fixture.base, added.mcp_slug),
            modern_body("server/discover", json!({})),
            modern_headers("server/discover", None),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!fixture.ready().await);
    assert!(
        fixture
            .app
            .lock()
            .await
            .workspace_connection_ready(&added.id)
    );

    let mut headers = modern_headers("server/discover", None);
    headers.insert(
        HOST_CONTROL_HEADER,
        HeaderValue::from_static("test-protocol-host-token"),
    );
    let response = fixture
        .send(
            &fixture.workspace_url,
            modern_body("server/discover", json!({})),
            headers,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body(response).await["result"]["_meta"][SERVER_INFO_META]["name"],
        "moondesk-local-workers"
    );
    assert!(fixture.ready().await);
}

#[tokio::test]
async fn stateless_client_close_cannot_disconnect_other_clients_or_workspaces() {
    let fixture = Fixture::new().await;
    fixture.modern("ping", json!({})).await;
    for url in [&fixture.workspace_url, &fixture.worker_url] {
        for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
            let response = fixture
                .client
                .request(method, url)
                .header("mcp-protocol-version", MODERN_PROTOCOL_VERSION)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[header::ALLOW], "POST");
            assert!(fixture.ready().await);
        }
    }
    let response = fixture
        .client
        .delete(&fixture.workspace_url)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(fixture.ready().await);
    assert!(fixture.app.lock().await.remote_connected);
    let forbidden = fixture
        .client
        .post(&fixture.workspace_url)
        .header(header::ORIGIN, "https://untrusted.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(modern_body("server/discover", json!({})).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let missing = fixture
        .client
        .post(format!("{}/invalid-secret/mcp", fixture.base))
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(fixture.ready().await);
}

#[tokio::test]
async fn partial_modern_metadata_never_executes_a_legacy_mutation() {
    let fixture = Fixture::new().await;
    for meta in [
        json!({ CLIENT_CAPABILITIES_META: {} }),
        json!({ "io.modelcontextprotocol/clientInfo": { "name": "client", "version": "1" } }),
        json!({ "io.modelcontextprotocol/logLevel": "debug" }),
        json!({ PROTOCOL_VERSION_META: MODERN_PROTOCOL_VERSION, CLIENT_CAPABILITIES_META: {},
            "io.modelcontextprotocol/clientInfo": "invalid" }),
    ] {
        let mut request = modern_body(
            "tools/call",
            json!({
                "name": "write", "arguments": { "path": "must-not-exist.txt", "content": "bad" }
            }),
        );
        request["params"]["_meta"] = meta;
        let response = fixture
            .send(&fixture.workspace_url, request, HeaderMap::new())
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body(response).await["error"]["code"], -32602);
        assert!(!fixture.workspace.join("must-not-exist.txt").exists());
    }
    let response = fixture
        .send(
            &fixture.workspace_url,
            modern_body("initialize", json!({})),
            modern_headers("initialize", None),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let app = fixture.app.lock().await;
    assert!(!app.workspace_connection_ready(&fixture.workspace_id));
    assert!(!app.remote_connected);
    assert_eq!(app.request_count, 0);
    assert!(
        app.flows.is_empty(),
        "rejected modern initialize must not start legacy setup"
    );
}

#[tokio::test]
async fn a_tool_domain_error_still_establishes_a_working_connection() {
    let fixture = Fixture::new().await;
    let rejected = fixture
        .send(
            &fixture.workspace_url,
            modern_body("unknown/method", json!({})),
            modern_headers("unknown/method", None),
        )
        .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    assert!(!fixture.ready().await);
    let missing = fixture
        .modern(
            "tools/call",
            json!({ "name": "read", "arguments": { "path": "missing.txt" } }),
        )
        .await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(
        fixture.ready().await,
        "tool failure is a successful protocol exchange"
    );
}

#[tokio::test]
async fn legacy_responses_are_validated_without_connection_activity() {
    let fixture = Fixture::new().await;
    for error in [
        json!(false),
        json!({}),
        json!({ "code": "bad", "message": "failed" }),
        json!({ "code": 1.5, "message": "failed" }),
        json!({ "code": -32603, "message": false }),
    ] {
        let response = fixture
            .send(
                &fixture.workspace_url,
                json!({ "jsonrpc": "2.0", "id": 1, "error": error }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body(response).await["error"]["code"], -32600);
    }
    for payload in [
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
        json!({ "jsonrpc": "2.0", "id": 1,
            "error": { "code": -32603, "message": "failed" } }),
    ] {
        let response = fixture
            .send(&fixture.workspace_url, payload, HeaderMap::new())
            .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(response.bytes().await.unwrap().is_empty());
    }
    let app = fixture.app.lock().await;
    assert_eq!(app.request_count, 0);
    assert!(!app.remote_connected);
    assert!(!app.workspace_connection_ready(&fixture.workspace_id));
    assert!(app.flows.is_empty());
}

#[tokio::test]
async fn requests_admitted_before_a_connection_reset_cannot_restore_ready_or_flow() {
    let fixture = Fixture::new().await;
    let request: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}
    }))
    .unwrap();
    for global_reset in [false, true] {
        let mut app = fixture.app.lock().await;
        let old_generation = app
            .workspace_connection_generation(&fixture.workspace_id)
            .unwrap();
        assert!(record_connection_request_start(
            &mut app,
            &fixture.workspace_id,
            old_generation,
            "tools/list"
        ));
        let request_count = app.request_count;
        if global_reset {
            app.clear_remote_connection_state();
        } else {
            app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
                workspace_id: fixture.workspace_id.clone(),
                connected: false,
            });
        }
        assert!(!record_connection_request_start(
            &mut app,
            &fixture.workspace_id,
            old_generation,
            "tools/list"
        ));
        assert!(!record_connection_request_completed(
            &mut app,
            &fixture.workspace_id,
            old_generation,
            &request,
            "tools/list",
            true
        ));
        assert_eq!(app.request_count, request_count);
        assert!(!app.workspace_connection_ready(&fixture.workspace_id));
        assert!(!app.remote_connected);
        assert!(app.flows.iter().all(|flow| !flow.bootstrap_status_active));
        let new_generation = app
            .workspace_connection_generation(&fixture.workspace_id)
            .unwrap();
        assert_ne!(new_generation, old_generation);
        assert!(record_connection_request_start(
            &mut app,
            &fixture.workspace_id,
            new_generation,
            "tools/list"
        ));
        assert!(record_connection_request_completed(
            &mut app,
            &fixture.workspace_id,
            new_generation,
            &request,
            "tools/list",
            true
        ));
        assert!(app.workspace_connection_ready(&fixture.workspace_id));
    }
}

#[tokio::test]
async fn url_rotation_resets_only_its_workspace_and_rejects_the_old_connection_generation() {
    let fixture = Fixture::new().await;
    fixture.modern("ping", json!({})).await;
    let workspace_b = fixture.root.join("workspace-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    let added = add_workspace(&fixture.app, "Workspace B".into(), workspace_b)
        .await
        .unwrap();
    let second_url = format!("{}/{}/mcp", fixture.base, added.mcp_slug);
    let second = fixture
        .send(
            &second_url,
            modern_body("ping", json!({})),
            modern_headers("ping", None),
        )
        .await;
    assert_eq!(second.status(), StatusCode::OK);
    let old_generation = fixture
        .app
        .lock()
        .await
        .workspace_connection_generation(&fixture.workspace_id)
        .unwrap();
    let slug = crate::state::rotate_workspace_secret(&fixture.app, &fixture.workspace_id)
        .await
        .unwrap();
    {
        let app = fixture.app.lock().await;
        assert!(!app.workspace_connection_ready(&fixture.workspace_id));
        assert!(app.workspace_connection_ready(&added.id));
        assert!(!app.workspace_connection_is_current(&fixture.workspace_id, old_generation));
    }
    let rejected = fixture
        .send(
            &fixture.workspace_url,
            modern_body("ping", json!({})),
            modern_headers("ping", None),
        )
        .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    let new_url = format!("{}/{slug}/mcp", fixture.base);
    let accepted = fixture
        .send(
            &new_url,
            modern_body("ping", json!({})),
            modern_headers("ping", None),
        )
        .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    assert!(fixture.ready().await);
}

#[tokio::test]
#[ignore = "requires npm ci --prefix tests/mcp-client --ignore-scripts"]
async fn official_mcp_sdk_legacy_and_modern_clients() {
    let fixture = Fixture::new().await;
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mcp-client/client-smoke.mjs");
    let mut command = tokio::process::Command::new("node");
    command
        .arg(script)
        .arg(&fixture.workspace_url)
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("official SDK smoke must finish")
        .expect("start Node SDK client");
    assert!(
        output.status.success(),
        "SDK failure: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["clients"].as_array().unwrap().len(), 3);
    assert!(fixture.ready().await);
    assert!(
        fixture
            .app
            .lock()
            .await
            .flows
            .iter()
            .all(|flow| !flow.bootstrap_status_active)
    );
}
