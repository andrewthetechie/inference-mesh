use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

#[tokio::test]
async fn test_events_returns_correct_content_type() {
    let app = netbird_embed_spike::sse::routes();
    let response = app
        .oneshot(Request::builder().uri("/events").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(content_type, "text/event-stream");
}

#[tokio::test]
async fn test_events_body_matches_fixture() {
    let app = netbird_embed_spike::sse::routes();
    let response = app
        .oneshot(Request::builder().uri("/events").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();

    let fixture = std::fs::read_to_string("tests/fixtures/sse_expected.txt").unwrap();
    let fixture_bytes = fixture.as_bytes();

    assert_eq!(
        body_bytes.len(),
        fixture_bytes.len(),
        "Body length mismatch: got {}, expected {}",
        body_bytes.len(),
        fixture_bytes.len()
    );

    assert_eq!(
        body_bytes.as_ref(),
        fixture_bytes,
        "Body does not match fixture"
    );
}

#[tokio::test]
async fn test_events_body_deterministic() {
    let app = netbird_embed_spike::sse::routes();

    let response1 = app
        .clone()
        .oneshot(Request::builder().uri("/events").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body1 = axum::body::to_bytes(response1.into_body(), usize::MAX)
        .await
        .unwrap();

    let response2 = app
        .oneshot(Request::builder().uri("/events").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body2 = axum::body::to_bytes(response2.into_body(), usize::MAX)
        .await
        .unwrap();

    assert_eq!(body1.as_ref(), body2.as_ref(), "Body is not deterministic across calls");
}
