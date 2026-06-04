use thiserror::Error;

pub mod reaper;
pub mod repo;

/// SQL fragment for a parameterized interval in seconds.
/// The `$N` placeholder is filled by the caller's bind position.
pub const TTL_WINDOW: &str = r#"interval '1 second' * $N"#;

#[derive(Error, Debug)]
pub enum RegistryError {
    #[error("duplicate backend name: {0}")]
    DuplicateBackendName(String),

    #[error(transparent)]
    Validation(#[from] common::registration::ValidationError),

    #[error(transparent)]
    Db(#[from] sqlx::Error),
}
