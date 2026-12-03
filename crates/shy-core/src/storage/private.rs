//! Private channel state: each channel's numbered log of owner ops, who owns
//! it from which position, its key generations, the keys we hold, and DM
//! members. Rows record the op that made them (`origin`).

use anyhow::{Context, Result};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::Store;
use crate::private::{
    crypto::{ChannelKey, Commitment, LabeledKey, commitment},
    ids::PrivateKind,
    owner_log::{OwnerEffect, OwnerFacts},
};
use crate::storage::{
    Closure, Ending, Membership,
    device_cuts::{OwnerCut, ROW_WITHOUT_EPOCH},
};

/// Private channel state, all re-derived from the log by a rebuild.
pub(super) const PRIVATE_STATE_TABLES: &[&str] = &[
    "private_channels",
    "private_owners",
    "private_positions",
    "private_generations",
    "private_keys",
    "private_adds",
    "private_closures",
    "private_add_cuts",
    "private_closure_cuts",
    "private_owner_cuts",
    "dm_members",
    "sealed_pending",
    "private_applied",
];

/// The op a row comes from.
#[derive(Clone, Copy)]
pub struct Origin<'a> {
    pub author: &'a PublicKey,
    pub seq: u64,
}

#[derive(Clone, PartialEq)]
pub struct StoredKey {
    pub channel: String,
    pub generation: u64,
    pub key: ChannelKey,
}

impl StoredKey {
    pub fn labeled(&self) -> LabeledKey<'_> {
        LabeledKey {
            key: &self.key,
            channel: &self.channel,
            generation: self.generation,
        }
    }
}

fn kind_name(kind: PrivateKind) -> &'static str {
    match kind {
        PrivateKind::Channel => "channel",
        PrivateKind::Dm => "dm",
    }
}

pub(super) fn read_key(bytes: Vec<u8>) -> rusqlite::Result<PublicKey> {
    let array: [u8; 32] = bytes.try_into().map_err(|_| rusqlite::Error::InvalidQuery)?;
    PublicKey::from_bytes(&array).map_err(|_| rusqlite::Error::InvalidQuery)
}

impl Store {
    pub(crate) fn record_private_channel(
        &self,
        id: &str,
        kind: PrivateKind,
        origin: Origin<'_>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO private_channels (id, kind, origin_author, origin_seq) VALUES (?, ?, ?, ?)",
            params![id, kind_name(kind), origin.author.as_bytes(), origin.seq],
        )?;
        Ok(())
    }

    /// Private channels and DMs we hold state for.
    pub fn private_channel_ids(&self) -> Result<Vec<String>> {
        let mut statement = self.db.prepare("SELECT id FROM private_channels ORDER BY id")?;
        let ids = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// The position the channel's next owner op must take (its creation is 1).
    pub fn next_position(&self, channel: &str) -> Result<u64> {
        let last: Option<u64> = self.db.query_row(
            "SELECT MAX(position) FROM private_positions WHERE channel = ?",
            [channel],
            |row| row.get(0),
        )?;
        Ok(last.unwrap_or(0) + 1)
    }

    pub(crate) fn record_position(
        &self,
        channel: &str,
        position: u64,
        origin: Origin<'_>,
        epoch: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO private_positions (channel, position, origin_author, origin_seq, epoch)
             VALUES (?, ?, ?, ?, ?)",
            params![channel, position, origin.author.as_bytes(), origin.seq, epoch],
        )?;
        Ok(())
    }

    /// The epoch the op that took `position` was sealed in.
    pub(crate) fn position_epoch(&self, channel: &str, position: u64) -> Result<u64> {
        let epoch: Option<u64> = self
            .db
            .query_row(
                "SELECT epoch FROM private_positions WHERE channel = ? AND position = ?",
                params![channel, position],
                |row| row.get(0),
            )
            .optional()?
            .context("a position before the next one without its op")?;
        epoch.context(ROW_WITHOUT_EPOCH)
    }

    /// Makes `owner` own the channel from `from_position` on, with
    /// `managing`, one of their devices, writing its owner ops.
    pub(crate) fn set_owner_from(
        &self,
        channel: &str,
        from_position: u64,
        holder: Holder<'_>,
        origin: Origin<'_>,
        epoch: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO private_owners (channel, from_position, owner, managing, origin_author, origin_seq, epoch)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                channel,
                from_position,
                holder.owner.as_bytes(),
                holder.managing.as_bytes(),
                origin.author.as_bytes(),
                origin.seq,
                epoch
            ],
        )?;
        Ok(())
    }

    /// Who owns the channel at `position`, as far as the positions before
    /// it say.
    pub fn owner_at(&self, channel: &str, position: u64) -> Result<Option<PublicKey>> {
        self.holder_column_at(channel, position, "owner")
    }

    /// The device that may write `position`.
    pub fn managing_at(&self, channel: &str, position: u64) -> Result<Option<PublicKey>> {
        self.holder_column_at(channel, position, "managing")
    }

    fn holder_column_at(&self, channel: &str, position: u64, column: &str) -> Result<Option<PublicKey>> {
        let key: Option<Vec<u8>> = self
            .db
            .query_row(
                &format!(
                    "SELECT {column} FROM private_owners WHERE channel = ? AND from_position <= ?
                     ORDER BY from_position DESC LIMIT 1"
                ),
                params![channel, position],
                |row| row.get(0),
            )
            .optional()?;
        Ok(key.map(read_key).transpose()?)
    }

    /// Who owns the channel now: whoever owns its next position.
    pub fn current_owner(&self, channel: &str) -> Result<Option<PublicKey>> {
        self.owner_at(channel, self.next_position(channel)?)
    }

    /// The device that manages the channel now.
    pub fn managing_device(&self, channel: &str) -> Result<Option<PublicKey>> {
        self.managing_at(channel, self.next_position(channel)?)
    }

    pub(crate) fn record_generation(
        &self,
        channel: &str,
        generation: u64,
        commitment: &Commitment,
        origin: Origin<'_>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO private_generations (channel, generation, commitment, origin_author, origin_seq)
             VALUES (?, ?, ?, ?, ?)",
            params![
                channel,
                generation,
                commitment.as_slice(),
                origin.author.as_bytes(),
                origin.seq
            ],
        )?;
        Ok(())
    }

    /// The newest key generation the channel's owners have announced, or 0.
    pub fn latest_generation(&self, channel: &str) -> Result<u64> {
        let latest: Option<u64> = self.db.query_row(
            "SELECT MAX(generation) FROM private_generations WHERE channel = ?",
            [channel],
            |row| row.get(0),
        )?;
        Ok(latest.unwrap_or(0))
    }

    pub fn commitment_of(&self, channel: &str, generation: u64) -> Result<Option<Commitment>> {
        let bytes: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT commitment FROM private_generations WHERE channel = ? AND generation = ?",
                params![channel, generation],
                |row| row.get(0),
            )
            .optional()?;
        bytes
            .map(|bytes| bytes.try_into().ok().context("malformed stored commitment"))
            .transpose()
    }

    /// Returns whether the key is new to us.
    pub(crate) fn put_channel_key(&self, key: &StoredKey, origin: Origin<'_>) -> Result<bool> {
        let inserted = self.db.execute(
            "INSERT OR IGNORE INTO private_keys (channel, generation, key, origin_author, origin_seq)
             VALUES (?, ?, ?, ?, ?)",
            params![
                key.channel,
                key.generation,
                key.key.as_slice(),
                origin.author.as_bytes(),
                origin.seq
            ],
        )?;
        Ok(inserted > 0)
    }

    /// The generation whose key `commitment` names, if the channel's
    /// owners announced it. Keys are told apart by their commitment: two
    /// keys can share a generation number.
    pub fn announced_generation(&self, channel: &str, commitment: &Commitment) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT generation FROM private_generations WHERE channel = ? AND commitment = ?",
                params![channel, commitment.as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The keys of `channel` we hold under `generation`.
    pub(crate) fn keys_of_generation(&self, channel: &str, generation: u64) -> Result<Vec<StoredKey>> {
        let mut statement = self.db.prepare(
            "SELECT DISTINCT key FROM private_keys WHERE channel = ? AND generation = ? ORDER BY key",
        )?;
        let keys: Vec<Vec<u8>> = statement
            .query_map(params![channel, generation], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        keys.into_iter()
            .map(|key| {
                Ok(StoredKey {
                    channel: channel.to_owned(),
                    generation,
                    key: key
                        .try_into()
                        .ok()
                        .context("a stored channel key of the wrong length")?,
                })
            })
            .collect()
    }

    /// Whether we still hold `key`, under its channel and generation.
    pub(crate) fn is_key_held(&self, key: &StoredKey) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM private_keys WHERE channel = ? AND generation = ? AND key = ?",
            params![key.channel, key.generation, key.key.as_slice()],
        )
    }

    /// Whether we hold the key announced as `generation` with commitment
    /// `announced`. The generation is part of the label a key opens with,
    /// so the same bytes held under another number don't count.
    pub fn holds_key(&self, channel: &str, generation: u64, announced: &Commitment) -> Result<bool> {
        Ok(self
            .channel_keys(Some(channel))?
            .iter()
            .any(|key| key.generation == generation && commitment(&key.key) == *announced))
    }

    /// Keys of `channel` its owners vouched for (announced under the
    /// generation they were granted as), oldest first.
    pub fn vouched_keys(&self, channel: &str) -> Result<Vec<StoredKey>> {
        let mut vouched = Vec::new();
        for key in self.channel_keys(Some(channel))? {
            if self.announced_generation(channel, &commitment(&key.key))? == Some(key.generation) {
                vouched.push(key);
            }
        }
        Ok(vouched)
    }

    /// The position of the owner op that announced key `generation`.
    pub fn generation_position(&self, channel: &str, generation: u64) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT p.position FROM private_generations g JOIN private_positions p
                     ON p.channel = g.channel AND p.origin_author = g.origin_author AND p.origin_seq = g.origin_seq
                 WHERE g.channel = ? AND g.generation = ?",
                params![channel, generation],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Whether we hold every key announced before `position`, each by its
    /// commitment and the generation it was announced as. Owner ops only
    /// count under announced keys, so then we can open anything that could
    /// take `position`.
    pub fn holds_keys_announced_before(&self, channel: &str, position: u64) -> Result<bool> {
        let mut statement = self.db.prepare(
            "SELECT g.generation, g.commitment FROM private_generations g JOIN private_positions p
                 ON p.channel = g.channel AND p.origin_author = g.origin_author AND p.origin_seq = g.origin_seq
             WHERE g.channel = ?1 AND p.position < ?2",
        )?;
        let announced: Vec<(u64, Vec<u8>)> = statement
            .query_map(params![channel, position], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let held: Vec<(u64, Commitment)> = self
            .channel_keys(Some(channel))?
            .iter()
            .map(|key| (key.generation, commitment(&key.key)))
            .collect();
        for (generation, bytes) in announced {
            let announced: Commitment = bytes.try_into().ok().context("malformed stored commitment")?;
            if !held.contains(&(generation, announced)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The op that took `position` in the channel's owner log.
    pub fn position_origin(&self, channel: &str, position: u64) -> Result<Option<(PublicKey, u64)>> {
        let origin: Option<(Vec<u8>, u64)> = self
            .db
            .query_row(
                "SELECT origin_author, origin_seq FROM private_positions WHERE channel = ? AND position = ?",
                params![channel, position],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        origin
            .map(|(author, seq)| Ok((read_key(author)?, seq)))
            .transpose()
    }

    /// Every key we hold for `channel` (or for all channels), vouched for or
    /// not, oldest generation first.
    pub fn channel_keys(&self, channel: Option<&str>) -> Result<Vec<StoredKey>> {
        let mut statement = self.db.prepare(
            "SELECT DISTINCT channel, generation, key FROM private_keys
             WHERE ?1 IS NULL OR channel = ?1 ORDER BY channel, generation, key",
        )?;
        let keys = statement
            .query_map([channel], |row| {
                let key: Vec<u8> = row.get(2)?;
                Ok(StoredKey {
                    channel: row.get(0)?,
                    generation: row.get(1)?,
                    key: key.try_into().map_err(|_| rusqlite::Error::InvalidQuery)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// The newest DM key we got in a grant signed by `granter`.
    pub(crate) fn dm_key_granted_by(&self, channel: &str, granter: &PublicKey) -> Result<Option<StoredKey>> {
        let key: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT key FROM private_keys WHERE channel = ? AND generation = 0 AND origin_author = ?
                 ORDER BY origin_seq DESC LIMIT 1",
                params![channel, granter.as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        key.map(|key| {
            Ok(StoredKey {
                channel: channel.to_owned(),
                generation: 0,
                key: key
                    .try_into()
                    .ok()
                    .context("a stored DM key of the wrong length")?,
            })
        })
        .transpose()
    }

    /// Whether we hold the key the owner announced for `channel`'s newest
    /// generation (not just any key granted under that number).
    pub fn holds_newest_key(&self, channel: &str) -> Result<bool> {
        let newest = self.latest_generation(channel)?;
        let Some(announced) = self.commitment_of(channel, newest)? else {
            return Ok(false);
        };
        self.holds_key(channel, newest, &announced)
    }

    pub(crate) fn put_dm_members(&self, channel: &str, members: &[PublicKey]) -> Result<()> {
        for member in members {
            self.db.execute(
                "INSERT OR IGNORE INTO dm_members (channel, member) VALUES (?, ?)",
                params![channel, member.as_bytes()],
            )?;
        }
        Ok(())
    }

    pub fn dm_members(&self, channel: &str) -> Result<Vec<PublicKey>> {
        let mut statement = self
            .db
            .prepare("SELECT member FROM dm_members WHERE channel = ? ORDER BY member")?;
        let members = statement
            .query_map([channel], |row| read_key(row.get(0)?))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(members)
    }

    /// The facts the owner log's rules read about `channel`'s chosen
    /// chain, from the tables.
    pub(crate) fn owner_facts<'a>(&'a self, channel: &'a str) -> ChannelFacts<'a> {
        ChannelFacts { store: self, channel }
    }

    /// Records what an owner op changed in `channel`'s owner log, as rows
    /// made by `origin`, an op of `epoch`.
    pub(crate) fn apply_owner_effects(
        &self,
        channel: &str,
        effects: &[OwnerEffect],
        origin: Origin<'_>,
        epoch: u64,
    ) -> Result<()> {
        for effect in effects {
            match effect {
                OwnerEffect::Position(position) => self.record_position(channel, *position, origin, epoch)?,
                OwnerEffect::OwnerFrom {
                    from_position,
                    owner,
                    managing,
                    devices,
                } => {
                    let holder = Holder { owner, managing };
                    self.set_owner_from(channel, *from_position, holder, origin, epoch)?;
                    self.record_owner_cuts(channel, *from_position, OwnerCut::Start, devices, origin)?;
                }
                OwnerEffect::OwnerUntil {
                    from_position,
                    devices,
                } => {
                    let ending = self.ownership_before(channel, *from_position)?;
                    self.record_owner_cuts(channel, ending, OwnerCut::End, devices, origin)?;
                }
                OwnerEffect::Generation {
                    generation,
                    commitment,
                } => {
                    self.record_generation(channel, *generation, commitment, origin)?;
                }
                OwnerEffect::Add {
                    member,
                    membership,
                    siblings,
                } => {
                    self.record_add(channel, member, *membership, origin, epoch)?;
                    self.record_add_cuts(channel, member, siblings, origin)?;
                }
                OwnerEffect::Removal {
                    member,
                    at_seq,
                    before_generation,
                    siblings,
                } => {
                    let closure = Closure {
                        at_seq: *at_seq,
                        before_generation: *before_generation,
                        ending: Ending::RemovedByOwner,
                    };
                    self.record_closure(channel, member, closure, origin, epoch)?;
                    self.record_closure_cuts(channel, siblings, origin)?;
                }
            }
        }
        Ok(())
    }

    /// Empties what private ops produce.
    pub(super) fn clear_private_state(&self) -> Result<()> {
        for table in PRIVATE_STATE_TABLES {
            self.db.execute(&format!("DELETE FROM {table}"), [])?;
        }
        Ok(())
    }
}

/// Who owns a channel, and which of their devices manages it.
#[derive(Clone, Copy)]
pub(crate) struct Holder<'a> {
    pub owner: &'a PublicKey,
    pub managing: &'a PublicKey,
}

/// One channel's owner log, as its tables hold it.
pub(crate) struct ChannelFacts<'a> {
    store: &'a Store,
    channel: &'a str,
}

impl OwnerFacts for ChannelFacts<'_> {
    fn next_position(&self) -> Result<u64> {
        self.store.next_position(self.channel)
    }

    fn owner_at(&self, position: u64) -> Result<Option<PublicKey>> {
        self.store.owner_at(self.channel, position)
    }

    fn managing_at(&self, position: u64) -> Result<Option<PublicKey>> {
        self.store.managing_at(self.channel, position)
    }

    fn latest_generation(&self) -> Result<u64> {
        self.store.latest_generation(self.channel)
    }

    #[cfg(test)]
    fn generation_position(&self, generation: u64) -> Result<Option<u64>> {
        self.store.generation_position(self.channel, generation)
    }

    fn members_in_order(&self) -> Result<Vec<PublicKey>> {
        self.store.members_in_owner_order(self.channel)
    }

    fn is_announced(&self, commitment: &Commitment) -> Result<bool> {
        Ok(self
            .store
            .announced_generation(self.channel, commitment)?
            .is_some())
    }

    #[cfg(test)]
    fn position_origin(&self, position: u64) -> Result<Option<(PublicKey, u64)>> {
        self.store.position_origin(self.channel, position)
    }

    fn owner_membership(&self, member: &PublicKey) -> Result<Option<Membership>> {
        self.store.owner_membership(self.channel, member)
    }
}
