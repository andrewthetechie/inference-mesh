use std::net::IpAddr;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
pub struct MeshRouteTable {
    routes: Mutex<Vec<(IpAddr, u16, String)>>,
}

impl MeshRouteTable {
    pub fn register(&self, mesh_ip: IpAddr, mesh_port: u16, target_base: String) {
        self.routes
            .lock()
            .expect("lock")
            .push((mesh_ip, mesh_port, target_base));
    }

    pub fn resolve(&self, mesh_ip: IpAddr, mesh_port: u16) -> Option<String> {
        self.routes
            .lock()
            .expect("lock")
            .iter()
            .find(|(ip, port, _)| *ip == mesh_ip && *port == mesh_port)
            .map(|(_, _, target)| target.clone())
    }

    pub fn routes(&self) -> Vec<(IpAddr, u16, String)> {
        self.routes.lock().expect("lock").clone()
    }
}

pub type SharedMeshRouteTable = Arc<MeshRouteTable>;
