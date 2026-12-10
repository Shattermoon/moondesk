//! Request-local MCP compatibility. Transport validation runs before routing tools or
//! updating connection UI state; a later request never inherits another client's era.
//!
//! Sources: MCP 2026-07-28 base protocol and Streamable HTTP specification.
use axum::http::HeaderMap;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
pub const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SUPPORTED_VERSIONS: &[&str] = &[
    MODERN_PROTOCOL_VERSION,
    LEGACY_PROTOCOL_VERSION,
    "2025-06-18",
];
pub const PROTOCOL_VERSION_META: &str = "io.modelcontextprotocol/protocolVersion";
pub const CLIENT_CAPABILITIES_META: &str = "io.modelcontextprotocol/clientCapabilities";
pub const CLIENT_INFO_META: &str = "io.modelcontextprotocol/clientInfo";
pub const SERVER_INFO_META: &str = "io.modelcontextprotocol/serverInfo";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Legacy,
    Modern,
}

#[derive(Debug)]
pub struct ProtocolError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl ProtocolError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn header(name: &str) -> Self {
        Self::new(
            -32020,
            format!(
                "Header mismatch: {name} is missing, malformed, or does not match the request body"
            ),
        )
    }

    fn unsupported(requested: &str) -> Self {
        Self {
            code: -32022,
            message: "Unsupported MCP protocol version".into(),
            data: Some(json!({ "supported": SUPPORTED_VERSIONS, "requested": requested })),
        }
    }

    pub fn response(&self, body: &Value) -> Value {
        let mut response = json!({
            "jsonrpc": "2.0",
            "error": { "code": self.code, "message": self.message }
        });
        if let Some(id) = body.get("id").filter(|id| valid_id(id)) {
            response["id"] = id.clone();
        }
        if let Some(data) = &self.data {
            response["error"]["data"] = data.clone();
        }
        response
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn is_legacy_version(version: &str) -> bool {
    SUPPORTED_VERSIONS[1..].contains(&version)
}

pub fn initialize_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|requested| {
            SUPPORTED_VERSIONS[1..]
                .iter()
                .copied()
                .find(|version| *version == requested)
        })
        .unwrap_or(LEGACY_PROTOCOL_VERSION)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ProtocolError> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(ProtocolError::header(name));
    }
    value
        .to_str()
        .map(Some)
        .map_err(|_| ProtocolError::header(name))
}

fn require_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, ProtocolError> {
    header(headers, name)?.ok_or_else(|| ProtocolError::header(name))
}

fn decode_name(value: &str) -> Result<String, ProtocolError> {
    if let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|value| value.strip_suffix("?="))
    {
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| ProtocolError::header("Mcp-Name"))?;
        return String::from_utf8(bytes).map_err(|_| ProtocolError::header("Mcp-Name"));
    }
    if value.trim_matches(|ch: char| ch.is_ascii_whitespace()) != value
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || matches!(byte, b' ' | b'\t'))
    {
        return Err(ProtocolError::header("Mcp-Name"));
    }
    Ok(value.to_string())
}

/// Validate a complete message before trusted routing metadata is inserted.
pub fn validate_http(headers: &HeaderMap, body: &Value) -> Result<Protocol, ProtocolError> {
    if !body.is_object() || body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(ProtocolError::new(
            -32600,
            "Invalid request: expected a JSON-RPC 2.0 object",
        ));
    }
    if body.get("id").is_some_and(|id| !valid_id(id)) {
        return Err(ProtocolError::new(
            -32600,
            "Invalid request: id must be a string or integer",
        ));
    }
    let version_header = header(headers, "mcp-protocol-version")?;
    let Some(method) = body.get("method").and_then(Value::as_str) else {
        // Legacy Streamable HTTP can carry a client response. There are no
        // server-to-client requests in MoonDesk, so accept it without UI activity.
        let valid_response = !body
            .as_object()
            .is_some_and(|object| object.contains_key("method"))
            && body.get("id").is_some()
            && (body.get("result").is_some() != body.get("error").is_some())
            && body.get("error").is_none_or(|error| {
                error.is_object()
                    && error
                        .get("code")
                        .is_some_and(|code| code.is_i64() || code.is_u64())
                    && error.get("message").is_some_and(Value::is_string)
            });
        if valid_response && version_header.is_none_or(is_legacy_version) {
            return Ok(Protocol::Legacy);
        }
        return Err(ProtocolError::new(
            -32600,
            "Invalid request: missing method",
        ));
    };
    if method.is_empty() {
        return Err(ProtocolError::new(-32600, "Invalid request: empty method"));
    }
    if body.get("params").is_some_and(|params| !params.is_object()) {
        return Err(ProtocolError::new(
            -32602,
            "Invalid params: expected an object",
        ));
    }
    let meta = body.get("params").and_then(|params| params.get("_meta"));
    if meta.is_some_and(|meta| !meta.is_object()) {
        return Err(ProtocolError::new(
            -32602,
            "Invalid params: _meta must be an object",
        ));
    }
    let notification = method.starts_with("notifications/");
    if (notification && body.get("id").is_some()) || (!notification && body.get("id").is_none()) {
        return Err(ProtocolError::new(
            -32600,
            "Invalid request: requests require an id and notifications must omit it",
        ));
    }
    // The 2026 transport defines no core HTTP notification headers. Keep legacy
    // notifications accepted, but never infer another request's protocol version.
    if notification {
        if let Some(version) = version_header {
            if version == MODERN_PROTOCOL_VERSION {
                return Ok(Protocol::Modern);
            }
            if !is_legacy_version(version) {
                return Err(ProtocolError::unsupported(version));
            }
        }
        return Ok(Protocol::Legacy);
    }
    let version_value = meta.and_then(|meta| meta.get(PROTOCOL_VERSION_META));
    let has_modern_envelope = meta.is_some_and(|meta| {
        [
            PROTOCOL_VERSION_META,
            CLIENT_CAPABILITIES_META,
            CLIENT_INFO_META,
            "io.modelcontextprotocol/logLevel",
        ]
        .iter()
        .any(|key| meta.get(*key).is_some())
    });
    let modern = method == "server/discover"
        || has_modern_envelope
        || headers.contains_key("mcp-method")
        || headers.contains_key("mcp-name")
        || version_header.is_some_and(|version| !is_legacy_version(version));
    if !modern {
        // Some legacy clients omit the header. Accept single-message requests
        // for compatibility without advertising the older batch-capable revision.
        return Ok(Protocol::Legacy);
    }
    if version_value.is_none()
        && let Some(version) = version_header
            .filter(|version| !is_legacy_version(version) && *version != MODERN_PROTOCOL_VERSION)
    {
        return Err(ProtocolError::unsupported(version));
    }
    let version = version_value.and_then(Value::as_str).ok_or_else(|| {
        ProtocolError::new(
            -32602,
            "Invalid params: _meta requires io.modelcontextprotocol/protocolVersion",
        )
    })?;
    if !meta
        .and_then(|meta| meta.get(CLIENT_CAPABILITIES_META))
        .is_some_and(Value::is_object)
    {
        return Err(ProtocolError::new(
            -32602,
            "Invalid params: _meta requires an object io.modelcontextprotocol/clientCapabilities",
        ));
    }
    // clientInfo is optional and never authority, but its required identity
    // fields must be well-formed when a client supplies it.
    if let Some(info) = meta.and_then(|meta| meta.get(CLIENT_INFO_META))
        && (!info.is_object()
            || !["name", "version"]
                .iter()
                .all(|key| info.get(*key).is_some_and(Value::is_string)))
    {
        return Err(ProtocolError::new(
            -32602,
            "Invalid params: clientInfo requires string name and version",
        ));
    }
    if require_header(headers, "mcp-protocol-version")? != version {
        return Err(ProtocolError::header("MCP-Protocol-Version"));
    }
    if require_header(headers, "mcp-method")? != method {
        return Err(ProtocolError::header("Mcp-Method"));
    }
    if let Some(parameter) = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    } {
        let name = body
            .get("params")
            .and_then(|params| params.get(parameter))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::new(
                    -32602,
                    format!("Invalid params: {method} requires {parameter}"),
                )
            })?;
        if decode_name(require_header(headers, "mcp-name")?)? != name {
            return Err(ProtocolError::header("Mcp-Name"));
        }
    }
    if version == MODERN_PROTOCOL_VERSION {
        Ok(Protocol::Modern)
    } else if is_legacy_version(version) {
        Ok(Protocol::Legacy)
    } else {
        Err(ProtocolError::unsupported(version))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn request(method: &str) -> Value {
        json!({
            "jsonrpc": "2.0", "id": "request-1", "method": method,
            "params": { "_meta": {
                PROTOCOL_VERSION_META: MODERN_PROTOCOL_VERSION,
                CLIENT_CAPABILITIES_META: {}
            }}
        })
    }

    fn headers(method: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "mcp-protocol-version",
            HeaderValue::from_static(MODERN_PROTOCOL_VERSION),
        );
        headers.insert("mcp-method", HeaderValue::from_str(method).unwrap());
        headers
    }

    #[test]
    fn modern_metadata_is_validated_independently_on_every_request() {
        for method in ["server/discover", "tools/list", "ping"] {
            let mut body = request(method);
            assert_eq!(
                validate_http(&headers(method), &body).unwrap(),
                Protocol::Modern
            );
            body["params"]["_meta"]
                .as_object_mut()
                .unwrap()
                .remove(CLIENT_CAPABILITIES_META);
            assert_eq!(
                validate_http(&headers(method), &body).unwrap_err().code,
                -32602
            );
        }
    }

    #[test]
    fn missing_duplicate_and_mismatched_headers_fail_closed() {
        let body = request("tools/list");
        for name in ["mcp-protocol-version", "mcp-method"] {
            let mut missing = headers("tools/list");
            missing.remove(name);
            assert_eq!(validate_http(&missing, &body).unwrap_err().code, -32020);
            let mut duplicate = headers("tools/list");
            duplicate.append(name, duplicate[name].clone());
            assert_eq!(validate_http(&duplicate, &body).unwrap_err().code, -32020);
        }
        let wrong = headers("tools/call");
        assert_eq!(validate_http(&wrong, &body).unwrap_err().code, -32020);
    }

    #[test]
    fn named_request_headers_support_unicode_whitespace_and_literal_sentinels() {
        for name in ["read", "Hello, 世界", " padded ", "=?base64?literal?="] {
            let mut body = request("tools/call");
            body["params"]["name"] = json!(name);
            let mut headers = headers("tools/call");
            let encoded = format!("=?base64?{}?=", STANDARD.encode(name));
            headers.insert("mcp-name", HeaderValue::from_str(&encoded).unwrap());
            assert_eq!(validate_http(&headers, &body).unwrap(), Protocol::Modern);
        }
    }

    #[test]
    fn named_request_headers_reject_wrong_missing_and_invalid_encoded_names() {
        let mut body = request("tools/call");
        body["params"]["name"] = json!("read");
        for name in [
            None,
            Some("write"),
            Some("=?base64?bad@?="),
            Some("=?base64?/w==?="),
            Some(" read "),
        ] {
            let mut headers = headers("tools/call");
            if let Some(name) = name {
                headers.insert("mcp-name", HeaderValue::from_str(name).unwrap());
            }
            assert_eq!(validate_http(&headers, &body).unwrap_err().code, -32020);
        }
    }

    #[test]
    fn unsupported_version_error_preserves_request_id_and_lists_supported_versions() {
        let mut body = request("tools/list");
        body["params"]["_meta"][PROTOCOL_VERSION_META] = json!("2099-01-01");
        let mut headers = headers("tools/list");
        headers.insert(
            "mcp-protocol-version",
            HeaderValue::from_static("2099-01-01"),
        );
        let error = validate_http(&headers, &body).unwrap_err();
        assert_eq!(error.code, -32022);
        let response = error.response(&body);
        assert_eq!(response["id"], "request-1");
        assert_eq!(response["error"]["data"]["requested"], "2099-01-01");
        assert_eq!(
            response["error"]["data"]["supported"],
            json!(SUPPORTED_VERSIONS)
        );
    }

    #[test]
    fn legacy_requests_do_not_need_modern_headers_or_capabilities() {
        for method in ["initialize", "tools/list", "ping"] {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method });
            assert_eq!(
                validate_http(&HeaderMap::new(), &body).unwrap(),
                Protocol::Legacy
            );
            for version in &SUPPORTED_VERSIONS[1..] {
                let mut headers = HeaderMap::new();
                headers.insert(
                    "mcp-protocol-version",
                    HeaderValue::from_str(version).unwrap(),
                );
                assert_eq!(validate_http(&headers, &body).unwrap(), Protocol::Legacy);
            }
        }
        assert_eq!(
            initialize_version(Some("2025-03-26")),
            LEGACY_PROTOCOL_VERSION
        );
        assert!(!SUPPORTED_VERSIONS.contains(&"2025-03-26"));
        assert_eq!(
            initialize_version(Some(MODERN_PROTOCOL_VERSION)),
            LEGACY_PROTOCOL_VERSION
        );
    }

    #[test]
    fn malformed_envelopes_and_notification_ids_are_rejected_before_dispatch() {
        for body in [
            json!([]),
            json!({ "jsonrpc": "1.0", "id": 1, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": null, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 1.5, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "method": "tools/call", "params": { "name": "write" } }),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "" }),
        ] {
            assert_eq!(
                validate_http(&HeaderMap::new(), &body).unwrap_err().code,
                -32600
            );
        }
        assert_eq!(
            validate_http(
                &HeaderMap::new(),
                &json!({
                    "jsonrpc": "2.0", "method": "notifications/initialized"
                })
            )
            .unwrap(),
            Protocol::Legacy
        );
    }

    #[test]
    fn partial_modern_envelopes_cannot_downgrade_to_legacy() {
        for (key, value) in [
            (CLIENT_CAPABILITIES_META, json!({})),
            (
                CLIENT_INFO_META,
                json!({ "name": "client", "version": "1" }),
            ),
            ("io.modelcontextprotocol/logLevel", json!("debug")),
        ] {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "write", "_meta": { key: value } }
            });
            assert_eq!(
                validate_http(&HeaderMap::new(), &body).unwrap_err().code,
                -32602
            );
        }
    }

    #[test]
    fn modern_routing_headers_require_a_complete_request_envelope() {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        for name in ["mcp-method", "mcp-name"] {
            let mut partial = HeaderMap::new();
            partial.insert(name, HeaderValue::from_static("ping"));
            assert_eq!(validate_http(&partial, &body).unwrap_err().code, -32602);
            assert_eq!(
                validate_http(
                    &partial,
                    &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                )
                .unwrap(),
                Protocol::Legacy,
                "routing headers must not change the separate notification path"
            );
        }
    }

    #[test]
    fn client_info_is_optional_but_must_have_valid_identity_fields_when_present() {
        let mut body = request("tools/list");
        assert_eq!(
            validate_http(&headers("tools/list"), &body).unwrap(),
            Protocol::Modern
        );
        for info in [
            Value::Null,
            json!("client"),
            json!([]),
            json!({}),
            json!({ "name": "client" }),
            json!({ "name": 1, "version": "1" }),
        ] {
            body["params"]["_meta"][CLIENT_INFO_META] = info;
            assert_eq!(
                validate_http(&headers("tools/list"), &body)
                    .unwrap_err()
                    .code,
                -32602
            );
        }
        body["params"]["_meta"][CLIENT_INFO_META] = json!({ "name": "client", "version": "1" });
        assert_eq!(
            validate_http(&headers("tools/list"), &body).unwrap(),
            Protocol::Modern
        );
    }

    #[test]
    fn legacy_error_responses_require_a_well_formed_error_object() {
        for error in [
            Value::Null,
            json!(false),
            json!("failure"),
            json!([]),
            json!({}),
            json!({ "code": -32603 }),
            json!({ "code": "-32603", "message": "failed" }),
            json!({ "code": 1.5, "message": "failed" }),
            json!({ "code": -32603, "message": false }),
        ] {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "error": error });
            assert_eq!(
                validate_http(&HeaderMap::new(), &body).unwrap_err().code,
                -32600
            );
        }
        let valid = json!({
            "jsonrpc": "2.0", "id": 1,
            "error": { "code": -32603, "message": "failed", "data": { "detail": 1 } }
        });
        assert_eq!(
            validate_http(&HeaderMap::new(), &valid).unwrap(),
            Protocol::Legacy
        );
        let mut both = valid;
        both["result"] = json!({});
        assert_eq!(
            validate_http(&HeaderMap::new(), &both).unwrap_err().code,
            -32600
        );
    }

    #[test]
    fn batch_only_legacy_revision_is_not_advertised_or_negotiated() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "mcp-protocol-version",
            HeaderValue::from_static("2025-03-26"),
        );
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        let error = validate_http(&headers, &body).unwrap_err();
        assert_eq!(error.code, -32022);
        assert_eq!(
            error.response(&body)["error"]["data"]["requested"],
            "2025-03-26"
        );
        assert_eq!(
            validate_http(&HeaderMap::new(), &json!([body]))
                .unwrap_err()
                .code,
            -32600
        );
    }

    #[test]
    fn legacy_responses_are_accepted_but_modern_responses_are_not_requests() {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
        assert_eq!(
            validate_http(&HeaderMap::new(), &body).unwrap(),
            Protocol::Legacy
        );
        assert_eq!(
            validate_http(&headers("ping"), &body).unwrap_err().code,
            -32600
        );
    }
}
