//! The history a newcomer receives, so they can read everything written
//! before they joined, and the fold of it that every commit binds. Which
//! removed members' logs have ended comes with it only as the freezes the
//! device map's digest covers.

use anyhow::{Context, Result};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::device::{BoundFreeze, DeviceRecord};
use crate::{
    crypto::EpochKey,
    signing::SignerId,
    storage::{DeviceSource, Store},
};

const HISTORY_FOLD_CONTEXT: &str = "shyspace epoch history v1";

/// The fold before the first epoch.
pub(crate) const HISTORY_START: [u8; 32] = [0; 32];

/// Extends the fold of every epoch before `epoch` with it: its number, its
/// members (in any order) and its key. Every member stores the fold through
/// each epoch it knows, and the device map's digest covers the one through
/// the epoch a commit leaves, so devices that disagree on any earlier
/// epoch's members or key can't share the next one.
pub(crate) fn fold_epoch(
    previous: &[u8; 32],
    epoch: u64,
    members: &[PublicKey],
    key: &EpochKey,
) -> Result<[u8; 32]> {
    let members: Vec<[u8; 32]> = sorted_unique(members)
        .iter()
        .map(|member| *member.as_bytes())
        .collect();
    let bytes = postcard::to_stdvec(&(previous, epoch, members, key))?;
    Ok(blake3::derive_key(HISTORY_FOLD_CONTEXT, &bytes))
}

pub(crate) fn sorted_unique(members: &[PublicKey]) -> Vec<PublicKey> {
    let mut members = members.to_vec();
    members.sort_unstable();
    members.dedup();
    members
}

/// One past epoch: its key and who could write in it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct KeyringEntry {
    pub epoch: u64,
    pub key: EpochKey,
    pub members: Vec<PublicKey>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct KeyHistory {
    pub epochs: Vec<KeyringEntry>,
}

impl KeyHistory {
    /// Whether it holds one entry per epoch, in order and with none missing
    /// in between: a missing epoch would read as every device in the one
    /// before it being removed.
    pub fn has_one_entry_per_epoch(&self) -> bool {
        self.epochs
            .windows(2)
            .all(|pair| pair[0].epoch.checked_add(1) == Some(pair[1].epoch))
    }

    pub fn collect(store: &Store) -> Result<Self> {
        let mut epochs = Vec::new();
        for (epoch, key) in store.epoch_keys()? {
            epochs.push(KeyringEntry {
                epoch,
                key,
                members: store.epoch_members(epoch)?,
            });
        }
        Ok(Self { epochs })
    }

    /// The fold through every epoch but the last: what the digest of the
    /// commit that let a newcomer in covers. The last epoch is the one it
    /// joined at, checked against the group itself.
    pub fn fold_before_last(&self) -> Result<[u8; 32]> {
        let (_, earlier) = self.epochs.split_last().context("the grant's history is empty")?;
        earlier.iter().try_fold(HISTORY_START, |previous, entry| {
            fold_epoch(&previous, entry.epoch, &entry.members, &entry.key)
        })
    }

    /// Stores the history with the device map and pins a grant or hand-over
    /// brought, as given. A grant's are checked against the digest first:
    /// they are then the device records, bound freezes, pins and epochs
    /// every member holds.
    pub fn store_with_devices(
        self,
        devices: &[DeviceRecord],
        bound_frozen: &[BoundFreeze],
        signing_keys: &[SignerId],
        store: &Store,
    ) -> Result<()> {
        store.atomically(|store| {
            for signer in signing_keys {
                store.pin_signing_key(signer)?;
            }
            for freeze in bound_frozen {
                store.freeze_log(&freeze.member, freeze.last_seq, freeze.epoch)?;
            }
            for record in devices {
                store.put_device(record, DeviceSource::Grant, 0)?;
            }
            for entry in self.epochs {
                store.put_epoch(entry.epoch, &entry.key, &entry.members)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    #[test]
    fn the_fold_ignores_member_order_and_repeats_and_changes_with_every_part() {
        let [ada, bob] = [(); 2].map(|()| SecretKey::generate().public());
        let fold = fold_epoch(&HISTORY_START, 3, &[ada, bob], &[1; 32]).unwrap();
        assert_eq!(
            fold_epoch(&HISTORY_START, 3, &[bob, ada, bob], &[1; 32]).unwrap(),
            fold
        );

        for changed in [
            fold_epoch(&[9; 32], 3, &[ada, bob], &[1; 32]),
            fold_epoch(&HISTORY_START, 4, &[ada, bob], &[1; 32]),
            fold_epoch(&HISTORY_START, 3, &[ada], &[1; 32]),
            fold_epoch(&HISTORY_START, 3, &[ada, bob], &[2; 32]),
        ] {
            assert_ne!(changed.unwrap(), fold);
        }
    }

    #[test]
    fn a_history_folds_every_epoch_but_the_last_in_order() {
        let [ada, bob] = [(); 2].map(|()| SecretKey::generate().public());
        let entry = |epoch, members: &[PublicKey]| KeyringEntry {
            epoch,
            key: [epoch as u8; 32],
            members: members.to_vec(),
        };
        let history = KeyHistory {
            epochs: vec![entry(0, &[ada]), entry(1, &[ada, bob]), entry(2, &[bob])],
        };

        let first = fold_epoch(&HISTORY_START, 0, &[ada], &[0; 32]).unwrap();
        let second = fold_epoch(&first, 1, &[ada, bob], &[1; 32]).unwrap();
        assert_eq!(history.fold_before_last().unwrap(), second);
        assert!(KeyHistory { epochs: Vec::new() }.fold_before_last().is_err());
    }
}
