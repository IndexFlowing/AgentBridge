use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;

pub async fn mcp_diagnostics_layer(mut req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = uri.path().to_string();
    let is_mcp = path.starts_with("/mcp");

    // 1. 兼容 Gemini Web 对 /mcp 发起的 HEAD 探活（此时已通过 mcp_auth_middleware）
    if is_mcp && method == Method::HEAD {
        eprintln!("[MCP-Gateway] ──> HEAD {} => 200 OK", path);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::empty())
            .unwrap();
    }

    let raw_accept = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let client_wants_json =
        raw_accept.contains("application/json") || !raw_accept.contains("text/event-stream");
    let proto_ver = req
        .headers()
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();

    // 2. 兼容未携带完整 Accept 头导致 rmcp 返回 406 Not Acceptable
    if is_mcp && method == Method::POST {
        if !raw_accept.contains("application/json") || !raw_accept.contains("text/event-stream") {
            req.headers_mut().insert(
                header::ACCEPT,
                HeaderValue::from_static("application/json, text/event-stream"),
            );
        }
    }

    let session_id = req
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);

    // 3. 无状态模式下剥离客户端可能缓存的旧 Mcp-Session-Id，避免跨实例/重启后的陈旧头干扰
    if is_mcp && session_id.is_some() {
        req.headers_mut().remove("mcp-session-id");
    }

    let host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let auth = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            if s.len() > 14 {
                format!("{}...", &s[..14])
            } else {
                s.to_string()
            }
        });

    let req = if is_mcp && method == Method::POST {
        let (parts, body) = req.into_parts();
        let req_bytes = to_bytes(body, 1024 * 1024).await.unwrap_or_default();
        let req_preview: String = String::from_utf8_lossy(&req_bytes)
            .chars()
            .take(500)
            .collect();
        eprintln!(
            "[MCP-Gateway] ──> POST {} | Host: {} | ProtoVer: {} | Auth: {:?}",
            path, host, proto_ver, auth
        );
        eprintln!("[MCP-Gateway] ──> REQ BODY: {}", req_preview);
        Request::from_parts(parts, Body::from(req_bytes))
    } else {
        req
    };

    let start = std::time::Instant::now();
    let response = next.run(req).await;
    let elapsed = start.elapsed();
    let status = response.status();

    if is_mcp && status == StatusCode::FORBIDDEN {
        eprintln!(
            "[MCP-Gateway] ❌ Host 拦截 (403): Host='{}'. 如需使用 Tunnel，请设置: allow_any_host = true",
            host
        );
    }

    // 4. 兜底清理：若 rmcp 在 POST 响应中仍返回带空 priming 帧的 SSE，转为干净的 application/json
    if is_mcp && method == Method::POST {
        let (mut res_parts, res_body) = response.into_parts();
        let res_bytes = to_bytes(res_body, 4 * 1024 * 1024)
            .await
            .unwrap_or_default();
        let is_sse = res_parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));

        let final_bytes = if is_sse {
            let text = String::from_utf8_lossy(&res_bytes);
            let events = extract_sse_events(&text);
            if client_wants_json
                && events.len() == 1
                && serde_json::from_str::<serde_json::Value>(&events[0]).is_ok()
            {
                res_parts.headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                res_parts.headers.remove(header::CONTENT_LENGTH);
                res_parts.headers.remove(header::TRANSFER_ENCODING);
                events[0].clone().into_bytes()
            } else if !events.is_empty() {
                let cleaned: String = events.into_iter().map(|e| format!("data: {e}\n\n")).collect();
                res_parts.headers.remove(header::CONTENT_LENGTH);
                res_parts.headers.remove(header::TRANSFER_ENCODING);
                cleaned.into_bytes()
            } else {
                res_bytes.to_vec()
            }
        } else {
            res_bytes.to_vec()
        };

        let res_ct = res_parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        let res_preview: String = String::from_utf8_lossy(&final_bytes)
            .chars()
            .take(500)
            .collect();
        eprintln!(
            "[MCP-Gateway] <-- POST {} => Status: {} ({:?}) | Content-Type: {}",
            path, status, elapsed, res_ct
        );
        eprintln!("[MCP-Gateway] <-- RES BODY: {}", res_preview);
        return Response::from_parts(res_parts, Body::from(final_bytes));
    }

    if is_mcp && method != Method::GET {
        eprintln!(
            "[MCP-Gateway] <-- {} {} => Status: {} ({:?})",
            method, path, status, elapsed
        );
    }

    response
}

fn extract_sse_events(raw: &str) -> Vec<String> {
    let normalized = raw.replace("\r\n", "\n");
    let mut events = Vec::new();
    for block in normalized.split("\n\n") {
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                let payload = rest.strip_prefix(' ').unwrap_or(rest);
                data_lines.push(payload);
            }
        }
        let joined = data_lines.join("\n");
        let trimmed = joined.trim();
        if !trimmed.is_empty() {
            events.push(trimmed.to_string());
        }
    }
    events
}