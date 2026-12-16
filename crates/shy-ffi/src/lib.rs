//! The core for the phone apps: a thin layer over `shy-core`'s `Workspaces`
//! and `Workspace` that UniFFI turns into Swift and Kotlin. Like the desktop's
//! Tauri commands, it maps calls one to one and holds no logic. Every call that
//! touches the core runs on this crate's own Tokio runtime, off the app's
//! threads.

#[cfg(target_os = "android")]
mod android;
mod app;
mod error;
mod keys;
mod runtime;
mod workspace;

#[cfg(test)]
mod tests;

pub use app::{BucketSettings, OpenFailure, ShyApp};
pub use error::ShyError;
pub use keys::{DeviceKeyStore, DeviceKeyStoreError};
pub use workspace::{ChangeListener, ShyWorkspace, Subscription, SyncProblems};

uniffi::setup_scaffolding!();

/// How many bytes every notice is: a push of any other size isn't one.
#[uniffi::export]
pub fn notice_wire_len() -> u32 {
    shy_core::notices::format::NOTICE_WIRE_LEN as u32
}
