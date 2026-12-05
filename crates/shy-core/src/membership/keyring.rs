//! The history a newcomer receives, so they can read everything written
//! before they joined. Which removed members' logs have ended comes with it
//! only as the freezes the device map's digest covers.

use anyhow::Result;
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::device::{BoundFreeze, DeviceRecord};
use crate::{
    crypto::EpochKey,
    storage::{DeviceSource, Store},
};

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

    /// Stores the history with the device map a grant brought, as given:
    /// the digest the newcomer checked proves the device records and bound
    /// freezes are the ones every member counts. The epochs and their
    /// members are on the admin's word.
    pub fn store_with_devices(
        self,
        devices: &[DeviceRecord],
        bound_frozen: &[BoundFreeze],
        store: &Store,
    ) -> Result<()> {
        store.atomically(|store| {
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
