use axum::RequestPartsExt;
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::IntoResponse;
use axum_extra::headers::Authorization;
use axum_extra::headers::authorization::Bearer;
use axum_extra::TypedHeader;

use crate::auth::Contributor;
use crate::state::AppState;

#[allow(dead_code)] // consumed by handlers in IM-14, IM-15, IM-19
pub struct AuthedContributor(pub Contributor);

#[allow(dead_code)] // consumed by handlers in IM-14, IM-15, IM-19
#[derive(Debug)]
pub struct AuthError;

impl IntoResponse for AuthError {
    fn into_response(self) -> axum::response::Response {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

impl FromRequestParts<AppState> for AuthedContributor {
    type Rejection = AuthError;

    async fn from_request_parts(
        req: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let TypedHeader(Authorization(bearer)): TypedHeader<Authorization<Bearer>> = req
            .extract()
            .await
            .map_err(|_| AuthError)?;

        state
            .token_store
            .resolve(bearer.token())
            .map(AuthedContributor)
            .ok_or(AuthError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use sqlx::PgPool;
    use std::io::Write;
    use std::sync::Arc;

    fn test_state(token: &str, handle: &str, pool: PgPool) -> AppState {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tokens.toml");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, r#"[tokens]
"{}" = "{}"
"#, token, handle).unwrap();
        AppState {
            pool,
            token_store: Arc::new(crate::auth::TokenStore::from_file(&path).unwrap()),
            servable_ttl_secs: 30,
            broker: Arc::new(crate::netbird::FakeBroker::new("sk-fake".to_string())),
        }
    }

    fn db_url() -> Option<String> {
        std::env::var("DATABASE_URL").ok()
    }

    async fn pool() -> PgPool {
        PgPool::connect(db_url().as_ref().expect("DATABASE_URL not set").as_str())
            .await
            .expect("connect")
    }

    fn make_parts(auth_header: Option<&str>) -> Parts {
        let mut req = axum::http::Request::builder()
            .body(())
            .unwrap();
        if let Some(value) = auth_header {
            req.headers_mut().insert(
                axum::http::header::AUTHORIZATION,
                HeaderValue::from_str(value).unwrap(),
            );
        }
        let (parts, _) = req.into_parts();
        parts
    }

    #[tokio::test]
    async fn valid_bearer_resolves_contributor() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let state = test_state("ri_test123", "alice", pool().await);
        let mut parts = make_parts(Some("Bearer ri_test123"));
        let result = AuthedContributor::from_request_parts(&mut parts, &state).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().0, Contributor("alice".into()));
    }

    #[tokio::test]
    async fn missing_authorization_header_rejects() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let state = test_state("ri_test123", "alice", pool().await);
        let mut parts = make_parts(None);
        let result = AuthedContributor::from_request_parts(&mut parts, &state).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn malformed_authorization_header_rejects() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let state = test_state("ri_test123", "alice", pool().await);
        let mut parts = make_parts(Some("Basic dXNlcjpwYXNz"));
        let result = AuthedContributor::from_request_parts(&mut parts, &state).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn unknown_token_rejects() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let state = test_state("ri_test123", "alice", pool().await);
        let mut parts = make_parts(Some("Bearer ri_unknown"));
        let result = AuthedContributor::from_request_parts(&mut parts, &state).await;
        assert!(result.is_err());
    }
}
