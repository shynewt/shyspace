//! Which held key a sealed op was sealed with, found without trying every
//! key. The key that last matched an op of the same author goes first:
//! honest authors seal one op after another with the same key, or the next
//! one. Otherwise only keys that could make an op count are tried: DM keys,
//! keys the channel's owner log announced, and a channel's first keys while
//! its creation hasn't counted. A key not announced yet is matched against
//! the waiting ops once an owner op announces it.

use std::collections::HashMap;

use anyhow::Result;
use iroh::PublicKey;

use super::{
    crypto::{KeyHint, Slot, commitment, key_hint},
    ids::{PrivateKind, private_kind},
};
use crate::storage::{Store, StoredKey};

impl Store {
    /// The held key `hint` names for an op of `author` in `slot`, among
    /// `channel`'s keys if given, or `None` if no key worth trying does.
    pub(super) fn matching_key(
        &self,
        author: &PublicKey,
        slot: Slot<'_>,
        hint: &KeyHint,
        channel: Option<&str>,
    ) -> Result<Option<StoredKey>> {
        let cached = self.last_keys.borrow().get(author).cloned();
        if let Some(cached) = cached
            && channel.is_none_or(|channel| channel == cached.channel)
        {
            if key_hint(cached.labeled(), slot)? == *hint && self.is_key_held(&cached)? {
                return Ok(Some(cached));
            }
            // An author's next ops often move on to the channel's next key.
            let next_generation = self.keys_of_generation(&cached.channel, cached.generation + 1)?;
            for newer in self.worth_trying(next_generation)? {
                if key_hint(newer.labeled(), slot)? == *hint {
                    self.last_keys.borrow_mut().insert(*author, newer.clone());
                    return Ok(Some(newer));
                }
            }
        }
        for key in self.keys_worth_trying(channel)? {
            if key_hint(key.labeled(), slot)? == *hint {
                self.last_keys.borrow_mut().insert(*author, key.clone());
                return Ok(Some(key));
            }
        }
        #[cfg(all(test, debug_assertions))]
        self.assert_no_skipped_key_could_count(slot, hint, channel)?;
        Ok(None)
    }

    /// Of `keys`, those worth trying on waiting ops.
    pub(super) fn worth_trying(&self, keys: Vec<StoredKey>) -> Result<Vec<StoredKey>> {
        let mut is_created: HashMap<String, bool> = HashMap::new();
        let mut worth = Vec::new();
        for key in keys {
            if private_kind(&key.channel) != Some(PrivateKind::Channel) {
                worth.push(key);
                continue;
            }
            if self
                .announced_generation(&key.channel, &commitment(&key.key))?
                .is_some()
            {
                worth.push(key);
                continue;
            }
            let created = match is_created.get(&key.channel) {
                Some(created) => *created,
                None => {
                    let created = self.next_position(&key.channel)? > 1;
                    is_created.insert(key.channel.clone(), created);
                    created
                }
            };
            if !created && key.generation == 1 {
                worth.push(key);
            }
        }
        Ok(worth)
    }

    fn keys_worth_trying(&self, channel: Option<&str>) -> Result<Vec<StoredKey>> {
        self.worth_trying(self.channel_keys(channel)?)
    }

    /// Checks, in tests, that an op left unmatched matches no held key but
    /// one skipped on purpose, found apart from the matching above: a key of
    /// a private channel that its owner log didn't announce, once the
    /// channel was created or the key isn't its first. Such a key can't make
    /// the op count yet, and is matched again once an owner op announces it.
    #[cfg(all(test, debug_assertions))]
    fn assert_no_skipped_key_could_count(
        &self,
        slot: Slot<'_>,
        hint: &KeyHint,
        channel: Option<&str>,
    ) -> Result<()> {
        for key in self.channel_keys(channel)? {
            if key_hint(key.labeled(), slot)? != *hint {
                continue;
            }
            let is_channel = private_kind(&key.channel) == Some(PrivateKind::Channel);
            let is_created = self.next_position(&key.channel)? > 1;
            let is_announced = (1..=self.latest_generation(&key.channel)?).any(|generation| {
                self.commitment_of(&key.channel, generation)
                    .is_ok_and(|announced| announced == Some(commitment(&key.key)))
            });
            let is_a_first_key_before_creation = !is_created && key.generation == 1;
            assert!(
                is_channel && !is_announced && !is_a_first_key_before_creation,
                "a key that could make the op count matched it but wasn't tried"
            );
        }
        Ok(())
    }
}
