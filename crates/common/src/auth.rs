/// Trusted header names injected by the control plane's auth service.
/// These are set after successful authentication and stripped by Traefik before reaching clients.
pub const HEADER_CONSUMER: &str = "X-IM-Consumer";
pub const HEADER_PROJECT: &str = "X-IM-Project";

/// Prefix for API tokens issued by the control plane.
pub const API_TOKEN_PREFIX: &str = "ri_live_";
