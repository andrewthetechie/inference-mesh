use std::collections::BTreeMap;
use std::ops::Deref;
use std::path::Path;

use serde::Deserialize;
use subtle::ConstantTimeEq;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum TokenStoreError {
    #[error("IO error reading '{path}': {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },

    #[error("Parse error in '{path}': {reason}")]
    Parse { path: String, reason: String },

    #[error("Token key '{key}' in '{path}' does not start with 'ri_'")]
    InvalidKey { path: String, key: String },

    #[error("Token key '{key}' in '{path}' has an empty or whitespace-only handle")]
    EmptyHandle { path: String, key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contributor(pub String);

impl std::fmt::Display for Contributor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AsRef<str> for Contributor {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for Contributor {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug, Deserialize)]
struct TokenConfig {
    tokens: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct TokenStore {
    entries: Vec<(String, String)>,
}

impl TokenStore {
    pub fn from_file(path: &Path) -> Result<TokenStore, TokenStoreError> {
        let content = std::fs::read_to_string(path).map_err(|e| TokenStoreError::Io {
            path: path.display().to_string(),
            source: e,
        })?;

        Self::from_str(path, &content)
    }

    fn from_str(path: &Path, content: &str) -> Result<TokenStore, TokenStoreError> {
        let config: TokenConfig = toml::from_str(content).map_err(|e| TokenStoreError::Parse {
            path: path.display().to_string(),
            reason: e.to_string(),
        })?;

        let path_str = path.display().to_string();
        for (key, handle) in &config.tokens {
            if !key.starts_with("ri_") {
                return Err(TokenStoreError::InvalidKey {
                    path: path_str.clone(),
                    key: key.clone(),
                });
            }
            if handle.trim().is_empty() {
                return Err(TokenStoreError::EmptyHandle {
                    path: path_str.clone(),
                    key: key.clone(),
                });
            }
        }

        let entries: Vec<(String, String)> = config.tokens.into_iter().collect();
        Ok(TokenStore { entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn resolve(&self, bearer: &str) -> Option<Contributor> {
        let bearer_bytes = bearer.as_bytes();
        let mut matched_handle: Option<String> = None;

        for (token, handle) in &self.entries {
            let is_match = bearer_bytes.ct_eq(token.as_bytes()).into();
            if is_match {
                matched_handle = Some(handle.clone());
            }
        }

        matched_handle.map(Contributor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_toml(dir: &tempfile::TempDir, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn resolve_known_token() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_x" = "alice"
"#,
        );

        let store = TokenStore::from_file(&path).unwrap();
        assert_eq!(store.resolve("ri_x"), Some(Contributor("alice".into())));
    }

    #[test]
    fn resolve_unknown_token() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_x" = "alice"
"#,
        );

        let store = TokenStore::from_file(&path).unwrap();
        assert_eq!(store.resolve("ri_unknown"), None);
    }

    #[test]
    fn many_tokens_one_handle() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_a" = "alice"
"ri_b" = "alice"
"#,
        );

        let store = TokenStore::from_file(&path).unwrap();
        assert_eq!(store.resolve("ri_a"), Some(Contributor("alice".into())));
        assert_eq!(store.resolve("ri_b"), Some(Contributor("alice".into())));
    }

    #[test]
    fn from_file_missing_path() {
        let path = std::path::Path::new("/nonexistent/path/to/tokens.toml");
        let err = TokenStore::from_file(path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("/nonexistent/path/to/tokens.toml"),
            "error message should contain the path: {msg}"
        );
    }

    #[test]
    fn from_file_malformed_toml() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(&dir, "tokens.toml", "this is not valid toml {{{");

        let err = TokenStore::from_file(&path).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Parse error"), "expected parse error: {msg}");
    }

    #[test]
    fn from_file_wrong_shape() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_x" = 42
"#,
        );

        let err = TokenStore::from_file(&path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Parse error"),
            "expected parse error for wrong shape: {msg}"
        );
    }

    #[test]
    fn from_file_empty_tokens() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(&dir, "tokens.toml", "[tokens]\n");

        let store = TokenStore::from_file(&path).unwrap();
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn from_file_rejects_non_ri_prefix() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_valid" = "alice"
"bad_key" = "bob"
"#,
        );

        let err = TokenStore::from_file(&path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("bad_key"),
            "error should mention the invalid key: {msg}"
        );
        assert!(
            msg.contains("ri_"),
            "error should mention the required prefix: {msg}"
        );
    }

    #[test]
    fn from_file_rejects_empty_handle() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_valid" = "alice"
"ri_empty" = ""
"#,
        );

        let err = TokenStore::from_file(&path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("ri_empty"),
            "error should mention the offending key: {msg}"
        );
    }

    #[test]
    fn from_file_rejects_whitespace_only_handle() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_toml(
            &dir,
            "tokens.toml",
            r#"[tokens]
"ri_valid" = "alice"
"ri_ws" = "   "
"#,
        );

        let err = TokenStore::from_file(&path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("ri_ws"),
            "error should mention the offending key: {msg}"
        );
    }
}
