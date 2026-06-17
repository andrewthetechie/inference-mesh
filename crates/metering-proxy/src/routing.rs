use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, Request, StatusCode, Uri};
use axum::Json;
use axum::response::IntoResponse;
use bytes::BytesMut;
use common::route::RouteKey;
use futures_util::stream::Stream;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use http_body_util::BodyExt;
use percent_encoding::percent_decode_str;
use serde::Serialize;
use std::io::Cursor;
use std::pin::Pin;
use std::str::FromStr;
use std::task::{Context, Poll};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio_util::io::ReaderStream;

use crate::routetable::RouteTable;

/// Error response body for 503 responses.
#[derive(Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

/// Parse an incoming request path into a `(RouteKey, remainder)` pair.
///
/// Extracts `/{contributor}/{host}/{backend}` from the beginning of the path,
/// percent-decodes each segment, and returns the remaining path.
///
/// Returns `None` if the path has fewer than 3 path segments.
///
/// # Examples
///
/// ```
/// use metering_proxy::routing::parse_route_path;
///
/// // Full path with remainder
/// let result = parse_route_path("/alice/strix/llamacpp-7b/v1/chat/completions");
/// assert!(result.is_some());
///
/// // Exactly 3 segments
/// let result = parse_route_path("/alice/strix/llamacpp-7b");
/// assert!(result.is_some());
///
/// // Too few segments
/// let result = parse_route_path("/alice/strix/");
/// assert!(result.is_none());
/// ```
pub fn parse_route_path(path: &str) -> Option<(RouteKey, String)> {
    if !path.starts_with('/') {
        return None;
    }

    let mut segment_starts = [0usize; 3];
    let mut segment_ends = [0usize; 3];
    let mut idx = 0;

    let path_bytes = path.as_bytes();
    let mut pos = 1usize;
    let mut in_segment = false;

    while pos < path_bytes.len() && idx < 3 {
        let ch = path_bytes[pos];

        if ch == b'/' {
            if in_segment {
                segment_ends[idx] = pos;
                idx += 1;
                in_segment = false;
            }
        } else {
            if !in_segment {
                segment_starts[idx] = pos;
                in_segment = true;
            }
        }
        pos += 1;
    }

    if in_segment && idx < 3 {
        segment_ends[idx] = path_bytes.len();
        idx += 1;
    }

    if idx < 3 {
        return None;
    }

    let decode_segment = |i: usize| -> String {
        let raw = std::str::from_utf8(&path_bytes[segment_starts[i]..segment_ends[i]])
            .unwrap_or("");
        percent_decode_str(raw)
            .decode_utf8_lossy()
            .into_owned()
    };

    let contributor = decode_segment(0);
    let host = decode_segment(1);
    let backend = decode_segment(2);

    let key = RouteKey::new(contributor, host, backend);

    let remainder = if segment_ends[2] >= path_bytes.len() {
        "/".to_string()
    } else {
        let rest = std::str::from_utf8(&path_bytes[segment_ends[2]..]).unwrap_or("/");
        if rest.is_empty() {
            "/".to_string()
        } else {
            rest.to_string()
        }
    };

    Some((key, remainder))
}

/// Check if the request is a WebSocket upgrade request.
fn is_websocket_upgrade(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get_all("connection")
        .iter()
        .any(|v| {
            v.to_str()
                .map(|s| s.to_ascii_lowercase().contains("upgrade"))
                .unwrap_or(false)
        })
        && headers
            .get("upgrade")
            .map(|v| {
                v.to_str()
                    .map(|s| s.eq_ignore_ascii_case("websocket"))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
}

/// Axum handler that parses the request path, resolves the route, and either
/// forwards the request (HTTP or WebSocket) or returns 503 for non-servable routes.
pub async fn route_handler(
    State(table): State<RouteTable>,
    req: Request<axum::body::Body>,
) -> axum::response::Response {
    let path = req.uri().path().to_string();

    let (key, remainder) = match parse_route_path(&path) {
        Some(parsed) => parsed,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "route not servable".to_string(),
                }),
            )
                .into_response();
        }
    };

    let route = match table.get(&key).await {
        Some(route) => route,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "route not servable".to_string(),
                }),
            )
                .into_response();
        }
    };

    if is_websocket_upgrade(req.headers()) {
        return proxy_websocket(req, &route, remainder).await;
    }

    proxy_http(req, &route, remainder).await
}

/// Proxy a WebSocket upgrade request to the upstream backend.
///
/// This is a dumb byte relay — the proxy does not parse WebSocket frames.
/// It uses hyper's upgrade mechanism to get the raw client connection and
/// then relays bytes bidirectionally with the backend.
async fn proxy_websocket(
    mut req: Request<axum::body::Body>,
    route: &crate::types::ServableRoute,
    remainder: String,
) -> axum::response::Response {
    let upstream_addr = format!("{}:{}", route.mesh_ip, route.mesh_port);

    let on_upgrade = match req.extensions_mut().remove::<OnUpgrade>() {
        Some(on_upgrade) => on_upgrade,
        None => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: "missing OnUpgrade for websocket upgrade".to_string(),
                }),
            )
                .into_response();
        }
    };

    let (parts, body) = req.into_parts();
    let body_bytes = body.collect().await.unwrap().to_bytes();

    let mut backend_stream = match tokio::net::TcpStream::connect(&upstream_addr).await {
        Ok(stream) => stream,
        Err(e) => {
            tracing::error!(error = %e, addr = %upstream_addr, "failed to connect to upstream");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: format!("upstream connection failed: {}", e),
                }),
            )
                .into_response();
        }
    };

    let request_target = match remainder.is_empty() {
        false => remainder.as_str(),
        true => "/",
    };
    let mut upgrade_req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\n",
        parts.method, request_target, upstream_addr
    );

    for (name, value) in parts.headers.iter() {
        if name.as_str().eq_ignore_ascii_case("host") {
            continue;
        }
        upgrade_req.push_str(&format!(
            "{}: {}\r\n",
            name,
            value.to_str().unwrap_or("")
        ));
    }
    upgrade_req.push_str("\r\n");

    if let Err(e) = backend_stream.write_all(upgrade_req.as_bytes()).await {
        tracing::error!(error = %e, "failed to write upgrade request to upstream");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse {
                error: format!("upstream write failed: {}", e),
            }),
        )
            .into_response();
    }

    if !body_bytes.is_empty() {
        if let Err(e) = backend_stream.write_all(&body_bytes).await {
            tracing::error!(error = %e, "failed to write body to upstream");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: format!("upstream body write failed: {}", e),
                }),
            )
                .into_response();
        }
    }

    let resp_bytes = match read_http_response(&mut backend_stream).await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!(error = %e, "failed to read upstream response");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: format!("upstream read failed: {}", e),
                }),
            )
                .into_response();
        }
    };

    let header_end = resp_bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(resp_bytes.len());

    let resp_str = std::str::from_utf8(&resp_bytes[..header_end]).unwrap_or("");
    let first_line = resp_str.lines().next().unwrap_or("");
    let status = parse_status(first_line);

    if status.as_u16() == 101 {
        let excess_data = resp_bytes[header_end..].to_vec();

        let (headers_str, _) = match resp_str.find("\r\n\r\n") {
            Some(idx) => (&resp_str[..idx], &resp_bytes[..0]),
            None => (resp_str, &resp_bytes[..0]),
        };

        let mut response = axum::response::Response::builder().status(101);
        if let Some(headers) = response.headers_mut() {
            for line in headers_str.lines().skip(1) {
                if let Some((name, value)) = line.split_once(':') {
                    let name = name.trim();
                    let value = value.trim();
                    if let (Ok(hn), Ok(hv)) =
                        (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value))
                    {
                        headers.insert(hn, hv);
                    }
                }
            }
        }

        tokio::spawn(async move {
            let upgraded = match on_upgrade.await {
                Ok(u) => u,
                Err(e) => {
                    tracing::error!(error = %e, "client upgrade failed");
                    return;
                }
            };

            let client_io = TokioIo::new(upgraded);
            let mut client_io = Box::pin(client_io);

            if !excess_data.is_empty() {
                if let Err(e) = client_io.as_mut().write_all(&excess_data).await {
                    tracing::error!(error = %e, "failed to forward excess data to client");
                    return;
                }
            }

            let _ = tokio::io::copy_bidirectional(&mut client_io, &mut backend_stream).await;
        });

        response.body(Body::empty()).unwrap()
    } else {
        let (headers_str, body_data) = match resp_str.find("\r\n\r\n") {
            Some(idx) => (&resp_str[..idx], &resp_bytes[header_end..]),
            None => (resp_str, &[] as &[u8]),
        };

        let mut resp = axum::response::Response::builder().status(status);

        if let Some(headers) = resp.headers_mut() {
            for line in headers_str.lines().skip(1) {
                if let Some((name, value)) = line.split_once(':') {
                    let name = name.trim();
                    let value = value.trim();
                    if let (Ok(hn), Ok(hv)) =
                        (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value))
                    {
                        headers.insert(hn, hv);
                    }
                }
            }
        }

        resp.body(Body::from(body_data.to_vec()))
            .unwrap_or_else(|_| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse {
                        error: "failed to build rejection response".to_string(),
                    }),
                )
                    .into_response()
            })
    }
}

/// Stream that first yields buffered data, then reads from a TCP ReadHalf.
/// This handles the case where header reading pre-fetched body data into a buffer.
struct PrefixedReadStream {
    prefix: Cursor<BytesMut>,
    stream: Option<ReaderStream<OwnedReadHalf>>,
}

impl Stream for PrefixedReadStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let pos = self.prefix.position();
        let buf_len = self.prefix.get_ref().len() as u64;
        if pos < buf_len {
            let remaining = buf_len - pos;
            let chunk_size = remaining.min(8192) as usize;
            let data = self.prefix.get_ref()
                [(pos as usize)..(pos as usize + chunk_size)]
                .to_vec();
            self.prefix.set_position(pos + chunk_size as u64);
            return Poll::Ready(Some(Ok(Bytes::from(data))));
        }

        match self.stream.as_mut() {
            Some(s) => Pin::new(s).poll_next(cx).map_ok(|b| b),
            None => Poll::Ready(None),
        }
    }
}

/// Proxy an HTTP request to the upstream backend with streaming response body.
///
/// Reads headers from upstream, then streams the body directly to the client
/// without buffering. This preserves SSE and other streaming response formats.
async fn proxy_http(
    req: Request<axum::body::Body>,
    route: &crate::types::ServableRoute,
    remainder: String,
) -> axum::response::Response {
    let upstream_addr = format!("{}:{}", route.mesh_ip, route.mesh_port);

    let upstream_uri_str = format!("http://{}{}", upstream_addr, remainder);
    let upstream_uri = Uri::from_str(&upstream_uri_str).unwrap();

    let (parts, body) = req.into_parts();

    let body_bytes = body.collect().await.unwrap().to_bytes();

    let backend_stream = match tokio::net::TcpStream::connect(&upstream_addr).await {
        Ok(stream) => stream,
        Err(e) => {
            tracing::error!(error = %e, addr = %upstream_addr, "failed to connect to upstream");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: format!("upstream connection failed: {}", e),
                }),
            )
                .into_response();
        }
    };

    let request_target = match upstream_uri.path().is_empty() {
        false => upstream_uri.path().to_string(),
        true => "/".to_string(),
    };
    let request_target = match upstream_uri.query() {
        Some(q) => format!("{}?{}", request_target, q),
        None => request_target,
    };
    let mut request_lines = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\n",
        parts.method, request_target, &upstream_addr
    );

    for (name, value) in parts.headers.iter() {
        if name.as_str().eq_ignore_ascii_case("host") {
            continue;
        }
        request_lines.push_str(&format!(
            "{}: {}\r\n",
            name,
            value.to_str().unwrap_or("")
        ));
    }

    if !body_bytes.is_empty() {
        request_lines.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }

    request_lines.push_str("\r\n");

    let mut backend_stream = backend_stream;
    if let Err(e) = backend_stream.write_all(request_lines.as_bytes()).await {
        tracing::error!(error = %e, "failed to write request to upstream");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse {
                error: format!("upstream write failed: {}", e),
            }),
        )
            .into_response();
    }

    if !body_bytes.is_empty() {
        if let Err(e) = backend_stream.write_all(&body_bytes).await {
            tracing::error!(error = %e, "failed to write body to upstream");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: format!("upstream body write failed: {}", e),
                }),
            )
                .into_response();
        }
    }

    // Read headers into a buffer. The read may pull body data into the buffer
    // if headers and body arrive in the same TCP packet. We need to preserve
    // that body data for streaming.
    let mut buf = BytesMut::with_capacity(8192);
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);

    loop {
        if tokio::time::Instant::now() > deadline {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "timeout reading upstream headers".to_string(),
                }),
            )
                .into_response();
        }

        // Ensure buffer has space for another read
        let current_len = buf.len();
        buf.resize(current_len + 4096, 0);
        let read_start = current_len;

        match tokio::time::timeout(
            deadline.saturating_duration_since(tokio::time::Instant::now()),
            backend_stream.read(&mut buf[current_len..]),
        )
        .await
        {
            Ok(Ok(0)) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse {
                        error: "upstream closed connection before headers".to_string(),
                    }),
                )
                    .into_response();
            }
            Ok(Ok(n)) => {
                buf.truncate(read_start + n);
                // Check if we have the full header section
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Ok(Err(e)) => {
                tracing::error!(error = %e, "failed to read upstream headers");
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse {
                        error: format!("upstream read failed: {}", e),
                    }),
                )
                    .into_response();
            }
            Err(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse {
                        error: "timeout reading upstream headers".to_string(),
                    }),
                )
                    .into_response();
            }
        }
    }

    // Find the header/body boundary
    let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;

    // Parse headers
    let header_str = std::str::from_utf8(&buf[..header_end]).unwrap_or("");
    let first_line = header_str.lines().next().unwrap_or("");
    let status = parse_status(first_line);

    let mut resp = axum::response::Response::builder().status(status);

    if let Some(headers) = resp.headers_mut() {
        for line in header_str.lines().skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim();
                let value = value.trim();
                if let (Ok(hn), Ok(hv)) =
                    (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value))
                {
                    headers.insert(hn, hv);
                }
            }
        }
    }

    // Split the TCP stream for read/write halves
    let (read_half, write_half) = backend_stream.into_split();

    // Extract body prefix (data after headers that was pre-read into buffer)
    let body_prefix: BytesMut = buf.split_off(header_end);

    let _write_guard = StreamingWriteGuard(write_half);

    let stream = ReaderStream::new(read_half);
    let prefixed = PrefixedReadStream {
        prefix: Cursor::new(body_prefix),
        stream: Some(stream),
    };
    let body = Body::from_stream(prefixed);

    resp.body(body)
        .unwrap_or_else(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "failed to build response".to_string(),
                }),
            )
                .into_response()
        })
}

#[allow(dead_code)]
struct StreamingWriteGuard(OwnedWriteHalf);

/// Read a complete HTTP/1.1 response from a TCP stream.
/// Used by the WebSocket proxy which needs the full upgrade response buffered.
async fn read_http_response(
    stream: &mut tokio::net::TcpStream,
) -> Result<Vec<u8>, std::io::Error> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
    loop {
        if tokio::time::Instant::now() > deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timeout reading headers",
            ));
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connection closed before headers",
                ))
            }
            Ok(Ok(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timeout reading headers",
                ));
            }
        }
    }

    let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let header_str = std::str::from_utf8(&buf[..header_end]).unwrap_or("");

    let content_length = parse_content_length(header_str);
    let is_chunked = header_str
        .lines()
        .any(|line| line.to_ascii_lowercase().contains("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked"));

    let already_read_body: Vec<u8> = buf.split_off(header_end);

    if let Some(len) = content_length {
        let mut body = already_read_body;
        while body.len() < len as usize {
            match stream.read(&mut chunk).await? {
                0 => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "connection closed before body complete",
                    ))
                }
                n => body.extend_from_slice(&chunk[..n]),
            }
        }
        buf.extend_from_slice(&body);
    } else if is_chunked {
        let mut body = Vec::new();
        loop {
            let size_line = read_line(stream).await?;
            let chunk_len: usize = u64::from_str_radix(size_line.trim(), 16)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?
                as usize;
            if chunk_len == 0 {
                let _ = read_line(stream).await?;
                break;
            }
            let mut chunk_data = vec![0u8; chunk_len];
            let mut total = 0;
            while total < chunk_len {
                match stream.read(&mut chunk_data[total..]).await? {
                    0 => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "connection closed before chunk complete",
                        ))
                    }
                    n => total += n,
                }
            }
            body.extend_from_slice(&chunk_data);
            let _ = stream.read(&mut [0u8; 2]).await?;
        }
        buf.extend_from_slice(&body);
    }

    Ok(buf)
}

fn parse_status(line: &str) -> StatusCode {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() >= 2 {
        parts[1]
            .parse::<u16>()
            .ok()
            .and_then(|s| StatusCode::from_u16(s).ok())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

fn parse_content_length(headers: &str) -> Option<u64> {
    for line in headers.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("content-length:") {
            let value = line.split(':').nth(1)?.trim();
            return value.parse().ok();
        }
    }
    None
}

async fn read_line(stream: &mut tokio::net::TcpStream) -> Result<String, std::io::Error> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 256];
    loop {
        match stream.read(&mut chunk).await? {
            0 => {
                if buf.is_empty() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "connection closed",
                    ));
                }
                break;
            }
            n => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.ends_with(b"\n") || buf.ends_with(b"\r\n") {
                    break;
                }
            }
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use axum::Router;
    use std::sync::Arc;
    use tower::ServiceExt;

    #[test]
    fn parse_full_path_with_remainder() {
        let result = parse_route_path("/alice/strix/llamacpp-7b/v1/chat/completions");
        assert!(result.is_some());
        let (key, remainder) = result.unwrap();
        assert_eq!(key.contributor, "alice");
        assert_eq!(key.host, "strix");
        assert_eq!(key.backend, "llamacpp-7b");
        assert_eq!(remainder, "/v1/chat/completions");
    }

    #[test]
    fn parse_exactly_three_segments() {
        let result = parse_route_path("/alice/strix/llamacpp-7b");
        assert!(result.is_some());
        let (key, remainder) = result.unwrap();
        assert_eq!(key.contributor, "alice");
        assert_eq!(key.host, "strix");
        assert_eq!(key.backend, "llamacpp-7b");
        assert_eq!(remainder, "/");
    }

    #[test]
    fn parse_three_segments_with_trailing_slash() {
        let result = parse_route_path("/alice/strix/llamacpp-7b/");
        assert!(result.is_some());
        let (key, remainder) = result.unwrap();
        assert_eq!(key.contributor, "alice");
        assert_eq!(key.host, "strix");
        assert_eq!(key.backend, "llamacpp-7b");
        assert_eq!(remainder, "/");
    }

    #[test]
    fn parse_only_two_segments_returns_none() {
        let result = parse_route_path("/alice/strix/");
        assert!(result.is_none());
    }

    #[test]
    fn parse_root_returns_none() {
        let result = parse_route_path("/");
        assert!(result.is_none());
    }

    #[test]
    fn parse_single_segment_returns_none() {
        let result = parse_route_path("/only-one");
        assert!(result.is_none());
    }

    #[test]
    fn parse_two_segments_no_trailing_slash_returns_none() {
        let result = parse_route_path("/alice/strix");
        assert!(result.is_none());
    }

    #[test]
    fn parse_query_string_preserved_in_remainder() {
        let result = parse_route_path("/alice/strix/llamacpp-7b/v1/chat/completions?model=qwen");
        assert!(result.is_some());
        let (key, remainder) = result.unwrap();
        assert_eq!(key.contributor, "alice");
        assert_eq!(key.host, "strix");
        assert_eq!(key.backend, "llamacpp-7b");
        assert_eq!(remainder, "/v1/chat/completions?model=qwen");
    }

    #[test]
    fn parse_percent_encoded_segments() {
        let result = parse_route_path("/alice%20bob/strix/llamacpp-7b/v1/chat");
        assert!(result.is_some());
        let (key, remainder) = result.unwrap();
        assert_eq!(key.contributor, "alice bob");
        assert_eq!(key.host, "strix");
        assert_eq!(key.backend, "llamacpp-7b");
        assert_eq!(remainder, "/v1/chat");
    }

    #[test]
    fn parse_percent_encoded_all_three_segments() {
        let result = parse_route_path(
            "/a%20b/h%20o%20s%20t/b%20a%20c%20k%20e%20n%20d/v1",
        );
        assert!(result.is_some());
        let (key, _remainder) = result.unwrap();
        assert_eq!(key.contributor, "a b");
        assert_eq!(key.host, "h o s t");
        assert_eq!(key.backend, "b a c k e n d");
    }

    #[tokio::test]
    async fn handler_returns_503_for_invalid_path() {
        let client = Arc::new(crate::route_client::FakeRouteClient::new(vec![]));
        let table = RouteTable::new(client);

        let app = Router::new()
            .fallback(route_handler)
            .with_state(table);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body_str = String::from_utf8(body.to_vec()).unwrap();
        assert!(body_str.contains("route not servable"));
    }

    #[tokio::test]
    async fn handler_returns_503_for_route_not_in_table() {
        let client = Arc::new(crate::route_client::FakeRouteClient::new(vec![]));
        let table = RouteTable::new(client);

        let app = Router::new()
            .fallback(route_handler)
            .with_state(table);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/alice/strix/llamacpp-7b/v1/chat/completions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body_str = String::from_utf8(body.to_vec()).unwrap();
        assert!(body_str.contains("route not servable"));
    }

    #[tokio::test]
    async fn handler_returns_503_json_body() {
        let client = Arc::new(crate::route_client::FakeRouteClient::new(vec![]));
        let table = RouteTable::new(client);

        let app = Router::new()
            .fallback(route_handler)
            .with_state(table);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/too/few")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"], "route not servable");
    }

    // ---- Integration tests for WebSocket upgrade passthrough ----

    async fn spawn_ws_echo_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match stream.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };

                    let request = std::str::from_utf8(&buf[..n]).unwrap_or("");
                    let request_lower = request.to_lowercase();
                    if !request_lower.contains("upgrade:") || !request_lower.contains("websocket") {
                        return;
                    }

                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 101 Switching Protocols\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Sec-WebSocket-Accept: dGhlIHNhbXBsZSBub25jZQ==\r\n\
\r\n",
                        )
                        .await;

                    let (mut rd, mut wr) = stream.into_split();
                    let mut echo_buf = [0u8; 4096];
                    loop {
                        match rd.read(&mut echo_buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if wr.write_all(&echo_buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });

        format!("http://{}", addr)
    }

    async fn spawn_ws_reject_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match stream.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };

                    let request = std::str::from_utf8(&buf[..n]).unwrap_or("");
                    let request_lower = request.to_lowercase();
                    if request_lower.contains("upgrade:") && request_lower.contains("websocket") {
                        let body = b"ws not allowed";
                        let _ = stream
                            .write_all(
                                format!(
                                    "HTTP/1.1 403 Forbidden\r\n\
Content-Length: {}\r\n\
Content-Type: text/plain\r\n\
\r\n",
                                    body.len()
                                )
                                .as_bytes(),
                            )
                            .await;
                        let _ = stream.write_all(body).await;
                    } else {
                        let body = b"hello";
                        let _ = stream
                            .write_all(
                                format!(
                                    "HTTP/1.1 200 OK\r\n\
Content-Length: {}\r\n\
\r\n",
                                    body.len()
                                )
                                .as_bytes(),
                            )
                            .await;
                        let _ = stream.write_all(body).await;
                    }
                });
            }
        });

        format!("http://{}", addr)
    }

    fn make_table_with_route(upstream: &str) -> RouteTable {
        let addr_part = upstream.split("http://").last().unwrap();
        let mut parts = addr_part.split(':');
        let ip = parts.next().unwrap().to_string();
        let port: i32 = parts.next().unwrap().parse().unwrap();

        let routes = vec![crate::types::ServableRoute {
            contributor: "alice".to_string(),
            host: "gpu-01".to_string(),
            name: "llamacpp-7b".to_string(),
            mesh_ip: ip,
            mesh_port: port,
            backend_type: "llamacpp".to_string(),
            model: "qwen2.5-7b".to_string(),
        }];

        let client = Arc::new(crate::route_client::FakeRouteClient::new(routes));
        RouteTable::new(client)
    }

    async fn spawn_proxy(table: RouteTable) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let app = Router::new()
            .fallback(route_handler)
            .with_state(table);

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        format!("http://{}", addr)
    }

    fn ws_upgrade_request(path: &str, host: &str) -> String {
        format!(
            "GET {} HTTP/1.1\r\n\
Host: {}\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
Sec-WebSocket-Version: 13\r\n\
\r\n",
            path, host
        )
    }

    fn encode_ws_text(payload: &str) -> Vec<u8> {
        let mut frame = vec![0x81];
        let len = payload.len() as u64;
        if len < 126 {
            frame.push(len as u8);
        } else if len < 65536 {
            frame.push(126);
            frame.push((len >> 8) as u8);
            frame.push((len & 0xff) as u8);
        } else {
            frame.push(127);
            for i in (0..8).rev() {
                frame.push((len >> (i * 8)) as u8);
            }
        }
        frame.extend_from_slice(payload.as_bytes());
        frame
    }

    fn decode_ws_text(frame: &[u8]) -> Option<String> {
        if frame.len() < 2 {
            return None;
        }
        if frame[0] & 0x80 == 0 {
            return None;
        }
        let (len, header_size) = match frame[1] & 0x7f {
            0..=124 => ((frame[1] & 0x7f) as usize, 2),
            126 => {
                if frame.len() < 4 {
                    return None;
                }
                (u16::from_be_bytes([frame[2], frame[3]]) as usize, 4)
            }
            127 => {
                if frame.len() < 10 {
                    return None;
                }
                (
                    u64::from_be_bytes([
                        frame[2], frame[3], frame[4], frame[5], frame[6], frame[7], frame[8],
                        frame[9],
                    ]) as usize,
                    10,
                )
            }
            _ => return None,
        };
        let masked = frame[1] & 0x80 != 0;
        let payload_start = header_size + if masked { 4 } else { 0 };
        if frame.len() < payload_start + len {
            return None;
        }
        let payload = &frame[payload_start..payload_start + len];
        let unmasked = if masked {
            let mask_key = [
                frame[header_size],
                frame[header_size + 1],
                frame[header_size + 2],
                frame[header_size + 3],
            ];
            let mut result = vec![0u8; len];
            for (i, b) in payload.iter().enumerate() {
                result[i] = b ^ mask_key[i % 4];
            }
            result
        } else {
            payload.to_vec()
        };
        std::str::from_utf8(&unmasked).ok().map(|s| s.to_string())
    }

    async fn tcp_send_recv(addr: &str, data: &[u8]) -> Result<Vec<u8>, std::io::Error> {
        let mut stream = tokio::net::TcpStream::connect(addr).await?;
        stream.write_all(data).await?;

        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);

        loop {
            if tokio::time::Instant::now() > deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
                Ok(Err(_)) => break,
                Err(_) => break,
            }
            if !buf.is_empty() {
                let resp = String::from_utf8_lossy(&buf);
                if resp.contains("\r\n\r\n") {
                    if let Some(cl) = resp.lines()
                        .find(|l| l.to_lowercase().starts_with("content-length:"))
                    {
                        if let Ok(len) = cl.trim().strip_prefix("content-length:")
                            .unwrap_or("")
                            .trim()
                            .parse::<usize>()
                        {
                            let header_end = buf.windows(4)
                                .position(|w| w == b"\r\n\r\n")
                                .unwrap() + 4;
                            if buf.len() >= header_end + len {
                                break;
                            }
                        }
                    }
                    if resp.starts_with("HTTP/1.1 101") {
                        break;
                    }
                }
            }
        }
        Ok(buf)
    }

    #[tokio::test]
    async fn ws_upgrade_succeeds_through_proxy() {
        let echo_addr = spawn_ws_echo_server().await;
        let table = make_table_with_route(&echo_addr);
        let proxy_addr = spawn_proxy(table).await;

        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        let proxy_host = proxy_addr.split("http://").last().unwrap();
        let upgrade_req = ws_upgrade_request("/alice/gpu-01/llamacpp-7b/ws", proxy_host);

        let resp = tcp_send_recv(proxy_host, upgrade_req.as_bytes())
            .await
            .unwrap();
        let resp_str = String::from_utf8_lossy(&resp);

        assert!(
            resp_str.contains("101"),
            "expected 101 response, got: {}",
            resp_str
        );
        assert!(
            resp_str.contains("Switching Protocols"),
            "expected Switching Protocols, got: {}",
            resp_str
        );
    }

    #[tokio::test]
    async fn ws_frames_relayed_through_proxy() {
        let echo_addr = spawn_ws_echo_server().await;
        let table = make_table_with_route(&echo_addr);
        let proxy_addr = spawn_proxy(table).await;

        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        let proxy_host = proxy_addr.split("http://").last().unwrap();
        let mut stream = tokio::net::TcpStream::connect(proxy_host)
            .await
            .unwrap();

        let upgrade_req = ws_upgrade_request("/alice/gpu-01/llamacpp-7b/ws", proxy_host);
        stream.write_all(upgrade_req.as_bytes()).await.unwrap();

        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.contains("101"), "expected 101, got: {}", resp);

        let payload = "hello inference-mesh";
        let frame = encode_ws_text(payload);
        stream.write_all(&frame).await.unwrap();

        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        buf.resize(4096, 0);
        let n = stream.read(&mut buf).await.unwrap();
        let echoed = decode_ws_text(&buf[..n]);
        assert_eq!(
            echoed.as_deref(),
            Some(payload),
            "expected echo of '{}', got: {:?}",
            payload, echoed
        );
    }

    #[tokio::test]
    async fn ws_upgrade_rejected_by_upstream() {
        let reject_addr = spawn_ws_reject_server().await;
        let table = make_table_with_route(&reject_addr);
        let proxy_addr = spawn_proxy(table).await;

        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        let proxy_host = proxy_addr.split("http://").last().unwrap();
        let upgrade_req = ws_upgrade_request("/alice/gpu-01/llamacpp-7b/ws", proxy_host);

        let resp = tcp_send_recv(proxy_host, upgrade_req.as_bytes())
            .await
            .unwrap();
        let resp_str = String::from_utf8_lossy(&resp);

        assert!(
            resp_str.contains("403"),
            "expected 403 response, got: {}",
            resp_str
        );
        assert!(
            resp_str.contains("Forbidden") || resp_str.contains("ws not allowed"),
            "expected rejection body, got: {}",
            resp_str
        );
    }

    #[tokio::test]
    async fn ws_client_disconnect_closes_relay() {
        let echo_addr = spawn_ws_echo_server().await;
        let table = make_table_with_route(&echo_addr);
        let proxy_addr = spawn_proxy(table).await;

        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        let proxy_host = proxy_addr.split("http://").last().unwrap();
        let upgrade_req = ws_upgrade_request("/alice/gpu-01/llamacpp-7b/ws", proxy_host);

        let mut stream = tokio::net::TcpStream::connect(proxy_host)
            .await
            .unwrap();
        stream.write_all(upgrade_req.as_bytes()).await.unwrap();

        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.contains("101"), "expected 101, got: {}", resp);

        drop(stream);

        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
    }
}