use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use metering_proxy::route_client::FakeRouteClient;
use metering_proxy::routing::route_handler;
use metering_proxy::routetable::RouteTable;
use metering_proxy::types::ServableRoute;

fn test_route(upstream_addr: &str, upstream_port: u16) -> ServableRoute {
    ServableRoute {
        contributor: "alice".to_string(),
        host: "gpu-01".to_string(),
        name: "llamacpp-7b".to_string(),
        mesh_ip: upstream_addr.to_string(),
        mesh_port: upstream_port as i32,
        backend_type: "llamacpp".to_string(),
        model: "qwen2.5-7b".to_string(),
    }
}

async fn spawn_server(listener: tokio::net::TcpListener, app: Router) -> String {
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    format!("http://{}", addr)
}

#[tokio::test]
async fn streaming_byte_identity() {
    // Upstream: echo back the request body as JSON
    let upstream = Router::new().route(
        "/v1/chat/completions",
        get(|| async {
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({"echo": "hello"})),
            )
                .into_response()
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let upstream_url = spawn_server(listener, upstream).await;
    let upstream_port = upstream_addr.port();
    let upstream_host = upstream_addr.ip();

    let route = test_route(&upstream_host.to_string(), upstream_port);
    let fake_client = Arc::new(FakeRouteClient::new(vec![route]));
    let table = RouteTable::new(fake_client);

    let proxy_app = Router::new()
        .fallback(route_handler)
        .with_state(table);

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(proxy_listener, proxy_app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let client = reqwest::Client::new();

    // Direct request to upstream
    let direct_resp = client
        .get(format!("{upstream_url}/v1/chat/completions"))
        .send()
        .await
        .unwrap();
    let direct_body = direct_resp.text().await.unwrap();

    // Request through proxy
    let proxy_resp = client
        .get(format!(
            "http://{proxy_addr}/alice/gpu-01/llamacpp-7b/v1/chat/completions"
        ))
        .send()
        .await
        .unwrap();
    let proxy_body = proxy_resp.text().await.unwrap();

    assert_eq!(
        direct_body, proxy_body,
        "proxy response must be byte-identical to direct response"
    );
}

#[tokio::test]
async fn sse_response_forwarded() {
    // Upstream: SSE endpoint that returns a complete SSE response
    let upstream = Router::new().route(
        "/stream",
        get(|| async {
            // Return SSE-formatted text directly
            let sse_body = "data: chunk-0\n\n\
                           data: chunk-1\n\n\
                           data: chunk-2\n\n\
                           data: chunk-3\n\n\
                           data: chunk-4\n\n";
            (
                StatusCode::OK,
                [
                    ("content-type", "text/event-stream"),
                    ("cache-control", "no-cache"),
                ],
                sse_body,
            )
                .into_response()
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    spawn_server(listener, upstream).await;
    let upstream_port = upstream_addr.port();
    let upstream_host = upstream_addr.ip();

    let route = test_route(&upstream_host.to_string(), upstream_port);
    let fake_client = Arc::new(FakeRouteClient::new(vec![route]));
    let table = RouteTable::new(fake_client);

    let proxy_app = Router::new()
        .fallback(route_handler)
        .with_state(table);

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(proxy_listener, proxy_app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Receive SSE data through proxy
    let resp = reqwest::Client::new()
        .get(format!("http://{proxy_addr}/alice/gpu-01/llamacpp-7b/stream"))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/event-stream"
    );

    let body = resp.text().await.unwrap();

    // Verify all chunks are present
    for i in 0..5 {
        assert!(
            body.contains(&format!("chunk-{i}")),
            "response should contain chunk-{i}, got: {body}"
        );
    }
}

#[tokio::test]
async fn non_servable_route_returns_503() {
    let fake_client = Arc::new(FakeRouteClient::new(vec![]));
    let table = RouteTable::new(fake_client);

    let app = Router::new()
        .fallback(route_handler)
        .with_state(table);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!(
            "http://{proxy_addr}/unknown/host/backend/v1/chat/completions"
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn websocket_echo_through_proxy() {
    use tokio_tungstenite::tungstenite::Message;

    // Upstream: a plain TCP server that speaks WebSocket via tokio-tungstenite.
    // Echoes every message back to the sender.
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = upstream_listener.accept().await {
            tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("ws accept failed");
                let (write, read) = ws.split();
                read.forward(write).await.ok();
            });
        }
    });

    // Proxy pointed at the upstream echo server.
    let route = test_route(
        &upstream_addr.ip().to_string(),
        upstream_addr.port(),
    );
    let fake_client = Arc::new(FakeRouteClient::new(vec![route]));
    let table = RouteTable::new(fake_client);

    let proxy_app = Router::new().fallback(route_handler).with_state(table);
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(proxy_listener, proxy_app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect to the proxy over WebSocket.
    let ws_url = format!("ws://{proxy_addr}/alice/gpu-01/llamacpp-7b/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("ws connect through proxy failed");

    // Send a text message and verify the echo arrives back unchanged.
    ws.send(Message::text("hello proxy")).await.unwrap();
    let reply = ws.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text("hello proxy"), "first echo mismatch");

    ws.send(Message::text("world")).await.unwrap();
    let reply = ws.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text("world"), "second echo mismatch");

    ws.close(None).await.ok();
}

#[tokio::test]
async fn servable_route_returns_backend_response() {
    let expected = serde_json::json!({
        "status": "ok",
        "message": "hello from backend"
    });

    let expected_clone = expected.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        get(move || {
            let body = expected_clone.clone();
            async move {
                (StatusCode::OK, axum::Json(body)).into_response()
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    spawn_server(listener, upstream).await;
    let upstream_port = upstream_addr.port();
    let upstream_host = upstream_addr.ip();

    let route = test_route(&upstream_host.to_string(), upstream_port);
    let fake_client = Arc::new(FakeRouteClient::new(vec![route]));
    let table = RouteTable::new(fake_client);

    let proxy_app = Router::new()
        .fallback(route_handler)
        .with_state(table);

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(proxy_listener, proxy_app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!(
            "http://{proxy_addr}/alice/gpu-01/llamacpp-7b/v1/chat/completions"
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body, expected);
}
