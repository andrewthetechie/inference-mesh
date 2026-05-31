use serde::{Deserialize, Serialize};

/// The triple that uniquely identifies one inference endpoint across the mesh.
/// Maps to `/{contributor}/{host}/{backend}/` in the URL space.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RouteKey {
    pub contributor: String,
    pub host: String,
    pub backend: String,
}

impl RouteKey {
    pub fn new(
        contributor: impl Into<String>,
        host: impl Into<String>,
        backend: impl Into<String>,
    ) -> Self {
        Self {
            contributor: contributor.into(),
            host: host.into(),
            backend: backend.into(),
        }
    }

    pub fn url_prefix(&self) -> String {
        format!("/{}/{}/{}", self.contributor, self.host, self.backend)
    }
}

impl std::fmt::Display for RouteKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.contributor, self.host, self.backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_key_url_prefix() {
        let key = RouteKey::new("alice", "strix", "llamacpp-7b");
        assert_eq!(key.url_prefix(), "/alice/strix/llamacpp-7b");
    }
}
