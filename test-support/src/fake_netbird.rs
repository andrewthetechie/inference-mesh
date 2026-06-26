use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agent::{
    has_usable_state, netbird_state_dir, NetbirdRuntime, NetbirdRuntimeError, NetbirdSessionHandle,
};
use controller::http::SetupKeyBroker;
use controller::netbird::{CreatedSetupKey, NetbirdBrokerError};

use crate::mesh_routes::SharedMeshRouteTable;

const DEFAULT_MESH_IP: &str = "100.64.0.42";

/// Fake NetBird setup-key broker for controller enrollment tests.
#[derive(Debug, Default)]
pub struct FakeNetBirdBroker {
    setup_key: String,
    calls: AtomicUsize,
    last_agent_name: Mutex<Option<String>>,
}

impl FakeNetBirdBroker {
    pub fn new(setup_key: impl Into<String>) -> Self {
        Self {
            setup_key: setup_key.into(),
            calls: AtomicUsize::new(0),
            last_agent_name: Mutex::new(None),
        }
    }

    pub fn setup_key_request_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn last_agent_name(&self) -> Option<String> {
        self.last_agent_name.lock().expect("lock").clone()
    }
}

impl SetupKeyBroker for FakeNetBirdBroker {
    fn create_setup_key(
        &self,
        agent_name: &str,
    ) -> Result<CreatedSetupKey, NetbirdBrokerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_agent_name.lock().expect("lock") = Some(agent_name.to_owned());
        Ok(CreatedSetupKey {
            setup_key: self.setup_key.clone(),
        })
    }
}

struct FakeSessionHandle {
    mesh_ip: IpAddr,
    routes: SharedMeshRouteTable,
    proxy_calls: Arc<Mutex<Vec<(u16, String)>>>,
}

impl NetbirdSessionHandle for FakeSessionHandle {
    fn mesh_ip(&self) -> Result<IpAddr, NetbirdRuntimeError> {
        Ok(self.mesh_ip)
    }

    fn start_reverse_proxy(
        &self,
        mesh_port: u16,
        target_addr: &str,
    ) -> Result<(), NetbirdRuntimeError> {
        self.proxy_calls
            .lock()
            .expect("lock")
            .push((mesh_port, target_addr.to_owned()));
        let target_base = if target_addr.starts_with("http://") || target_addr.starts_with("https://")
        {
            target_addr.to_owned()
        } else {
            format!("http://{target_addr}")
        };
        self.routes
            .register(self.mesh_ip, mesh_port, target_base);
        Ok(())
    }
}

/// Fake NetBird runtime for agent startup (reconnect vs enroll paths).
#[derive(Debug)]
pub struct FakeNetbirdRuntime {
    mesh_ip: IpAddr,
    routes: SharedMeshRouteTable,
    reconnect_calls: AtomicUsize,
    start_calls: AtomicUsize,
    proxy_calls: Arc<Mutex<Vec<(u16, String)>>>,
}

impl FakeNetbirdRuntime {
    pub fn new(mesh_ip: IpAddr, routes: SharedMeshRouteTable) -> Self {
        Self {
            mesh_ip,
            routes,
            reconnect_calls: AtomicUsize::new(0),
            start_calls: AtomicUsize::new(0),
            proxy_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn with_default_mesh_ip(routes: SharedMeshRouteTable) -> Self {
        Self::new(
            DEFAULT_MESH_IP.parse().expect("mesh ip"),
            routes,
        )
    }

    pub fn reconnect_call_count(&self) -> usize {
        self.reconnect_calls.load(Ordering::SeqCst)
    }

    pub fn setup_key_request_count(&self) -> usize {
        self.start_calls.load(Ordering::SeqCst)
    }

    pub fn reverse_proxy_calls(&self) -> Vec<(u16, String)> {
        self.proxy_calls.lock().expect("lock").clone()
    }

    pub fn write_persistent_state(state_dir: &Path) {
        let dir = netbird_state_dir(state_dir);
        fs::create_dir_all(&dir).expect("create netbird dir");
        fs::write(dir.join("config.json"), r#"{"identity":"stored"}"#).expect("config");
        fs::write(dir.join("state.json"), r#"{"peer":"stored"}"#).expect("state");
    }
}

impl NetbirdRuntime for FakeNetbirdRuntime {
    fn try_reconnect(
        &self,
        state_dir: &Path,
        _management_url: &str,
        _device_name: &str,
    ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError> {
        self.reconnect_calls.fetch_add(1, Ordering::SeqCst);
        if !has_usable_state(state_dir) {
            return Err(NetbirdRuntimeError::StateRejected);
        }
        Ok(Box::new(FakeSessionHandle {
            mesh_ip: self.mesh_ip,
            routes: Arc::clone(&self.routes),
            proxy_calls: Arc::clone(&self.proxy_calls),
        }))
    }

    fn start_with_setup_key(
        &self,
        state_dir: &Path,
        _management_url: &str,
        _device_name: &str,
        _setup_key: &str,
    ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError> {
        self.start_calls.fetch_add(1, Ordering::SeqCst);
        Self::write_persistent_state(state_dir);
        Ok(Box::new(FakeSessionHandle {
            mesh_ip: self.mesh_ip,
            routes: Arc::clone(&self.routes),
            proxy_calls: Arc::clone(&self.proxy_calls),
        }))
    }
}

pub type SharedFakeNetbirdRuntime = Arc<FakeNetbirdRuntime>;
