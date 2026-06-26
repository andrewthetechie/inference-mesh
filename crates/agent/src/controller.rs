//! HTTP client for Agent→Controller lifecycle calls.

use std::fmt;
use std::sync::Arc;

use common::{
    DeregisterAgentRequest, EnrollRequest, EnrollResponse, HeartbeatRequest, ProviderPlanRequest,
    ProviderPlanResponse, RegisterProvidersRequest,
};
use serde::Deserialize;

use crate::config::ControllerConfig;
use crate::token::{AgentControllerClient, AgentToken, ControllerBindingError};

/// Errors from Agent→Controller HTTP calls. Never includes plaintext agent tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentControllerError {
    InvalidAgentToken {
        status: u16,
    },
    AgentNameMismatch {
        status: u16,
    },
    InvalidRequest {
        status: u16,
        code: String,
        message: String,
    },
    RegistrationPlanMismatch {
        status: u16,
    },
    ServerError {
        status: u16,
        code: String,
        message: String,
    },
    TransportError,
    MalformedResponse {
        status: u16,
    },
}

impl fmt::Display for AgentControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAgentToken { status } => {
                write!(f, "agent token is missing, invalid, or revoked (HTTP {status})")
            }
            Self::AgentNameMismatch { status } => write!(
                f,
                "agent token is not valid for the requested agent name (HTTP {status})"
            ),
            Self::InvalidRequest {
                status,
                code,
                message,
            } => write!(f, "controller rejected request: {code} (HTTP {status}): {message}"),
            Self::RegistrationPlanMismatch { status } => write!(
                f,
                "provider registration does not match the stored plan (HTTP {status})"
            ),
            Self::ServerError {
                status,
                code,
                message,
            } => write!(f, "controller server error: {code} (HTTP {status}): {message}"),
            Self::TransportError => write!(f, "controller request failed"),
            Self::MalformedResponse { status } => {
                write!(f, "controller returned a malformed response (HTTP {status})")
            }
        }
    }
}

impl std::error::Error for AgentControllerError {}

/// Fakeable boundary for all Agent→Controller lifecycle HTTP calls.
pub trait AgentController: Send + Sync {
    fn enroll(
        &self,
        agent_name: &str,
        token: &str,
    ) -> Result<EnrollResponse, AgentControllerError>;

    fn request_provider_plan(
        &self,
        token: &str,
        request: &ProviderPlanRequest,
    ) -> Result<ProviderPlanResponse, AgentControllerError>;

    fn register_providers(
        &self,
        token: &str,
        request: &RegisterProvidersRequest,
    ) -> Result<(), AgentControllerError>;

    fn heartbeat(
        &self,
        token: &str,
        request: &HeartbeatRequest,
    ) -> Result<(), AgentControllerError>;

    fn deregister(
        &self,
        token: &str,
        request: &DeregisterAgentRequest,
    ) -> Result<(), AgentControllerError>;
}

/// HTTP response from [`HttpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// HTTP transport error (messages never include secrets or response bodies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpTransportError {
    RequestFailed,
    BodyReadFailed,
}

impl fmt::Display for HttpTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestFailed => write!(f, "request failed"),
            Self::BodyReadFailed => write!(f, "failed to read response body"),
        }
    }
}

impl std::error::Error for HttpTransportError {}

/// Injectable HTTP transport for test doubles.
pub trait HttpTransport: Send + Sync {
    fn post_json(
        &self,
        url: &str,
        bearer_token: &str,
        body: &str,
    ) -> Result<HttpResponse, HttpTransportError>;

    /// POST JSON without an `Authorization` header (public auth endpoints).
    fn post_json_public(
        &self,
        url: &str,
        body: &str,
    ) -> Result<HttpResponse, HttpTransportError>;

    /// GET JSON without an `Authorization` header (public auth endpoints).
    fn get_json_public(&self, url: &str) -> Result<HttpResponse, HttpTransportError>;

    /// DELETE with an `Authorization` header (public operator-session endpoints).
    fn delete_bearer(
        &self,
        url: &str,
        bearer_token: &str,
    ) -> Result<HttpResponse, HttpTransportError>;
}

/// Production HTTP transport using blocking reqwest.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestHttpTransport;

impl HttpTransport for ReqwestHttpTransport {
    fn post_json(
        &self,
        url: &str,
        bearer_token: &str,
        body: &str,
    ) -> Result<HttpResponse, HttpTransportError> {
        let response = reqwest::blocking::Client::new()
            .post(url)
            .header("Authorization", bearer_token)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .body(body.to_owned())
            .send()
            .map_err(|_| HttpTransportError::RequestFailed)?;

        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|_| HttpTransportError::BodyReadFailed)?;

        Ok(HttpResponse { status, body })
    }

    fn post_json_public(
        &self,
        url: &str,
        body: &str,
    ) -> Result<HttpResponse, HttpTransportError> {
        let response = reqwest::blocking::Client::new()
            .post(url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .body(body.to_owned())
            .send()
            .map_err(|_| HttpTransportError::RequestFailed)?;

        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|_| HttpTransportError::BodyReadFailed)?;

        Ok(HttpResponse { status, body })
    }

    fn get_json_public(&self, url: &str) -> Result<HttpResponse, HttpTransportError> {
        let response = reqwest::blocking::Client::new()
            .get(url)
            .header("Accept", "application/json")
            .send()
            .map_err(|_| HttpTransportError::RequestFailed)?;

        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|_| HttpTransportError::BodyReadFailed)?;

        Ok(HttpResponse { status, body })
    }

    fn delete_bearer(
        &self,
        url: &str,
        bearer_token: &str,
    ) -> Result<HttpResponse, HttpTransportError> {
        let response = reqwest::blocking::Client::new()
            .delete(url)
            .header("Authorization", bearer_token)
            .send()
            .map_err(|_| HttpTransportError::RequestFailed)?;

        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|_| HttpTransportError::BodyReadFailed)?;

        Ok(HttpResponse { status, body })
    }
}

/// HTTP client for Agent→Controller lifecycle calls.
pub struct HttpAgentController {
    public_url: String,
    mesh_url: String,
    http: Arc<dyn HttpTransport>,
}

impl fmt::Debug for HttpAgentController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpAgentController")
            .field("public_url", &self.public_url)
            .field("mesh_url", &self.mesh_url)
            .field("http", &"<transport>")
            .finish()
    }
}

impl HttpAgentController {
    /// Build a client from controller configuration using the default reqwest transport.
    pub fn from_config(config: &ControllerConfig) -> Self {
        Self::with_transport(config, Arc::new(ReqwestHttpTransport))
    }

    /// Build a client with a custom HTTP transport (used in tests).
    pub fn with_transport(config: &ControllerConfig, http: Arc<dyn HttpTransport>) -> Self {
        Self {
            public_url: config.public_url.clone(),
            mesh_url: config.mesh_url.clone(),
            http,
        }
    }

    fn post(
        &self,
        url: &str,
        token: &str,
        body: &str,
    ) -> Result<HttpResponse, AgentControllerError> {
        let authorization = format_bearer(token);
        self.http
            .post_json(url, &authorization, body)
            .map_err(|_| AgentControllerError::TransportError)
    }

    fn map_error_response(status: u16, body: &str) -> AgentControllerError {
        if let Ok(parsed) = serde_json::from_str::<ControllerErrorBody>(body) {
            return map_parsed_error(status, parsed.error.code, parsed.error.message);
        }

        match status {
            401 => AgentControllerError::InvalidAgentToken { status },
            403 => AgentControllerError::AgentNameMismatch { status },
            409 => AgentControllerError::RegistrationPlanMismatch { status },
            500..=599 => AgentControllerError::ServerError {
                status,
                code: "internal_error".to_owned(),
                message: "controller returned an error without a parseable body".to_owned(),
            },
            400..=499 => AgentControllerError::InvalidRequest {
                status,
                code: "unknown_client_error".to_owned(),
                message: "controller returned an error without a parseable body".to_owned(),
            },
            _ => AgentControllerError::MalformedResponse { status },
        }
    }

    fn expect_success_json<T: for<'de> Deserialize<'de>>(
        response: HttpResponse,
    ) -> Result<T, AgentControllerError> {
        let status = response.status;
        if (200..300).contains(&status) {
            serde_json::from_str(&response.body)
                .map_err(|_| AgentControllerError::MalformedResponse { status })
        } else {
            Err(Self::map_error_response(status, &response.body))
        }
    }

    fn expect_no_content(response: HttpResponse) -> Result<(), AgentControllerError> {
        let status = response.status;
        if status == 204 {
            Ok(())
        } else {
            Err(Self::map_error_response(status, &response.body))
        }
    }

    pub(crate) fn post_public(&self, path: &str, body: &str) -> Result<HttpResponse, AgentControllerError> {
        let url = join_url(&self.public_url, path);
        self.http
            .post_json_public(&url, body)
            .map_err(|_| AgentControllerError::TransportError)
    }

    pub(crate) fn get_public(&self, path: &str) -> Result<HttpResponse, AgentControllerError> {
        let url = join_url(&self.public_url, path);
        self.http
            .get_json_public(&url)
            .map_err(|_| AgentControllerError::TransportError)
    }

    pub(crate) fn post_authenticated_public(
        &self,
        bearer: &str,
        path: &str,
        body: &str,
    ) -> Result<HttpResponse, AgentControllerError> {
        let url = join_url(&self.public_url, path);
        let authorization = format_bearer(bearer);
        self.http
            .post_json(&url, &authorization, body)
            .map_err(|_| AgentControllerError::TransportError)
    }

    pub(crate) fn delete_authenticated_public(
        &self,
        bearer: &str,
        path: &str,
    ) -> Result<HttpResponse, AgentControllerError> {
        let url = join_url(&self.public_url, path);
        let authorization = format_bearer(bearer);
        self.http
            .delete_bearer(&url, &authorization)
            .map_err(|_| AgentControllerError::TransportError)
    }
}

/// Returns the production Controller HTTP client for the given configuration.
pub fn default_controller_client(config: &ControllerConfig) -> HttpAgentController {
    HttpAgentController::from_config(config)
}

impl AgentController for HttpAgentController {
    fn enroll(
        &self,
        agent_name: &str,
        token: &str,
    ) -> Result<EnrollResponse, AgentControllerError> {
        let url = join_url(&self.public_url, "/enroll");
        let body = serde_json::to_string(&EnrollRequest {
            agent_name: agent_name.to_owned(),
        })
        .map_err(|_| AgentControllerError::MalformedResponse { status: 0 })?;

        let response = self.post(&url, token, &body)?;
        Self::expect_success_json(response)
    }

    fn request_provider_plan(
        &self,
        token: &str,
        request: &ProviderPlanRequest,
    ) -> Result<ProviderPlanResponse, AgentControllerError> {
        let url = join_url(&self.mesh_url, "/provider-plan");
        let body = serde_json::to_string(request)
            .map_err(|_| AgentControllerError::MalformedResponse { status: 0 })?;

        let response = self.post(&url, token, &body)?;
        Self::expect_success_json(response)
    }

    fn register_providers(
        &self,
        token: &str,
        request: &RegisterProvidersRequest,
    ) -> Result<(), AgentControllerError> {
        let url = join_url(&self.mesh_url, "/register");
        let body = serde_json::to_string(request)
            .map_err(|_| AgentControllerError::MalformedResponse { status: 0 })?;

        let response = self.post(&url, token, &body)?;
        Self::expect_no_content(response)
    }

    fn heartbeat(
        &self,
        token: &str,
        request: &HeartbeatRequest,
    ) -> Result<(), AgentControllerError> {
        let url = join_url(&self.mesh_url, "/heartbeat");
        let body = serde_json::to_string(request)
            .map_err(|_| AgentControllerError::MalformedResponse { status: 0 })?;

        let response = self.post(&url, token, &body)?;
        Self::expect_no_content(response)
    }

    fn deregister(
        &self,
        token: &str,
        request: &DeregisterAgentRequest,
    ) -> Result<(), AgentControllerError> {
        let url = join_url(&self.mesh_url, "/deregister");
        let body = serde_json::to_string(request)
            .map_err(|_| AgentControllerError::MalformedResponse { status: 0 })?;

        let response = self.post(&url, token, &body)?;
        Self::expect_no_content(response)
    }
}

impl AgentControllerClient for HttpAgentController {
    fn verify_token_binding(
        &self,
        agent_name: &str,
        token: &AgentToken,
    ) -> Result<(), ControllerBindingError> {
        let request = ProviderPlanRequest {
            agent_name: agent_name.to_owned(),
            providers: vec![],
        };

        match self.request_provider_plan(token.expose_plaintext(), &request) {
            Ok(_) => Ok(()),
            Err(AgentControllerError::InvalidAgentToken { .. }) => {
                Err(ControllerBindingError::InvalidToken)
            }
            Err(AgentControllerError::AgentNameMismatch { .. }) => {
                Err(ControllerBindingError::AgentNameMismatch)
            }
            Err(_) => Err(ControllerBindingError::Unavailable),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ControllerErrorBody {
    error: ControllerErrorDetail,
}

#[derive(Debug, Deserialize)]
struct ControllerErrorDetail {
    code: String,
    message: String,
}

fn format_bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    format!("{base}{path}")
}

fn map_parsed_error(status: u16, code: String, message: String) -> AgentControllerError {
    match code.as_str() {
        "invalid_agent_token" if status == 401 => {
            AgentControllerError::InvalidAgentToken { status }
        }
        "agent_name_mismatch" if status == 403 => {
            AgentControllerError::AgentNameMismatch { status }
        }
        "registration_plan_mismatch" if status == 409 => {
            AgentControllerError::RegistrationPlanMismatch { status }
        }
        _ if (500..=599).contains(&status) => AgentControllerError::ServerError {
            status,
            code,
            message,
        },
        _ if (400..=499).contains(&status) => AgentControllerError::InvalidRequest {
            status,
            code,
            message,
        },
        _ => AgentControllerError::InvalidRequest {
            status,
            code,
            message,
        },
    }
}


#[cfg(test)]
mod tests;
