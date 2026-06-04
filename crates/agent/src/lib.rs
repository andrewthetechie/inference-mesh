// TODO(PRD-004): remove once main.rs wires every module (IM-12)
#![allow(dead_code)]

pub mod config;
pub mod control_plane;
pub mod health;
pub mod mesh;
pub mod connect;
pub mod register;
pub mod heartbeat;
pub mod shutdown;
pub mod run;
