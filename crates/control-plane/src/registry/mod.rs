use thiserror::Error;

pub mod reaper;
pub mod repo;

#[derive(Error, Debug)]
pub enum RegistryError {
    #[error("duplicate backend name: {0}")]
    DuplicateBackendName(String),

    #[error(transparent)]
    Validation(#[from] common::registration::ValidationError),

    #[error(transparent)]
    Db(#[from] sqlx::Error),
}
