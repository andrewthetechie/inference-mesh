use std::net::IpAddr;
use std::sync::Mutex;

use async_trait::async_trait;
use netbird_embed::{Client, ClientOptions};

use super::{MeshClient, MeshError};

/// Real mesh client backed by `netbird-embed`.
pub struct NetbirdMeshClient {
    management_url: String,
    device_name: String,
    inner: Mutex<Option<Client>>,
}

impl NetbirdMeshClient {
    pub fn new(management_url: impl Into<String>, device_name: impl Into<String>) -> Self {
        Self {
            management_url: management_url.into(),
            device_name: device_name.into(),
            inner: Mutex::new(None),
        }
    }

    fn enroll_opts(&self, setup_key: &str) -> ClientOptions {
        ClientOptions {
            setup_key: Some(setup_key.to_string()),
            management_url: Some(self.management_url.clone()),
            device_name: Some(self.device_name.clone()),
            ..Default::default()
        }
    }

    fn reconnect_opts(&self) -> ClientOptions {
        ClientOptions {
            setup_key: None,
            management_url: Some(self.management_url.clone()),
            device_name: Some(self.device_name.clone()),
            ..Default::default()
        }
    }
}

#[async_trait]
impl MeshClient for NetbirdMeshClient {
    async fn connect(&self, setup_key: Option<&str>) -> Result<(), MeshError> {
        let opts = match setup_key {
            Some(key) => self.enroll_opts(key),
            None => self.reconnect_opts(),
        };

        let client = Client::new(opts).map_err(|e| MeshError::Other(e.to_string()))?;
        client.start().map_err(|e| {
            let msg = e.to_string();
            if msg.contains("enroll")
                || msg.contains("identity")
                || msg.contains("rejected")
                || msg.contains("auth")
            {
                MeshError::NeedsEnrollment
            } else {
                MeshError::Other(msg)
            }
        })?;
        *self.inner.lock().unwrap() = Some(client);
        Ok(())
    }

    fn mesh_ip(&self) -> Result<IpAddr, MeshError> {
        let inner = self.inner.lock().unwrap();
        let client = inner.as_ref().ok_or(MeshError::NotConnected)?;
        let status = client.status().map_err(|e| MeshError::Other(e.to_string()))?;
        status
            .ip
            .parse()
            .map_err(|e| MeshError::Other(format!("invalid mesh IP '{}': {}", status.ip, e)))
    }

    async fn stop(&self) -> Result<(), MeshError> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(client) = inner.as_mut() {
            client.stop().map_err(|e| MeshError::Other(e.to_string()))?;
        }
        *inner = None;
        Ok(())
    }
}
