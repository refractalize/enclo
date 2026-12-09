//! Building blocks for SSH-based development environments.
//!
//! Hosts, services, and sessions have independent lifetimes.
pub mod connection;
pub mod install_layout;
pub mod lifecycle;
pub mod session_registry;

pub mod connection_runtime;

pub mod profiles;

pub mod local_container;

pub mod state;

#[cfg(target_os = "linux")]
pub mod wayland_security;
pub mod desktop;

pub mod volume_mapping;

pub mod status;
