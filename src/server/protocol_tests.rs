//! Real loopback HTTP regressions for legacy MCP compatibility and workspace readiness.
use super::*;
use crate::state::{AppState, Mode, ToolMode, ui_event_channel};
use tokio::sync::Mutex;

struct Fixture {
    app: SharedState,
    client: reqwest::Client,
    base: String,
    workspace_id: WorkspaceId,
    workspace_url: String,
    worker_url: String,
    root: PathBuf,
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

    async fn request(&self, method: &str, params: Value) -> Value {
        let response = self
            .send(
                &self.workspace_url,
                request_body(method, params),
                HeaderMap::new(),
            )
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

fn request_body(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": "legacy-request", "method": method, "params": params })
}

async fn body(response: reqwest::Response) -> Value {
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

#[tokio::test]
async fn cached_tool_requests_establish_and_preserve_readiness() {
    let fixture = Fixture::new().await;
    let result = fixture
        .request(
            "tools/call",
            json!({ "name": "read", "arguments": { "path": "fixture.txt" } }),
        )
        .await;
    assert_eq!(result["result"]["structuredContent"]["text"], "café 界");
    assert!(result["result"].get("resultType").is_none());
    assert!(fixture.ready().await);
    let catalog = fixture.request("tools/list", json!({})).await;
    assert!(
        catalog["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read")
    );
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
async fn legacy_handshake_repetition_does_not_reset_ready() {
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
        assert_eq!(initialize["result"]["serverInfo"]["name"], "moondesk");
        assert!(initialize["result"].get("resultType").is_none());
        assert_eq!(
            fixture.ready().await,
            iteration > 0,
            "a repeated initialize must preserve READY before the notification"
        );
        let notification = fixture
            .send(
                &fixture.workspace_url,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(notification.status(), StatusCode::ACCEPTED);
        assert!(notification.bytes().await.unwrap().is_empty());
        assert!(
            fixture.ready().await,
            "tools/list is optional for establishing readiness"
        );
        fixture.request("ping", json!({})).await;
        let app = fixture.app.lock().await;
        assert!(app.flows.iter().all(|flow| !flow.bootstrap_status_active));
    }
    let first = fixture.send(
        &fixture.workspace_url,
        request_body("tools/list", json!({})),
        HeaderMap::new(),
    );
    let second = fixture.send(
        &fixture.workspace_url,
        request_body("tools/list", json!({})),
        HeaderMap::new(),
    );
    let (first, second) = tokio::join!(first, second);
    for response in [first, second] {
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body(response).await["result"].get("resultType").is_none());
    }
    assert!(fixture.ready().await);
}

#[tokio::test]
async fn rejected_initialized_request_cannot_establish_readiness() {
    let fixture = Fixture::new().await;
    fixture
        .request(
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {} }),
        )
        .await;
    assert!(!fixture.ready().await);

    for already_ready in [false, true] {
        for id in [json!(1), json!("initialized-request"), Value::Null] {
            let rejected = fixture
                .send(
                    &fixture.workspace_url,
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "notifications/initialized",
                        "params": {}
                    }),
                    HeaderMap::new(),
                )
                .await;
            assert_eq!(rejected.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body(rejected).await["error"]["code"], -32603);
            assert_eq!(
                fixture.ready().await,
                already_ready,
                "an initialized request rejected for having an id cannot establish readiness"
            );
            {
                let app = fixture.app.lock().await;
                if already_ready {
                    assert!(
                        app.flows.iter().all(|flow| !flow.bootstrap_status_active),
                        "a rejected initialized request cannot reopen setup"
                    );
                } else {
                    assert!(
                        app.flows.iter().all(|flow| {
                            flow.bootstrap_completed_steps
                                < crate::state::flow_bootstrap_steps_total()
                        }),
                        "a rejected initialized request cannot complete the setup display"
                    );
                }
            }
        }

        let notification = fixture
            .send(
                &fixture.workspace_url,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(notification.status(), StatusCode::ACCEPTED);
        assert!(notification.bytes().await.unwrap().is_empty());
        assert!(fixture.ready().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn queued_move_keeps_other_workspaces_responsive_and_retains_its_request_lease() {
    let fixture = Fixture::new().await;
    let workspace_b = fixture.root.join("workspace-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    let added = add_workspace(&fixture.app, "Workspace B".into(), workspace_b)
        .await
        .unwrap();
    let (slug, root, runtime, command_jobs) = {
        let app = fixture.app.lock().await;
        let workspace = &app.workspaces[0];
        (
            workspace.mcp_slug.clone(),
            workspace.root.to_string_lossy().into_owned(),
            app.workspace_runtimes[&workspace.id].clone(),
            app.command_jobs.clone(),
        )
    };
    let (ui_events, _ui_receiver) = ui_event_channel();
    let server_state = ServerState {
        app: fixture.app.clone(),
        browser_runtime: None,
        command_jobs,
        ui_events,
        host_control_token: Arc::from("test-queued-move-host-token"),
    };
    let move_lock = crate::workspace_tools::workspace_move_lock_for_test(&root).unwrap();
    let owner_lock = Arc::clone(&move_lock);
    let (locked_sender, locked_receiver) = tokio::sync::oneshot::channel();
    let (ping_sender, ping_receiver) = std::sync::mpsc::channel();
    let (responsive_sender, responsive_receiver) = tokio::sync::oneshot::channel();
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let owner = std::thread::spawn(move || {
        let _guard = owner_lock.lock().unwrap();
        let _ = locked_sender.send(());
        // A native watchdog releases the lock even when the sole Tokio worker
        // is blocked, so the regression fails without hanging the test process.
        let responsive = ping_receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or(false);
        let _ = responsive_sender.send(responsive);
        if responsive {
            let _ = release_receiver.recv_timeout(Duration::from_secs(10));
        }
    });
    locked_receiver.await.unwrap();

    let move_state = server_state.clone();
    let request = tokio::spawn(async move {
        post_mcp(
            AxumPath(slug),
            State(move_state),
            Bytes::from(
                request_body(
                    "tools/call",
                    json!({
                        "name": "run_command",
                        "arguments": { "command": "mv fixture.txt moved.txt" }
                    }),
                )
                .to_string(),
            ),
        )
        .await
    });
    let reached_move_lock = tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&move_lock) < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_ok();
    let ping = tokio::spawn(async move {
        let response = post_mcp(
            AxumPath(added.mcp_slug),
            State(server_state),
            Bytes::from(request_body("ping", json!({})).to_string()),
        )
        .await;
        let _ = ping_sender.send(response.status() == StatusCode::OK);
    });
    let responsive = responsive_receiver.await.unwrap();
    let lease_retained = if responsive && reached_move_lock {
        runtime.revoke();
        request.abort();
        tokio::task::yield_now().await;
        runtime.in_flight_requests() == 1 && !request.is_finished()
    } else {
        false
    };
    let _ = release_sender.send(());
    let _ = tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .expect("the admitted move must finish after its lock is released");
    tokio::time::timeout(Duration::from_secs(10), ping)
        .await
        .unwrap()
        .unwrap();
    tokio::task::spawn_blocking(move || owner.join().unwrap())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), runtime.wait_for_drain())
        .await
        .expect("completed move must release the workspace admission lease");

    assert!(
        reached_move_lock,
        "the move must reach the contested workspace lock"
    );
    assert!(
        responsive,
        "a queued move cannot block another workspace's ping"
    );
    assert!(
        lease_retained,
        "cancellation cannot release an unfinished move's lease"
    );
    assert_eq!(runtime.in_flight_requests(), 0);
    assert!(!std::path::Path::new(&root).join("fixture.txt").exists());
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(&root).join("moved.txt")).unwrap(),
        "café 界"
    );
}

#[tokio::test]
async fn unsupported_discovery_preserves_the_legacy_fallback_sequence() {
    let fixture = Fixture::new().await;
    for already_ready in [false, true] {
        let discovery = fixture
            .send(
                &fixture.workspace_url,
                json!({ "jsonrpc": "2.0", "id": "openai-mcp-discovery", "method": "server/discover" }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(discovery.status(), StatusCode::OK);
        let discovery = body(discovery).await;
        assert_eq!(discovery["id"], "openai-mcp-discovery");
        assert_eq!(discovery["error"]["code"], -32601);
        assert_eq!(fixture.ready().await, already_ready);
        assert!(
            fixture
                .app
                .lock()
                .await
                .flows
                .iter()
                .all(|flow| !flow.bootstrap_status_active)
        );
        let initialize = fixture
            .request(
                "initialize",
                json!({ "protocolVersion": "2025-11-25", "capabilities": {} }),
            )
            .await;
        assert_eq!(initialize["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(fixture.ready().await, already_ready);
        let notification = fixture
            .send(
                &fixture.workspace_url,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(notification.status(), StatusCode::ACCEPTED);
        assert!(notification.bytes().await.unwrap().is_empty());
        assert!(fixture.ready().await);
        let read = fixture
            .request(
                "tools/call",
                json!({ "name": "read", "arguments": { "path": "fixture.txt" } }),
            )
            .await;
        assert_eq!(read["result"]["structuredContent"]["text"], "café 界");
    }
}

#[tokio::test]
async fn workspace_notifications_keep_workspace_log_attribution() {
    let mut fixture = Fixture::new().await;
    let response = fixture
        .send(
            &fixture.workspace_url,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(response.bytes().await.unwrap().is_empty());
    assert!(
        !fixture.ready().await,
        "an unsolicited notification is not a completed handshake"
    );
    let logs = fixture.take_logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].0.as_ref(), Some(&fixture.workspace_id));
    assert!(logs[0].1.contains("notifications/initialized"));
    assert!(!logs[0].1.contains("Worker gateway"));

    let response = fixture
        .send(
            &fixture.worker_url,
            request_body(
                "initialize",
                json!({ "protocolVersion": "2025-11-25", "capabilities": {} }),
            ),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body(response).await["result"]["serverInfo"]["name"],
        "moondesk-worker-gateway"
    );
    let logs = fixture.take_logs();
    assert_eq!(logs.len(), 2);
    for (workspace_id, message) in logs {
        assert!(workspace_id.is_none());
        assert!(message.starts_with("POST workspace=Worker gateway "));
    }
    assert!(!fixture.ready().await);
}

#[tokio::test]
async fn worker_setup_and_workspace_readiness_remain_isolated() {
    let fixture = Fixture::new().await;
    for method in ["initialize", "tools/list", "ping"] {
        let response = fixture
            .send(
                &fixture.worker_url,
                request_body(
                    method,
                    json!({ "protocolVersion": "2025-11-25", "capabilities": {} }),
                ),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let result = body(response).await;
        assert!(result.get("error").is_none());
        if method == "initialize" {
            assert_eq!(
                result["result"]["serverInfo"]["name"],
                "moondesk-worker-gateway"
            );
        }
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
            request_body("ping", json!({})),
            HeaderMap::new(),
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

    let mut headers = HeaderMap::new();
    headers.insert(
        HOST_CONTROL_HEADER,
        HeaderValue::from_static("test-protocol-host-token"),
    );
    let response = fixture
        .send(
            &fixture.workspace_url,
            request_body(
                "initialize",
                json!({ "protocolVersion": "2025-11-25", "capabilities": {} }),
            ),
            headers,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body(response).await["result"]["serverInfo"]["name"],
        "moondesk-local-workers"
    );
    assert!(!fixture.ready().await);
    fixture.request("tools/list", json!({})).await;
    assert!(fixture.ready().await);
    assert!(
        fixture
            .app
            .lock()
            .await
            .workspace_connection_ready(&added.id)
    );
}

#[tokio::test]
async fn stateless_client_close_cannot_disconnect_other_clients_or_workspaces() {
    let fixture = Fixture::new().await;
    fixture.request("ping", json!({})).await;
    let workspace_b = fixture.root.join("workspace-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    let added = add_workspace(&fixture.app, "Workspace B".into(), workspace_b)
        .await
        .unwrap();
    let second_url = format!("{}/{}/mcp", fixture.base, added.mcp_slug);
    let second = fixture
        .send(
            &second_url,
            request_body("ping", json!({})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(second.status(), StatusCode::OK);
    for (url, acknowledgement) in [
        (&fixture.workspace_url, json!({ "status": "ok" })),
        (&fixture.worker_url, json!({})),
    ] {
        let response = fixture.client.get(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let response = fixture.client.delete(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await, acknowledgement);
        assert!(fixture.ready().await);
        assert!(
            fixture
                .app
                .lock()
                .await
                .workspace_connection_ready(&added.id)
        );
    }
    assert!(fixture.app.lock().await.remote_connected);
    let forbidden = fixture
        .client
        .post(&fixture.workspace_url)
        .header(header::ORIGIN, "https://untrusted.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(request_body("ping", json!({})).to_string())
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
async fn a_tool_domain_error_still_establishes_a_working_connection() {
    let fixture = Fixture::new().await;
    let rejected = fixture.request("unknown/method", json!({})).await;
    assert_eq!(rejected["error"]["code"], -32601);
    assert!(!fixture.ready().await);
    let missing = fixture
        .request(
            "tools/call",
            json!({ "name": "read", "arguments": { "path": "missing.txt" } }),
        )
        .await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(
        fixture.ready().await,
        "tool failure is a successful protocol exchange"
    );
    let rejected = fixture.request("unknown/method", json!({})).await;
    assert_eq!(rejected["error"]["code"], -32601);
    assert!(fixture.ready().await);
}

#[tokio::test]
async fn legacy_non_request_messages_do_not_create_connection_activity() {
    let fixture = Fixture::new().await;
    for payload in [
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
        json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32603, "message": "failed" } }),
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
async fn invalid_legacy_requests_cannot_establish_readiness() {
    let fixture = Fixture::new().await;
    for (payload, code) in [
        ("{", -32700),
        ("[]", -32600),
        (r#"{"id":1,"method":"tools/list"}"#, -32600),
    ] {
        let response = fixture
            .client
            .post(&fixture.workspace_url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body(response).await["error"]["code"], code);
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
    fixture.request("ping", json!({})).await;
    let workspace_b = fixture.root.join("workspace-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    let added = add_workspace(&fixture.app, "Workspace B".into(), workspace_b)
        .await
        .unwrap();
    let second_url = format!("{}/{}/mcp", fixture.base, added.mcp_slug);
    let second = fixture
        .send(
            &second_url,
            request_body("ping", json!({})),
            HeaderMap::new(),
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
            request_body("ping", json!({})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    let new_url = format!("{}/{slug}/mcp", fixture.base);
    let accepted = fixture
        .send(&new_url, request_body("ping", json!({})), HeaderMap::new())
        .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    assert!(fixture.ready().await);
}

#[tokio::test]
#[ignore = "requires npm ci --prefix tests/mcp-client --ignore-scripts"]
async fn official_mcp_sdk_legacy_clients() {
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
    assert_eq!(report["clients"].as_array().unwrap().len(), 2);
    assert!(
        report["clients"]
            .as_array()
            .unwrap()
            .iter()
            .all(|client| client["era"] == "legacy")
    );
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
