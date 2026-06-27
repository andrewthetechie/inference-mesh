//! OIDC authorization URL construction and testable provider abstractions.
//!
//! Production exchange and verification use the `openidconnect` crate:
//! - discovery via `CoreProviderMetadata::discover`
//! - code exchange via `CoreClient::exchange_code`
//! - ID token verification via `CoreClient::id_token_verifier` and `CoreIdToken::claims`
//!
//! `display_name` fallback order: `name`, then `preferred_username`, then `email`, then `sub`.

use std::fmt;
use std::str::FromStr;

use openidconnect::core::{CoreClient, CoreIdToken, CoreProviderMetadata};
use openidconnect::reqwest;
use openidconnect::{
    AuthorizationCode, ClaimsVerificationError, ClientId, ClientSecret, IssuerUrl, RedirectUrl,
    TokenResponse as OidcTokenResponse,
};
use url::Url;

use crate::config::Config;

/// OIDC helper error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OidcError {
    InvalidIssuerUrl,
    ExchangeFailed(String),
    VerifyFailed(String),
}

impl fmt::Display for OidcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OidcError::InvalidIssuerUrl => write!(f, "invalid OIDC issuer URL"),
            OidcError::ExchangeFailed(msg) => write!(f, "OIDC code exchange failed: {msg}"),
            OidcError::VerifyFailed(msg) => write!(f, "OIDC ID token verification failed: {msg}"),
        }
    }
}

impl std::error::Error for OidcError {}

/// Token endpoint response subset used by the callback handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenResponse {
    pub id_token: String,
}

/// Claims extracted from a verified ID token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdTokenClaims {
    pub subject: String,
    pub display_name: String,
    pub nonce: String,
}

/// Exchanges an authorization code for tokens at the OIDC provider.
pub trait CodeExchanger: Send + Sync {
    fn exchange_code(&self, code: &str) -> Result<TokenResponse, OidcError>;
}

/// Verifies an ID token (issuer, audience, expiry, signature, nonce).
pub trait IdTokenVerifier: Send + Sync {
    fn verify_id_token(
        &self,
        id_token: &str,
        expected_nonce: &str,
    ) -> Result<IdTokenClaims, OidcError>;
}

/// Generates opaque URL-safe tokens (state, nonce, polling handle).
pub trait TokenGenerator: Send + Sync {
    fn generate(&self) -> String;
}

/// Production token generator using UUID v4 strings.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemTokenGenerator;

impl TokenGenerator for SystemTokenGenerator {
    fn generate(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
}

struct OidcRuntime {
    provider_metadata: CoreProviderMetadata,
    client_id: ClientId,
    client_secret: ClientSecret,
    redirect_uri: RedirectUrl,
    http_client: reqwest::blocking::Client,
}

fn build_http_client() -> Result<reqwest::blocking::Client, OidcError> {
    reqwest::blocking::ClientBuilder::new()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| OidcError::ExchangeFailed("http client setup failed".into()))
}

fn build_runtime(config: &Config) -> Result<OidcRuntime, OidcError> {
    let issuer = config.oidc_issuer_url.trim();
    let issuer_url = IssuerUrl::new(issuer.to_string()).map_err(|_| OidcError::InvalidIssuerUrl)?;

    let http_client = build_http_client()?;

    let provider_metadata = CoreProviderMetadata::discover(&issuer_url, &http_client)
        .map_err(|err| OidcError::ExchangeFailed(format!("provider discovery failed: {err}")))?;

    let redirect_uri = RedirectUrl::new(config.oidc_callback_url.clone())
        .map_err(|_| OidcError::InvalidIssuerUrl)?;

    Ok(OidcRuntime {
        provider_metadata,
        client_id: ClientId::new(config.oidc_client_id.clone()),
        client_secret: ClientSecret::new(config.oidc_client_secret.clone()),
        redirect_uri,
        http_client,
    })
}

impl OidcRuntime {
    fn id_token_verifier(&self) -> openidconnect::core::CoreIdTokenVerifier<'_> {
        openidconnect::core::CoreIdTokenVerifier::new_confidential_client(
            self.client_id.clone(),
            self.client_secret.clone(),
            self.provider_metadata.issuer().clone(),
            self.provider_metadata.jwks().to_owned(),
        )
    }
}

fn redact_oidc_error(message: &str) -> String {
    message
        .replace("client_secret", "client_secret=<redacted>")
        .replace("authorization_code", "authorization_code=<redacted>")
}

fn map_claims_verification_error(err: ClaimsVerificationError) -> String {
    match err {
        ClaimsVerificationError::Expired(_) => "token expired".into(),
        ClaimsVerificationError::InvalidAudience(_) => "invalid audience".into(),
        ClaimsVerificationError::InvalidIssuer(_) => "invalid issuer".into(),
        ClaimsVerificationError::InvalidNonce(_) => "invalid nonce".into(),
        ClaimsVerificationError::SignatureVerification(_) => "signature verification failed".into(),
        ClaimsVerificationError::InvalidAuthContext(_) => "invalid auth context".into(),
        ClaimsVerificationError::InvalidAuthTime(_) => "invalid auth time".into(),
        ClaimsVerificationError::InvalidSubject(_) => "invalid subject".into(),
        ClaimsVerificationError::Unsupported(_) => "unsupported claim".into(),
        ClaimsVerificationError::Other(_) => "id token verification failed".into(),
        _ => "id token verification failed".into(),
    }
}

fn display_name_from_claims(claims: &openidconnect::core::CoreIdTokenClaims) -> String {
    if let Some(name) = claims.name().and_then(|localized| localized.get(None)) {
        return name.as_str().to_owned();
    }
    if let Some(username) = claims.preferred_username() {
        return username.as_str().to_owned();
    }
    if let Some(email) = claims.email() {
        return email.as_str().to_owned();
    }
    claims.subject().as_str().to_owned()
}

/// Production Authentik authorization-code exchanger.
pub struct AuthentikCodeExchanger {
    runtime: OidcRuntime,
}

impl AuthentikCodeExchanger {
    pub fn from_config(config: &Config) -> Result<Self, OidcError> {
        Ok(Self {
            runtime: build_runtime(config)?,
        })
    }
}

fn run_blocking<T, F: FnOnce() -> T>(operation: F) -> T {
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::block_in_place(operation)
    } else {
        operation()
    }
}

fn exchange_code_with_runtime(
    runtime: &OidcRuntime,
    code: &str,
) -> Result<TokenResponse, OidcError> {
    let client = CoreClient::from_provider_metadata(
        runtime.provider_metadata.clone(),
        runtime.client_id.clone(),
        Some(runtime.client_secret.clone()),
    )
    .set_redirect_uri(runtime.redirect_uri.clone());

    let token_response = client
        .exchange_code(AuthorizationCode::new(code.to_owned()))
        .map_err(|err| {
            OidcError::ExchangeFailed(format!(
                "token request build failed: {}",
                redact_oidc_error(&err.to_string())
            ))
        })?
        .request(&runtime.http_client)
        .map_err(|err| {
            OidcError::ExchangeFailed(format!(
                "token request failed: {}",
                redact_oidc_error(&err.to_string())
            ))
        })?;

    let id_token = token_response
        .id_token()
        .ok_or_else(|| OidcError::ExchangeFailed("missing id_token".into()))?;

    let id_token = id_token.to_string();
    if id_token.is_empty() {
        return Err(OidcError::ExchangeFailed("missing id_token".into()));
    }

    Ok(TokenResponse { id_token })
}

fn verify_id_token_with_runtime(
    runtime: &OidcRuntime,
    id_token: &str,
    expected_nonce: &str,
) -> Result<IdTokenClaims, OidcError> {
    let id_token = CoreIdToken::from_str(id_token)
        .map_err(|_| OidcError::VerifyFailed("malformed id token".into()))?;

    let nonce = openidconnect::Nonce::new(expected_nonce.to_owned());
    let claims = id_token
        .claims(&runtime.id_token_verifier(), &nonce)
        .map_err(|err| OidcError::VerifyFailed(map_claims_verification_error(err)))?;

    let verified_nonce = claims
        .nonce()
        .map(|value| value.secret().clone())
        .unwrap_or_default();

    Ok(IdTokenClaims {
        subject: claims.subject().as_str().to_owned(),
        display_name: display_name_from_claims(claims),
        nonce: verified_nonce,
    })
}

impl CodeExchanger for AuthentikCodeExchanger {
    fn exchange_code(&self, code: &str) -> Result<TokenResponse, OidcError> {
        run_blocking(|| exchange_code_with_runtime(&self.runtime, code))
    }
}

/// Production Authentik ID token verifier.
pub struct AuthentikIdTokenVerifier {
    runtime: OidcRuntime,
}

impl AuthentikIdTokenVerifier {
    pub fn from_config(config: &Config) -> Result<Self, OidcError> {
        Ok(Self {
            runtime: build_runtime(config)?,
        })
    }
}

impl IdTokenVerifier for AuthentikIdTokenVerifier {
    fn verify_id_token(
        &self,
        id_token: &str,
        expected_nonce: &str,
    ) -> Result<IdTokenClaims, OidcError> {
        run_blocking(|| verify_id_token_with_runtime(&self.runtime, id_token, expected_nonce))
    }
}

/// Build the Authentik authorization URL for a pending auth session.
pub fn build_authorization_url(
    config: &Config,
    state: &str,
    nonce: &str,
    login_hint: &str,
) -> Result<String, OidcError> {
    let mut base = authentik_authorize_endpoint(&config.oidc_issuer_url)?;

    base.query_pairs_mut()
        .append_pair("client_id", &config.oidc_client_id)
        .append_pair("redirect_uri", &config.oidc_callback_url)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid profile email")
        .append_pair("state", state)
        .append_pair("nonce", nonce)
        .append_pair("login_hint", login_hint);

    Ok(base.to_string())
}

fn authentik_authorize_endpoint(issuer: &str) -> Result<Url, OidcError> {
    let mut url = Url::parse(issuer.trim()).map_err(|_| OidcError::InvalidIssuerUrl)?;
    let path_segments: Vec<String> = url
        .path_segments()
        .map(|segments| segments.map(str::to_owned).collect())
        .unwrap_or_default();

    if path_segments.len() >= 3
        && path_segments
            .first()
            .is_some_and(|segment| segment == "application")
        && path_segments.get(1).is_some_and(|segment| segment == "o")
    {
        url.set_path("/application/o/authorize/");
    } else {
        let issuer_path = url.path().trim_end_matches('/');
        if issuer_path.is_empty() {
            url.set_path("/authorize/");
        } else {
            url.set_path(&format!("{issuer_path}/authorize/"));
        }
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::test_config;
    use chrono::{TimeZone, Utc};
    use openidconnect::core::{
        CoreIdTokenClaims, CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey,
    };
    use openidconnect::{Audience, EndUserName, Nonce, StandardClaims, SubjectIdentifier};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ISSUER_SUFFIX: &str = "application/o/controller";
    const TEST_RSA_PUB_KEY: &str = r#"{
        "kty": "RSA",
        "kid": "bilbo.baggins@hobbiton.example",
        "use": "sig",
        "n": "n4EPtAOCc9AlkeQHPzHStgAbgs7bTZLwUBZdR8_KuKPEHLd4rHVTeT-O-XV2jRojdNhxJWTDvNd7nqQ0VEiZQHz_AJmSCpMaJMRBSFKrKb2wqVwGU_NsYOYL-QtiWN2lbzcEe6XC0dApr5ydQLrHqkHHig3RBordaZ6Aj-oBHqFEHYpPe7Tpe-OfVfHd1E6cS6M1FZcD1NNLYD5lFHpPI9bTwJlsde3uhGqC0ZCuEHg8lhzwOHrtIQbS0FVbb9k3-tVTU4fg_3L_vniUFAKwuCLqKnS2BYwdq_mzSnbLY7h_qixoR7jig3__kRhuaxwUkRz5iaiQkqgc5gHdrNP5zw",
        "e": "AQAB"
    }"#;
    const TEST_RSA_PRIV_KEY: &str = "-----BEGIN RSA PRIVATE KEY-----\n\
         MIIEowIBAAKCAQEAn4EPtAOCc9AlkeQHPzHStgAbgs7bTZLwUBZdR8/KuKPEHLd4\n\
         rHVTeT+O+XV2jRojdNhxJWTDvNd7nqQ0VEiZQHz/AJmSCpMaJMRBSFKrKb2wqVwG\n\
         U/NsYOYL+QtiWN2lbzcEe6XC0dApr5ydQLrHqkHHig3RBordaZ6Aj+oBHqFEHYpP\n\
         e7Tpe+OfVfHd1E6cS6M1FZcD1NNLYD5lFHpPI9bTwJlsde3uhGqC0ZCuEHg8lhzw\n\
         OHrtIQbS0FVbb9k3+tVTU4fg/3L/vniUFAKwuCLqKnS2BYwdq/mzSnbLY7h/qixo\n\
         R7jig3//kRhuaxwUkRz5iaiQkqgc5gHdrNP5zwIDAQABAoIBAG1lAvQfhBUSKPJK\n\
         Rn4dGbshj7zDSr2FjbQf4pIh/ZNtHk/jtavyO/HomZKV8V0NFExLNi7DUUvvLiW7\n\
         0PgNYq5MDEjJCtSd10xoHa4QpLvYEZXWO7DQPwCmRofkOutf+NqyDS0QnvFvp2d+\n\
         Lov6jn5C5yvUFgw6qWiLAPmzMFlkgxbtjFAWMJB0zBMy2BqjntOJ6KnqtYRMQUxw\n\
         TgXZDF4rhYVKtQVOpfg6hIlsaoPNrF7dofizJ099OOgDmCaEYqM++bUlEHxgrIVk\n\
         wZz+bg43dfJCocr9O5YX0iXaz3TOT5cpdtYbBX+C/5hwrqBWru4HbD3xz8cY1TnD\n\
         qQa0M8ECgYEA3Slxg/DwTXJcb6095RoXygQCAZ5RnAvZlno1yhHtnUex/fp7AZ/9\n\
         nRaO7HX/+SFfGQeutao2TDjDAWU4Vupk8rw9JR0AzZ0N2fvuIAmr/WCsmGpeNqQn\n\
         ev1T7IyEsnh8UMt+n5CafhkikzhEsrmndH6LxOrvRJlsPp6Zv8bUq0kCgYEAuKE2\n\
         dh+cTf6ERF4k4e/jy78GfPYUIaUyoSSJuBzp3Cubk3OCqs6grT8bR/cu0Dm1MZwW\n\
         mtdqDyI95HrUeq3MP15vMMON8lHTeZu2lmKvwqW7anV5UzhM1iZ7z4yMkuUwFWoB\n\
         vyY898EXvRD+hdqRxHlSqAZ192zB3pVFJ0s7pFcCgYAHw9W9eS8muPYv4ZhDu/fL\n\
         2vorDmD1JqFcHCxZTOnX1NWWAj5hXzmrU0hvWvFC0P4ixddHf5Nqd6+5E9G3k4E5\n\
         2IwZCnylu3bqCWNh8pT8T3Gf5FQsfPT5530T2BcsoPhUaeCnP499D+rb2mTnFYeg\n\
         mnTT1B/Ue8KGLFFfn16GKQKBgAiw5gxnbocpXPaO6/OKxFFZ+6c0OjxfN2PogWce\n\
         TU/k6ZzmShdaRKwDFXisxRJeNQ5Rx6qgS0jNFtbDhW8E8WFmQ5urCOqIOYk28EBi\n\
         At4JySm4v+5P7yYBh8B8YD2l9j57z/s8hJAxEbn/q8uHP2ddQqvQKgtsni+pHSk9\n\
         XGBfAoGBANz4qr10DdM8DHhPrAb2YItvPVz/VwkBd1Vqj8zCpyIEKe/07oKOvjWQ\n\
         SgkLDH9x2hBgY01SbP43CvPk0V72invu2TGkI/FXwXWJLLG7tDSgw4YyfhrYrHmg\n\
         1Vre3XB9HH8MYBVB6UIexaAq4xSeoemRKTBesZro7OKjKT8/GmiO\n\
         -----END RSA PRIVATE KEY-----";

    const TOKEN_EXPIRY: i64 = 4_102_444_800; // 2100-01-01
    const TOKEN_ISSUED: i64 = 4_102_441_200; // 2099-12-31

    fn issuer_url(mock_server: &MockServer) -> String {
        format!("{}/{}/", mock_server.uri(), ISSUER_SUFFIX)
    }

    fn oidc_config(mock_server: &MockServer) -> Config {
        let mut config = test_config("/tmp/controller.db");
        config.oidc_issuer_url = issuer_url(mock_server);
        config
    }

    async fn mount_oidc_discovery(mock_server: &MockServer, issuer: &str) {
        let issuer_trimmed = issuer.trim_end_matches('/');
        let discovery_path = format!(
            "{}/.well-known/openid-configuration",
            Url::parse(issuer_trimmed)
                .expect("issuer url")
                .path()
                .trim_end_matches('/')
        );
        let jwks_uri = format!("{issuer_trimmed}/jwks/");
        let token_endpoint = format!("{issuer_trimmed}/token/");

        Mock::given(method("GET"))
            .and(path(discovery_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer_trimmed}/authorize/"),
                "token_endpoint": token_endpoint,
                "jwks_uri": jwks_uri,
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
            })))
            .mount(mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path(format!(
                "{}/",
                Url::parse(&jwks_uri)
                    .expect("jwks url")
                    .path()
                    .trim_end_matches('/')
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "keys": [serde_json::from_str::<serde_json::Value>(TEST_RSA_PUB_KEY).expect("jwks key")],
            })))
            .mount(mock_server)
            .await;
    }

    fn sign_test_id_token(
        issuer: &str,
        _client_id: &str,
        subject: &str,
        nonce: &str,
        name: Option<&str>,
        audiences: Vec<String>,
        issuer_override: Option<&str>,
    ) -> String {
        let signing_key =
            CoreRsaPrivateSigningKey::from_pem(TEST_RSA_PRIV_KEY, None).expect("private key");
        let issuer_claim =
            IssuerUrl::new(issuer_override.unwrap_or(issuer).to_owned()).expect("issuer");

        let mut claims = CoreIdTokenClaims::new(
            issuer_claim,
            audiences.into_iter().map(Audience::new).collect(),
            Utc.timestamp_opt(TOKEN_EXPIRY, 0).single().expect("exp"),
            Utc.timestamp_opt(TOKEN_ISSUED, 0).single().expect("iat"),
            StandardClaims::new(SubjectIdentifier::new(subject.to_owned())),
            Default::default(),
        )
        .set_nonce(Some(Nonce::new(nonce.to_owned())));

        if let Some(display) = name {
            claims = claims.set_name(Some(EndUserName::new(display.to_owned()).into()));
        }

        CoreIdToken::new(
            claims,
            &signing_key,
            CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
            None,
            None,
        )
        .expect("signed id token")
        .to_string()
    }

    #[test]
    fn authorization_url_includes_required_params() {
        let config = test_config("/tmp/controller.db");
        let url =
            build_authorization_url(&config, "state-abc", "nonce-xyz", "alice").expect("build url");

        assert!(
            url.starts_with("https://auth.test.example/application/o/authorize"),
            "unexpected url: {url}"
        );
        assert!(url.contains("client_id=test-client-id"));
        assert!(
            url.contains("redirect_uri=https%3A%2F%2Fcontroller.test.example%2Fauth%2Fcallback")
        );
        assert!(url.contains("response_type=code"));
        assert!(url.contains("state=state-abc"));
        assert!(url.contains("nonce=nonce-xyz"));
        assert!(url.contains("login_hint=alice"));
    }

    #[test]
    fn verifier_returns_claims_for_valid_token() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let config = oidc_config(&mock_server);
        let verifier = AuthentikIdTokenVerifier::from_config(&config).expect("verifier");

        let id_token = sign_test_id_token(
            &issuer,
            &config.oidc_client_id,
            "sub-alice",
            "nonce-123",
            Some("Alice"),
            vec![config.oidc_client_id.clone()],
            None,
        );

        let claims = verifier
            .verify_id_token(&id_token, "nonce-123")
            .expect("verify");

        assert_eq!(
            claims,
            IdTokenClaims {
                subject: "sub-alice".into(),
                display_name: "Alice".into(),
                nonce: "nonce-123".into(),
            }
        );
    }

    #[test]
    fn verifier_rejects_wrong_nonce() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let config = oidc_config(&mock_server);
        let verifier = AuthentikIdTokenVerifier::from_config(&config).expect("verifier");
        let id_token = sign_test_id_token(
            &issuer,
            &config.oidc_client_id,
            "sub-alice",
            "nonce-123",
            Some("Alice"),
            vec![config.oidc_client_id.clone()],
            None,
        );

        let err = verifier
            .verify_id_token(&id_token, "nonce-other")
            .expect_err("wrong nonce");

        assert_eq!(err, OidcError::VerifyFailed("invalid nonce".into()));
    }

    #[test]
    fn verifier_rejects_invalid_issuer() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let config = oidc_config(&mock_server);
        let verifier = AuthentikIdTokenVerifier::from_config(&config).expect("verifier");
        let id_token = sign_test_id_token(
            &issuer,
            &config.oidc_client_id,
            "sub-alice",
            "nonce-123",
            Some("Alice"),
            vec![config.oidc_client_id.clone()],
            Some("https://evil.example/"),
        );

        let err = verifier
            .verify_id_token(&id_token, "nonce-123")
            .expect_err("invalid issuer");

        assert_eq!(err, OidcError::VerifyFailed("invalid issuer".into()));
    }

    #[test]
    fn verifier_rejects_invalid_audience() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let config = oidc_config(&mock_server);
        let verifier = AuthentikIdTokenVerifier::from_config(&config).expect("verifier");
        let id_token = sign_test_id_token(
            &issuer,
            &config.oidc_client_id,
            "sub-alice",
            "nonce-123",
            Some("Alice"),
            vec!["wrong-client-id".into()],
            None,
        );

        let err = verifier
            .verify_id_token(&id_token, "nonce-123")
            .expect_err("invalid audience");

        assert_eq!(err, OidcError::VerifyFailed("invalid audience".into()));
    }

    #[test]
    fn exchanger_rejects_token_response_without_id_token() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(async {
            mount_oidc_discovery(&mock_server, &issuer).await;

            let token_path = format!(
                "{}/",
                Url::parse(&format!("{}/token/", issuer.trim_end_matches('/')))
                    .expect("token url")
                    .path()
                    .trim_end_matches('/')
            );

            Mock::given(method("POST"))
                .and(path(token_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": "access-only",
                    "token_type": "Bearer",
                })))
                .mount(&mock_server)
                .await;
        });

        let config = oidc_config(&mock_server);
        let exchanger = AuthentikCodeExchanger::from_config(&config).expect("exchanger");

        let err = exchanger
            .exchange_code("auth-code-123")
            .expect_err("missing id_token");

        assert_eq!(err, OidcError::ExchangeFailed("missing id_token".into()));
    }

    #[test]
    fn exchanger_returns_id_token_from_token_endpoint() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        let config = oidc_config(&mock_server);
        let id_token = sign_test_id_token(
            &issuer,
            &config.oidc_client_id,
            "sub-alice",
            "nonce-123",
            Some("Alice"),
            vec![config.oidc_client_id.clone()],
            None,
        );

        rt.block_on(async {
            mount_oidc_discovery(&mock_server, &issuer).await;

            let token_path = format!(
                "{}/",
                Url::parse(&format!("{}/token/", issuer.trim_end_matches('/')))
                    .expect("token url")
                    .path()
                    .trim_end_matches('/')
            );

            Mock::given(method("POST"))
                .and(path(token_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": "access-token",
                    "token_type": "Bearer",
                    "id_token": id_token.clone(),
                })))
                .mount(&mock_server)
                .await;
        });

        let exchanger = AuthentikCodeExchanger::from_config(&config).expect("exchanger");
        let response = exchanger.exchange_code("auth-code-123").expect("exchange");

        assert_eq!(response.id_token, id_token);
    }

    #[test]
    fn errors_do_not_include_secrets_or_tokens() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let config = oidc_config(&mock_server);
        let secret = config.oidc_client_secret.clone();
        let exchanger = AuthentikCodeExchanger::from_config(&config).expect("exchanger");
        let err = exchanger
            .exchange_code("super-secret-auth-code")
            .expect_err("exchange fails");

        let message = err.to_string();
        assert!(!message.contains("super-secret-auth-code"));
        assert!(!message.contains(&secret));
    }

    #[test]
    fn callback_with_production_oidc_marks_failed_on_exchange_error() {
        use std::sync::{Arc, Mutex};

        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        use crate::auth::{AuthStore, FixedClock, PollStatus, StoredSessionStatus};
        use crate::http::{auth_router, AppState};

        const T0: &str = "2025-06-01T12:00:00.000000Z";

        struct SeqTokenGenerator {
            next: std::sync::atomic::AtomicUsize,
            prefix: &'static str,
        }

        impl SeqTokenGenerator {
            fn new(prefix: &'static str) -> Self {
                Self {
                    next: std::sync::atomic::AtomicUsize::new(0),
                    prefix,
                }
            }
        }

        impl TokenGenerator for SeqTokenGenerator {
            fn generate(&self) -> String {
                let n = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                format!("{}-{}", self.prefix, n)
            }
        }

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let token_path = format!(
            "{}/",
            Url::parse(&format!("{}/token/", issuer.trim_end_matches('/')))
                .expect("token url")
                .path()
                .trim_end_matches('/')
        );
        rt.block_on(async {
            Mock::given(method("POST"))
                .and(path(token_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": "access-only",
                    "token_type": "Bearer",
                })))
                .mount(&mock_server)
                .await;
        });
        drop(rt);

        let db = crate::testutil::TestDb::new();
        let mut config = oidc_config(&mock_server);
        config.sqlite_path = db.canonical_path();

        let exchanger = Arc::new(AuthentikCodeExchanger::from_config(&config).expect("exchanger"));
        let verifier = Arc::new(AuthentikIdTokenVerifier::from_config(&config).expect("verifier"));

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async {
            let app = auth_router(AppState {
                config,
                db: Arc::new(Mutex::new(db.open_second_handle())),
                clock: Arc::new(FixedClock::new(T0)),
                exchanger,
                verifier,
                tokens: Arc::new(SeqTokenGenerator::new("tok")),
            });

            let start_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/auth/start")
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"login_hint":"alice"}"#))
                        .unwrap(),
                )
                .await
                .expect("start");
            assert_eq!(start_resp.status(), StatusCode::OK);

            let callback_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/auth/callback?code=auth-code&state=tok-1")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .expect("callback");
            assert_eq!(callback_resp.status(), StatusCode::BAD_REQUEST);

            let poll_resp = app
                .oneshot(
                    Request::builder()
                        .uri("/auth/poll/tok-0")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .expect("poll");
            let poll_bytes = poll_resp
                .into_body()
                .collect()
                .await
                .expect("poll body")
                .to_bytes();
            let poll_json: serde_json::Value =
                serde_json::from_slice(&poll_bytes).expect("poll json");
            assert_eq!(poll_json["status"], "failed");

            let store = AuthStore::new(db.connection());
            let session = store.fetch_by_oidc_state("tok-1").expect("session row");
            assert_eq!(session.status, StoredSessionStatus::Failed);
            assert_eq!(store.poll("tok-0", T0), PollStatus::Failed);

            let operator_count: i64 = db
                .connection()
                .query_row("SELECT COUNT(*) FROM operators", [], |row| row.get(0))
                .expect("operator count");
            assert_eq!(operator_count, 0);
        });
    }
}
