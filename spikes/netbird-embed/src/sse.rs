use axum::response::IntoResponse;
use std::sync::LazyLock;

static EXPECTED_BODY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut body = Vec::new();
    for i in 0..100 {
        body.extend_from_slice(format!("data: msg-{}\n\n", i).as_bytes());
    }
    body.extend_from_slice(b"data: [DONE]\n\n");
    body
});

pub fn generate_expected_body() -> Vec<u8> {
    EXPECTED_BODY.clone()
}

pub struct SseResponse(pub Vec<u8>);

impl IntoResponse for SseResponse {
    fn into_response(self) -> axum::response::Response {
        let mut resp = axum::response::Response::new(axum::body::Body::from(self.0));
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            "text/event-stream".parse().unwrap(),
        );
        resp.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            "no-cache".parse().unwrap(),
        );
        resp
    }
}

pub fn routes() -> axum::Router {
    axum::Router::new().route(
        "/events",
        axum::routing::get(|| async { SseResponse(EXPECTED_BODY.clone()) }),
    )
}
