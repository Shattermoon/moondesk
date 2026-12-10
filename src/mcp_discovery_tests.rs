use super::*;
use crate::mcp_protocol::{MODERN_PROTOCOL_VERSION, SERVER_INFO_META};

#[test]
fn discovery_advertises_tool_support_and_preserves_trusted_role_identity() {
    for (local, gateway, expected) in [
        (false, false, "moondesk"),
        (true, false, "moondesk-local-workers"),
        (false, true, "moondesk-worker-gateway"),
    ] {
        let request = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!("discovery-1")),
            method: "server/discover".into(),
            params: json!({ "_meta": {
                LOCAL_IDE_CORE_META_KEY: local,
                WORKER_GATEWAY_META_KEY: gateway
            }}),
        };
        let response = handle_discover(&request);
        assert_eq!(response.id, request.id);
        let result = response.result.unwrap();
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["ttlMs"], 0);
        assert_eq!(result["cacheScope"], "private");
        assert_eq!(result["_meta"][SERVER_INFO_META]["name"], expected);
        assert_eq!(result["_meta"][SERVER_INFO_META]["version"], SERVER_VERSION);
        assert_eq!(result["capabilities"], json!({ "tools": {} }));
        assert!(
            result["supportedVersions"]
                .as_array()
                .unwrap()
                .contains(&json!(MODERN_PROTOCOL_VERSION))
        );
        assert!(result.get("protocolVersion").is_none());
        assert!(result.get("serverInfo").is_none());
        assert_eq!(result.get("instructions").is_some(), local || gateway);
    }
}

#[test]
fn modern_result_metadata_does_not_replace_tool_metadata_or_change_errors() {
    let request = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params: json!({}),
    };
    let mut response = JsonRpcResponse::success(
        request.id.clone(),
        json!({
            "content": [], "_meta": { "example/tool": "preserved" }
        }),
    );
    complete_modern_result(&request, &mut response);
    let result = response.result.unwrap();
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["_meta"]["example/tool"], "preserved");
    assert_eq!(result["_meta"][SERVER_INFO_META]["name"], "moondesk");
    let mut error = JsonRpcResponse::error(request.id.clone(), -32601, "Unknown method".into());
    complete_modern_result(&request, &mut error);
    assert!(error.result.is_none());
    assert_eq!(error.error.unwrap().code, -32601);
}

#[test]
fn legacy_initialize_keeps_legacy_shape_and_negotiates_supported_legacy_versions() {
    for (requested, expected) in [
        ("2025-03-26", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        (MODERN_PROTOCOL_VERSION, "2025-11-25"),
        ("unknown", "2025-11-25"),
    ] {
        let request = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "initialize".into(),
            params: json!({ "protocolVersion": requested }),
        };
        let result = handle_initialize(&request, false, false).result.unwrap();
        assert_eq!(result["protocolVersion"], expected);
        assert_eq!(result["serverInfo"]["name"], "moondesk");
        assert!(result.get("resultType").is_none());
        assert!(result.get("_meta").is_none());
    }
}
