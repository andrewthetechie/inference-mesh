use netbird_embed_spike::sse;

#[tokio::main]
async fn main() {
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);

    let addr = format!("127.0.0.1:{}", port);
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    let actual_port = listener.local_addr().unwrap().port();
    println!("SSE server listening on {}", addr);
    println!("Actual port: {}", actual_port);

    axum::serve(listener, sse::routes())
        .await
        .unwrap();
}
