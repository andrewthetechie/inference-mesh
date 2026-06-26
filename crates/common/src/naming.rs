//! Shared validation for agent names, provider names, and model strings.

use std::collections::HashSet;
use std::fmt;

/// Validation error for naming and model rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingError {
    /// Field label identifying which value failed validation (e.g. `agent_name`, `model`).
    pub field: String,
    /// Human-readable reason without secret or token values.
    pub message: String,
}

impl fmt::Display for NamingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for NamingError {}

fn naming_error(field: &str, message: impl Into<String>) -> NamingError {
    NamingError {
        field: field.to_string(),
        message: message.into(),
    }
}

/// Validates a lowercase slug used for agent or provider names.
///
/// Slugs must match `^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$` (1–63 characters).
pub fn validate_slug(field_name: &str, value: &str) -> Result<(), NamingError> {
    if value.is_empty() {
        return Err(naming_error(
            field_name,
            "must not be empty",
        ));
    }

    if value.len() > 63 {
        return Err(naming_error(
            field_name,
            "must be at most 63 characters",
        ));
    }

    let mut chars = value.chars();
    let first = chars.next().expect("non-empty value");
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(naming_error(
            field_name,
            "must start with a lowercase letter or digit",
        ));
    }

    if value.len() == 1 {
        return Ok(());
    }

    let last = value.chars().last().expect("len >= 2");
    if !last.is_ascii_lowercase() && !last.is_ascii_digit() {
        return Err(naming_error(
            field_name,
            "must end with a lowercase letter or digit",
        ));
    }

    for ch in value.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
            continue;
        }
        return Err(naming_error(
            field_name,
            "must contain only lowercase letters, digits, and hyphens",
        ));
    }

    Ok(())
}

/// Validates a model string: non-empty and must not contain `/`.
pub fn validate_model_name(value: &str) -> Result<(), NamingError> {
    const FIELD: &str = "model";

    if value.is_empty() {
        return Err(naming_error(FIELD, "must not be empty"));
    }

    if value.contains('/') {
        return Err(naming_error(
            FIELD,
            "must not contain '/'",
        ));
    }

    Ok(())
}

/// Ensures model strings within one provider are unique.
pub fn validate_unique_models(models: &[String]) -> Result<(), NamingError> {
    const FIELD: &str = "model";

    let mut seen = HashSet::with_capacity(models.len());
    for model in models {
        if !seen.insert(model.as_str()) {
            return Err(naming_error(
                FIELD,
                "duplicate model name",
            ));
        }
    }

    Ok(())
}

/// Builds the published LiteLLM model name: `<agent-name>/<provider-name>/<model>`.
pub fn published_model_name(agent_name: &str, provider_name: &str, model: &str) -> String {
    format!("{agent_name}/{provider_name}/{model}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_slug_accepts_valid_agent_names() {
        assert!(validate_slug("agent_name", "alice-workstation").is_ok());
        assert!(validate_slug("agent_name", "gpu1").is_ok());
        assert!(validate_slug("agent_name", "a").is_ok());
    }

    #[test]
    fn validate_slug_accepts_63_character_boundary() {
        let slug = format!("a{}z", "b".repeat(61));
        assert_eq!(slug.len(), 63);
        assert!(validate_slug("agent_name", &slug).is_ok());
    }

    #[test]
    fn validate_slug_rejects_empty() {
        let err = validate_slug("agent_name", "").unwrap_err();
        assert_eq!(err.field, "agent_name");
        assert!(err.to_string().contains("agent_name"));
        assert!(err.to_string().contains("must not be empty"));
    }

    #[test]
    fn validate_slug_rejects_uppercase() {
        let err = validate_slug("provider_name", "Alice").unwrap_err();
        assert_eq!(err.field, "provider_name");
        assert!(err.to_string().contains("provider_name"));
    }

    #[test]
    fn validate_slug_rejects_underscores() {
        let err = validate_slug("provider_name", "alice_workstation").unwrap_err();
        assert_eq!(err.field, "provider_name");
        assert!(err.to_string().contains("provider_name"));
    }

    #[test]
    fn validate_slug_rejects_leading_hyphen() {
        let err = validate_slug("provider_name", "-alice").unwrap_err();
        assert_eq!(err.field, "provider_name");
        assert!(err.to_string().contains("provider_name"));
    }

    #[test]
    fn validate_slug_rejects_trailing_hyphen() {
        let err = validate_slug("provider_name", "alice-").unwrap_err();
        assert_eq!(err.field, "provider_name");
        assert!(err.to_string().contains("provider_name"));
    }

    #[test]
    fn validate_slug_rejects_too_long() {
        let slug = format!("a{}z", "b".repeat(62));
        assert_eq!(slug.len(), 64);
        let err = validate_slug("provider_name", &slug).unwrap_err();
        assert_eq!(err.field, "provider_name");
        assert!(err.to_string().contains("provider_name"));
        assert!(err.to_string().contains("63 characters"));
    }

    #[test]
    fn validate_model_name_accepts_valid() {
        assert!(validate_model_name("llama3").is_ok());
        assert!(validate_model_name("mistral-7b").is_ok());
    }

    #[test]
    fn validate_model_name_rejects_empty() {
        let err = validate_model_name("").unwrap_err();
        assert_eq!(err.field, "model");
        assert!(err.to_string().contains("model"));
        assert!(err.to_string().contains("must not be empty"));
    }

    #[test]
    fn validate_model_name_rejects_slash() {
        let err = validate_model_name("org/model").unwrap_err();
        assert_eq!(err.field, "model");
        assert!(err.to_string().contains("model"));
        assert!(err.to_string().contains('/'));
    }

    #[test]
    fn validate_unique_models_accepts_unique() {
        let models = vec!["llama3".into(), "mistral".into()];
        assert!(validate_unique_models(&models).is_ok());
    }

    #[test]
    fn validate_unique_models_rejects_duplicates() {
        let models = vec!["llama3".into(), "llama3".into()];
        let err = validate_unique_models(&models).unwrap_err();
        assert_eq!(err.field, "model");
        assert!(err.to_string().contains("model"));
        assert!(err.to_string().contains("duplicate"));
    }

    #[test]
    fn published_model_name_formats_correctly() {
        assert_eq!(
            published_model_name("alice-workstation", "ollama", "llama3"),
            "alice-workstation/ollama/llama3"
        );
    }

    #[test]
    fn error_messages_do_not_echo_secret_values() {
        let secret = "sk_SUPER_SECRET_token";
        let err = validate_slug("agent_name", secret).unwrap_err();
        assert!(!err.to_string().contains(secret));
        assert!(!err.to_string().contains("SUPER_SECRET"));
        assert!(err.to_string().contains("agent_name"));
    }
}
