//! Notices: the small sealed message a phone gets by push when a message
//! for it was sent, so it can alert before it syncs.

mod after_sync;
pub mod endpoint;
pub mod format;
mod receive;
mod registration;
mod shown;
