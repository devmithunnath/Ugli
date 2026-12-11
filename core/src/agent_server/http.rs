//! Authenticated loopback HTTP transport for headless JSON-RPC.
use super::{McpProfile, response_for_profile};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
const MAX_CONCURRENT_HTTP_CONNECTIONS: usize = 64;
const MAX_HTTP_HEADER_LINES: usize = 96;
const MAX_HTTP_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_JSONRPC_BODY_BYTES: usize = 1_048_576;
static ACTIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);
struct ActiveConnectionGuard {
    released: bool,
}

impl ActiveConnectionGuard {
    fn new() -> Self {
        Self { released: false }
    }

    fn release(&mut self) {
        if !self.released {
            self.released = true;
            ACTIVE_CONNECTIONS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.release();
    }
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Validates that an HTTP `Host` authority refers strictly to a loopback interface
/// (`127.0.0.1`, `localhost`, or `[::1]` / `::1`) with an optional valid `u16` port,
/// defeating DNS-rebinding attacks against `127.0.0.1:<port>`.
pub fn is_loopback_authority(authority: &str) -> bool {
    let trimmed = authority.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    if trimmed == "::1" || trimmed == "[::1]" {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("[::1]:") {
        return rest.parse::<u16>().is_ok();
    }
    let (host, port_opt) = match trimmed.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (trimmed.as_str(), None),
    };
    if let Some(port_str) = port_opt
        && port_str.parse::<u16>().is_err()
    {
        return false;
    }
    matches!(host, "127.0.0.1" | "localhost")
}

/// Parses a validated loopback authority into `(normalized_host, port)` using `default_port`
/// when no explicit `:port` suffix is present.
fn parse_loopback_host_and_port(authority: &str, default_port: u16) -> Option<(&'static str, u16)> {
    let trimmed = authority.trim().to_ascii_lowercase();
    if trimmed == "::1" || trimmed == "[::1]" {
        return Some(("::1", default_port));
    }
    if let Some(rest) = trimmed.strip_prefix("[::1]:") {
        let port = rest.parse::<u16>().ok()?;
        return Some(("::1", port));
    }
    let (host, port) = match trimmed.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (trimmed.as_str(), default_port),
    };
    match host {
        "127.0.0.1" => Some(("127.0.0.1", port)),
        "localhost" => Some(("localhost", port)),
        _ => None,
    }
}

/// Validates an HTTP `Origin` header (`http://127.0.0.1:<port>`, `http://localhost:<port>`,
/// or `http://[::1]:<port>`), rejecting `Origin: null` and any non-loopback origin.
pub fn is_valid_loopback_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return false;
    }
    is_loopback_authority(rest)
}

/// Defeats RFC 6265 §8.5 cross-port localhost cookie CSRF (`http://127.0.0.1:3000` -> `127.0.0.1:<ugli_port>`)
/// by requiring `Origin`'s host AND port to match the request `Host` header and local listener port.
fn origin_matches_host_and_listener(
    origin: &str,
    host_header: &str,
    listener_port: Option<u16>,
) -> bool {
    let trimmed = origin.trim();
    let (rest, origin_default_port) = if let Some(r) = trimmed.strip_prefix("http://") {
        (r, 80u16)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        (r, 443u16)
    } else {
        return false;
    };
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return false;
    }
    let Some((orig_host, orig_port)) = parse_loopback_host_and_port(rest, origin_default_port)
    else {
        return false;
    };
    let Some((req_host, req_port)) =
        parse_loopback_host_and_port(host_header, listener_port.unwrap_or(80))
    else {
        return false;
    };
    if orig_host != req_host || orig_port != req_port {
        return false;
    }
    if let Some(lp) = listener_port
        && orig_port != lp
    {
        return false;
    }
    true
}

pub fn active_http_request_count() -> usize {
    ACTIVE_CONNECTIONS.load(Ordering::SeqCst)
}

/// Re-binds the Lite loopback browser editor server on the same `127.0.0.1:<port>` with the same
/// launch token after an in-place MCP hot reload, so already-open editor tabs keep their
/// `HttpOnly` session cookie and `EventSource` reconnects transparently (`LITE-43`).
pub fn serve_http_with_profile(
    addr: &str,
    bearer_token: &str,
    profile: McpProfile,
) -> io::Result<()> {
    let parsed: SocketAddr = addr.parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid bind address `{addr}`: {e}"),
        )
    })?;
    if !parsed.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "ugli-mcp HTTP transport must bind strictly to a loopback address (127.0.0.1 or ::1)",
        ));
    }
    if bearer_token.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ugli-mcp HTTP transport requires a non-empty bearer token",
        ));
    }
    let listener = TcpListener::bind(parsed)?;
    serve_http_on_listener_with_profile(listener, bearer_token, profile)
}

pub fn serve_http_on_listener_with_profile(
    listener: TcpListener,
    bearer_token: &str,
    profile: McpProfile,
) -> io::Result<()> {
    let shared_token: Arc<str> = Arc::from(bearer_token);
    for mut stream in listener.incoming().flatten() {
        let prev = ACTIVE_CONNECTIONS.fetch_add(1, Ordering::SeqCst);
        if prev >= MAX_CONCURRENT_HTTP_CONNECTIONS {
            ACTIVE_CONNECTIONS.fetch_sub(1, Ordering::SeqCst);
            let _ = write_json_error(
                &mut stream,
                "503 Service Unavailable",
                r#"{"error":"too_many_connections"}"#,
            );
            continue;
        }
        let tok = Arc::clone(&shared_token);
        std::thread::spawn(move || {
            let guard = ActiveConnectionGuard::new();
            let _ = handle_http_connection_internal(stream, &tok, profile, Some(guard));
        });
    }
    Ok(())
}

fn write_json_error(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()?;
    // Signal a complete response before closing a request with unread body bytes.
    stream.shutdown(std::net::Shutdown::Write)
}

pub fn handle_http_connection_with_profile(
    stream: TcpStream,
    bearer_token: &str,
    profile: McpProfile,
) -> io::Result<()> {
    handle_http_connection_internal(stream, bearer_token, profile, None)
}

fn handle_http_connection_internal(
    mut stream: TcpStream,
    bearer_token: &str,
    profile: McpProfile,
    _conn_guard: Option<ActiveConnectionGuard>,
) -> io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let listener_port = stream.local_addr().ok().map(|a| a.port());

    let mut reader = io::BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    let req_line_bytes = io::Read::by_ref(&mut reader)
        .take((MAX_HTTP_HEADER_LINE_BYTES + 1) as u64)
        .read_line(&mut request_line)?;
    if req_line_bytes == 0 {
        return Ok(());
    }
    if req_line_bytes > MAX_HTTP_HEADER_LINE_BYTES || !request_line.ends_with('\n') {
        return write_json_error(
            &mut stream,
            "414 URI Too Long",
            r#"{"error":"uri_too_long"}"#,
        );
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    if method.is_empty() || raw_target.is_empty() {
        return write_json_error(&mut stream, "400 Bad Request", r#"{"error":"bad_request"}"#);
    }

    let mut content_length: usize = 0;
    let mut host_header: Option<String> = None;
    let mut origin_header: Option<String> = None;
    let mut sec_fetch_site: Option<String> = None;
    let mut auth_header: Option<String> = None;
    let mut saw_header_terminator = false;

    for _ in 0..MAX_HTTP_HEADER_LINES {
        let mut hdr = String::new();
        let n = io::Read::by_ref(&mut reader)
            .take((MAX_HTTP_HEADER_LINE_BYTES + 1) as u64)
            .read_line(&mut hdr)?;
        if n == 0 {
            return write_json_error(
                &mut stream,
                "400 Bad Request",
                r#"{"error":"incomplete_headers"}"#,
            );
        }
        if n > MAX_HTTP_HEADER_LINE_BYTES || !hdr.ends_with('\n') {
            return write_json_error(
                &mut stream,
                "431 Request Header Fields Too Large",
                r#"{"error":"header_line_too_large"}"#,
            );
        }
        if hdr == "\r\n" || hdr == "\n" {
            saw_header_terminator = true;
            break;
        }
        if let Some((k, v)) = hdr.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => {
                    let parsed: usize = match val.parse() {
                        Ok(len) if len <= MAX_JSONRPC_BODY_BYTES => len,
                        _ => {
                            return write_json_error(
                                &mut stream,
                                "413 Payload Too Large",
                                r#"{"error":"payload_too_large"}"#,
                            );
                        }
                    };
                    content_length = parsed;
                }
                "host" => {
                    // RFC 9112 §3.2: reject duplicate `Host` headers with `400 Bad Request`.
                    if host_header.is_some() {
                        return write_json_error(
                            &mut stream,
                            "400 Bad Request",
                            r#"{"error":"duplicate_host_header"}"#,
                        );
                    }
                    host_header = Some(val.to_owned());
                }
                "origin" => origin_header = Some(val.to_owned()),
                "sec-fetch-site" => sec_fetch_site = Some(val.to_ascii_lowercase()),
                "authorization" => auth_header = Some(val.to_owned()),
                _ => {}
            }
        }
    }

    if !saw_header_terminator {
        return write_json_error(
            &mut stream,
            "431 Request Header Fields Too Large",
            r#"{"error":"too_many_headers"}"#,
        );
    }

    // 1. Strict DNS-rebinding & cross-origin defense on ALL routes (`403 Forbidden`).
    let Some(ref host_val) = host_header else {
        return write_json_error(
            &mut stream,
            "403 Forbidden",
            r#"{"error":"forbidden_host"}"#,
        );
    };
    if !is_loopback_authority(host_val) {
        return write_json_error(
            &mut stream,
            "403 Forbidden",
            r#"{"error":"forbidden_host"}"#,
        );
    }
    if let Some(ref origin) = origin_header
        && !is_valid_loopback_origin(origin)
    {
        return write_json_error(
            &mut stream,
            "403 Forbidden",
            r#"{"error":"forbidden_origin"}"#,
        );
    }

    let expected_bearer = format!("Bearer {bearer_token}");
    let has_valid_bearer = !bearer_token.is_empty()
        && auth_header
            .as_deref()
            .is_some_and(|got| constant_time_eq(got.as_bytes(), expected_bearer.as_bytes()));
    if !has_valid_bearer {
        return write_json_error(
            &mut stream,
            "401 Unauthorized",
            r#"{"error":"unauthorized"}"#,
        );
    }

    if sec_fetch_site.as_deref() == Some("cross-site")
        || origin_header.as_ref().is_some_and(|origin| {
            !origin_matches_host_and_listener(origin, host_val, listener_port)
        })
    {
        return write_json_error(
            &mut stream,
            "403 Forbidden",
            r#"{"error":"forbidden_origin"}"#,
        );
    }
    match (method, raw_target) {
        ("POST", "/" | "/mcp") => {
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                reader.read_exact(&mut body)?;
            }
            let reply = serde_json::from_slice::<Value>(&body)
                .map(|req| response_for_profile(req, profile))
                .unwrap_or_else(|_| {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": {"code": -32700, "message": "Invalid JSON"}
                    }))
                });
            let payload = reply.map(|v| v.to_string()).unwrap_or_default();
            let status = if payload.is_empty() {
                "202 Accepted"
            } else {
                "200 OK"
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\n\
                 Content-Type: application/json\r\n\
                 X-Content-Type-Options: nosniff\r\n\
                 Cache-Control: no-store\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            stream.write_all(resp.as_bytes())?;
            stream.flush()
        }
        _ => write_json_error(&mut stream, "404 Not Found", r#"{"error":"not_found"}"#),
    }
}
