//! Private channels and DMs: content only their members can read.

mod actions;
mod apply;
pub mod crypto;
pub mod ids;
mod key_matching;
pub mod ops;
mod owner_chain;
pub(crate) mod owner_log;
mod person_keys;
pub mod person_secrets;
mod reads;
mod rules;
mod sealing;
mod succession;
