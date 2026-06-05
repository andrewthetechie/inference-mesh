use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use common::route::RouteKey;
use percent_encoding::percent_decode_str;
use serde::Serialize;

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
    // Expect leading '/'
    if !path.starts_with('/') {
        return None;
    }

    let mut segment_starts = [0usize; 3];
    let mut segment_ends = [0usize; 3];
    let mut idx = 0;

    // We need to find 3 non-empty path segments.
    let path_bytes = path.as_bytes();

    // State machine: skip slashes, then collect segment bytes.
    let mut pos = 1usize; // skip leading '/'
    let mut in_segment = false;

    while pos < path_bytes.len() && idx < 3 {
        let ch = path_bytes[pos];

        if ch == b'/' {
            if in_segment {
                segment_ends[idx] = pos;
                idx += 1;
                in_segment = false;
            }
            // else: consecutive slashes, skip
        } else {
            if !in_segment {
                segment_starts[idx] = pos;
                in_segment = true;
            }
        }
        pos += 1;
    }

    // Finalize last segment if we're still in one (extends to end of path)
    if in_segment && idx < 3 {
        segment_ends[idx] = path_bytes.len();
        idx += 1;
    }

    if idx < 3 {
        return None;
    }

    // Extract and percent-decode the three segments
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

    // Remainder: everything after the third segment to the end of the path.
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

/// Axum handler that parses the request path, resolves the route, and returns
/// 503 for non-servable routes.
pub async fn route_handler(
    State(table): State<RouteTable>,
    uri: axum::http::Uri,
) -> (StatusCode, Json<ErrorResponse>) {
    let path = uri.path();

    // Parse the path
    let (key, _remainder) = match parse_route_path(path) {
        Some(parsed) => parsed,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "route not servable".to_string(),
                }),
            );
        }
    };

    // Look up the route in the table
    match table.get(&key).await {
        Some(_route) => {
            // Route is servable — IM-17 will handle forwarding here.
            // For now, this branch shouldn't be reached in production since
            // we don't have forwarding yet, but we return 503 to be safe.
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "forwarding not yet implemented".to_string(),
                }),
            )
        }
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse {
                error: "route not servable".to_string(),
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use axum::Router;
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
        // "a%20b" should decode to "a b"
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
        let client = std::sync::Arc::new(crate::route_client::FakeRouteClient::new(vec![]));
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
        let client = std::sync::Arc::new(crate::route_client::FakeRouteClient::new(vec![]));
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
        let client = std::sync::Arc::new(crate::route_client::FakeRouteClient::new(vec![]));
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
}
