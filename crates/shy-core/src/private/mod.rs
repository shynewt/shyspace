//! Private channels and DMs: content only their members can read.

mod actions;
mod apply;
pub mod crypto;
pub mod ids;
mod key_matching;
pub mod ops;
pub(crate) mod owner_log;
pub(crate) mod owner_tree;
mod person_keys;
pub mod person_secrets;
mod reads;
mod rules;
mod sealing;
mod succession;
