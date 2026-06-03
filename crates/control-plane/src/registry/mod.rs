use thiserror::Error;

pub mod repo;

#[derive(Error, Debug)]
pub enum RegistryError {
    #[error("duplicate backend name: {0}")]
    DuplicateBackendName(String),

    #[error(transparent)]
    Db(#[from] sqlx::Error),
}
