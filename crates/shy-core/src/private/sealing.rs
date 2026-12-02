//! This member's sealing key, which others wrap channel keys to.

use anyhow::Result;

use super::crypto::new_sealing_key_pair;
use crate::{ops::Op, workspace::Workspace};

impl Workspace {
    /// Makes sure others can hand us channel keys: the newest sealing key is
    /// announced, and the first one is made on first start.
    pub(crate) fn announce_sealing_key(&self) -> Result<()> {
        // A linked device opens keys with its person's secret, handed to it
        // by a sibling; a sealing key of its own would be a second person key.
        if self.my_person() != self.me() {
            return Ok(());
        }
        let (newest, announced) = {
            let state = self.state();
            if !state.mls.is_active() {
                return Ok(());
            }
            let newest = match state.store.sealing_secrets()?.into_iter().next() {
                // A sibling's person key is never announced this way.
                Some(pair) if state.store.is_person_key(&pair.public)? => return Ok(()),
                Some(pair) => pair.public,
                None => {
                    let pair = new_sealing_key_pair()?;
                    state
                        .store
                        .put_sealing_secret(&pair, crate::storage::SecretKind::Person)?;
                    pair.public
                }
            };
            (newest, state.store.sealing_key_of(&self.me())?)
        };
        if announced.as_deref() == Some(newest.as_slice()) {
            return Ok(());
        }
        self.write(Op::SealingKey { public: newest })
    }
}
