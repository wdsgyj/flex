//! Shared Rust runtime. Language-facing bootstrap is versioned through C/JNI.
#[allow(clippy::missing_safety_doc)] // Pointer contract is specified in include/flex_runtime.h.
pub mod abi;
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod android_data;
pub mod bootstrap;
pub mod data;
mod debug;
mod memory;
pub mod registry;

#[allow(clippy::missing_safety_doc)]
pub mod rpc;

#[cfg(target_os = "android")]
mod android_rpc;

pub mod resources;
