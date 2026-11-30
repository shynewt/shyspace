//! Where a person's other devices start and end their time in a private
//! channel, and where each of the owner's devices starts or ends its
//! ownership. A membership's own rows (`private_adds`,
//! `private_closures`) cover the person's key device; these cover the rest.

use anyhow::{Context, Result};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{Origin, Store, private::read_key};
use crate::private::ops::DeviceCut;

/// Which adds may cover an op: those from up to a key generation, or for an
/// op sealed with a key from a branch that lost, those made at or before a
/// position of the chosen chain.
#[derive(Clone, Copy)]
pub(crate) enum AddsUpTo {
    Generation(u64),
    Position(u64),
}

/// A membership start or end for one device, as an op listed it or as the
/// device's epochs decide.
enum Cut {
    /// Its ops after (for a start) or up to (for an end) this seq.
    At(u64),
    /// None of its ops: it was current but left out of the list.
    Nothing,
    /// The op has nothing to say about it: removed before the op, its frozen
    /// log already bounds it.
    Silent,
}

/// A person's add to a channel: the op that made it, the key generation it
/// starts from, and that op's epoch.
struct AddRow {
    origin: (PublicKey, u64),
    from_generation: u64,
    epoch: u64,
}

const ROW_WITHOUT_EPOCH: &str = "a private channel's row without its op's epoch";

/// Which side of an ownership a cut is on.
#[derive(Clone, Copy)]
pub(crate) enum OwnerCut {
    Start = 0,
    End = 1,
}

impl Store {
    pub(crate) fn record_add_cuts(
        &self,
        channel: &str,
        member: &PublicKey,
        siblings: &[DeviceCut],
        origin: Origin<'_>,
    ) -> Result<()> {
        for cut in siblings {
            self.db.execute(
                "INSERT OR IGNORE INTO private_add_cuts (channel, origin_author, origin_seq, member, device, seq)
                 VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    channel,
                    origin.author.as_bytes(),
                    origin.seq,
                    member.as_bytes(),
                    cut.device.as_bytes(),
                    cut.seq
                ],
            )?;
        }
        Ok(())
    }

    pub(crate) fn record_closure_cuts(
        &self,
        channel: &str,
        siblings: &[DeviceCut],
        origin: Origin<'_>,
    ) -> Result<()> {
        for cut in siblings {
            self.db.execute(
                "INSERT OR IGNORE INTO private_closure_cuts (channel, origin_author, origin_seq, device, seq)
                 VALUES (?, ?, ?, ?, ?)",
                params![
                    channel,
                    origin.author.as_bytes(),
                    origin.seq,
                    cut.device.as_bytes(),
                    cut.seq
                ],
            )?;
        }
        Ok(())
    }

    /// Records `devices`' cuts on the ownership that starts at
    /// `from_position`.
    pub(crate) fn record_owner_cuts(
        &self,
        channel: &str,
        from_position: u64,
        kind: OwnerCut,
        devices: &[DeviceCut],
        origin: Origin<'_>,
    ) -> Result<()> {
        for cut in devices {
            self.db.execute(
                "INSERT INTO private_owner_cuts (channel, from_position, device, kind, seq, origin_author, origin_seq)
                 VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (channel, from_position, device, kind) DO NOTHING",
                params![
                    channel,
                    from_position,
                    cut.device.as_bytes(),
                    kind as u8,
                    cut.seq,
                    origin.author.as_bytes(),
                    origin.seq
                ],
            )?;
        }
        Ok(())
    }

    /// The position the ownership in force just before `position` started at.
    pub(crate) fn ownership_before(&self, channel: &str, position: u64) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COALESCE(MAX(from_position), 0) FROM private_owners WHERE channel = ? AND from_position < ?",
            params![channel, position],
            |row| row.get(0),
        )?)
    }

    /// Whether `device`, one of `person`'s devices other than their key
    /// device, wrote its op `seq` in a time its person belonged to `channel`:
    /// after its start in an add, and not past its end in a removal or
    /// leave of that time.
    pub(crate) fn is_sibling_covered(
        &self,
        channel: &str,
        person: &PublicKey,
        device: &PublicKey,
        seq: u64,
        adds: AddsUpTo,
    ) -> Result<bool> {
        for add in self.adds_of(channel, person, adds)? {
            let start = match self.start_of(channel, person, device, &add)? {
                Cut::At(start) => start,
                Cut::Nothing | Cut::Silent => continue,
            };
            if seq <= start {
                continue;
            }
            if !self.is_ended_before(channel, person, device, seq, start, &add)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `person`'s adds to `channel` within `adds`.
    fn adds_of(&self, channel: &str, person: &PublicKey, adds: AddsUpTo) -> Result<Vec<AddRow>> {
        let (query, limit) = match adds {
            AddsUpTo::Generation(generation) => (
                "SELECT a.origin_author, a.origin_seq, a.from_generation, a.epoch FROM private_adds a
                 WHERE a.channel = ?1 AND a.member = ?2 AND a.from_generation <= ?3",
                generation,
            ),
            AddsUpTo::Position(position) => (
                "SELECT a.origin_author, a.origin_seq, a.from_generation, a.epoch FROM private_adds a
                     JOIN private_positions p
                         ON p.channel = a.channel AND p.origin_author = a.origin_author AND p.origin_seq = a.origin_seq
                 WHERE a.channel = ?1 AND a.member = ?2 AND p.position <= ?3",
                position,
            ),
        };
        let mut statement = self.db.prepare(query)?;
        let rows: Vec<(Vec<u8>, u64, u64, Option<u64>)> = statement
            .query_map(params![channel, person.as_bytes(), limit], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(author, seq, from_generation, epoch)| {
                Ok(AddRow {
                    origin: (read_key(author)?, seq),
                    from_generation,
                    epoch: epoch.context(ROW_WITHOUT_EPOCH)?,
                })
            })
            .collect()
    }

    /// Where `device`'s time starts in `add`, made for `person`.
    fn start_of(&self, channel: &str, person: &PublicKey, device: &PublicKey, add: &AddRow) -> Result<Cut> {
        let listed: Option<u64> = self
            .db
            .query_row(
                "SELECT seq FROM private_add_cuts
                 WHERE channel = ? AND origin_author = ? AND origin_seq = ? AND member = ? AND device = ?",
                params![
                    channel,
                    add.origin.0.as_bytes(),
                    add.origin.1,
                    person.as_bytes(),
                    device.as_bytes()
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match (listed, self.was_member_at(add.epoch, device)?) {
            (Some(seq), true) => Cut::At(seq),
            (None, true) => Cut::Nothing,
            // Linked after the add: all it writes comes after.
            (_, false) if self.device_added_epoch(device)? > add.epoch => Cut::At(0),
            (_, false) => Cut::Silent,
        })
    }

    /// Whether a removal or leave of the time `add` started (at `start` for
    /// `device`) ended it for `device` before its op `seq`.
    fn is_ended_before(
        &self,
        channel: &str,
        person: &PublicKey,
        device: &PublicKey,
        seq: u64,
        start: u64,
        add: &AddRow,
    ) -> Result<bool> {
        let mut statement = self.db.prepare(
            "SELECT c.is_leave, c.epoch, k.seq FROM private_closures c
                 LEFT JOIN private_closure_cuts k
                     ON k.origin_author = c.origin_author AND k.origin_seq = c.origin_seq AND k.device = ?3
             WHERE c.channel = ?1 AND c.member = ?2 AND c.before_generation > ?4",
        )?;
        let rows: Vec<(bool, Option<u64>, Option<u64>)> = statement
            .query_map(
                params![channel, person.as_bytes(), device.as_bytes(), add.from_generation],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        for (is_leave, epoch, listed) in rows {
            let epoch = epoch.context(ROW_WITHOUT_EPOCH)?;
            let end = match (listed, self.was_member_at(epoch, device)?) {
                // A removal ends the time even past what the owner had seen.
                (Some(listed), true) if !is_leave => Cut::At(listed.max(start)),
                (Some(listed), true) => Cut::At(listed),
                (None, true) => Cut::Nothing,
                // Linked after the end: nothing of it counts in that time.
                (_, false) if self.device_added_epoch(device)? > epoch => Cut::Nothing,
                (_, false) => Cut::Silent,
            };
            let is_ended = match end {
                Cut::At(end) => end >= start && seq > end,
                // The generations already tie this end to this time: a
                // later add starts from the key the removal made.
                Cut::Nothing => true,
                Cut::Silent => false,
            };
            if is_ended {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The epoch linked device `device` was linked in.
    fn device_added_epoch(&self, device: &PublicKey) -> Result<u64> {
        self.db
            .query_row(
                "SELECT added_epoch FROM devices WHERE device = ?",
                [device.as_bytes()],
                |row| row.get(0),
            )
            .optional()?
            .context("a linked device with no record of its link")
    }

    /// Whether `device` wrote its op `seq` while its person owned `channel`:
    /// after its start in an ownership of theirs, and not past its end when
    /// a later owner took over.
    pub(crate) fn owned_when(&self, channel: &str, device: &PublicKey, seq: u64) -> Result<bool> {
        let person = self.person_of(device)?;
        for (from_position, started) in self.ownerships_of(channel, &person)? {
            let start = match self.owner_cut(channel, from_position, device, OwnerCut::Start, started)? {
                Cut::At(start) => start,
                Cut::Nothing | Cut::Silent => continue,
            };
            if seq <= start {
                continue;
            }
            let Some(ended) = self.ownership_after(channel, from_position)? else {
                return Ok(true);
            };
            let is_ended = match self.owner_cut(channel, from_position, device, OwnerCut::End, ended)? {
                Cut::At(end) => seq > end,
                Cut::Nothing => true,
                Cut::Silent => false,
            };
            if !is_ended {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The ownerships `person` held in `channel`: where each started, and
    /// the epoch of the op that started it.
    fn ownerships_of(&self, channel: &str, person: &PublicKey) -> Result<Vec<(u64, u64)>> {
        let mut statement = self
            .db
            .prepare("SELECT from_position, epoch FROM private_owners WHERE channel = ? AND owner = ?")?;
        let rows: Vec<(u64, Option<u64>)> = statement
            .query_map(params![channel, person.as_bytes()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(from_position, epoch)| Ok((from_position, epoch.context(ROW_WITHOUT_EPOCH)?)))
            .collect()
    }

    /// The epoch of the op that started the ownership after the one at
    /// `from_position`, if one did.
    fn ownership_after(&self, channel: &str, from_position: u64) -> Result<Option<u64>> {
        let epoch: Option<Option<u64>> = self
            .db
            .query_row(
                "SELECT epoch FROM private_owners WHERE channel = ? AND from_position > ?
                 ORDER BY from_position LIMIT 1",
                params![channel, from_position],
                |row| row.get(0),
            )
            .optional()?;
        epoch.map(|epoch| epoch.context(ROW_WITHOUT_EPOCH)).transpose()
    }

    /// Where `device`'s ownership starts or ends in the ownership at
    /// `from_position`, by the cut an op of `epoch` listed or, if it listed
    /// none, by the device's epochs.
    fn owner_cut(
        &self,
        channel: &str,
        from_position: u64,
        device: &PublicKey,
        kind: OwnerCut,
        epoch: u64,
    ) -> Result<Cut> {
        let listed: Option<u64> = self
            .db
            .query_row(
                "SELECT seq FROM private_owner_cuts WHERE channel = ? AND from_position = ? AND device = ? AND kind = ?",
                params![channel, from_position, device.as_bytes(), kind as u8],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match (listed, self.was_member_at(epoch, device)?) {
            (Some(seq), true) => Cut::At(seq),
            (None, true) => Cut::Nothing,
            (_, false) if self.was_linked_after(device, epoch)? => match kind {
                // Linked after a start: all it writes comes after.
                OwnerCut::Start => Cut::At(0),
                OwnerCut::End => Cut::Nothing,
            },
            (_, false) => Cut::Silent,
        })
    }

    /// Whether `device` is a linked device, linked after `epoch`.
    fn was_linked_after(&self, device: &PublicKey, epoch: u64) -> Result<bool> {
        Ok(self.person_of(device)? != *device && self.device_added_epoch(device)? > epoch)
    }

    /// Whether `listed` names every device of `person` current in `epoch`.
    pub(crate) fn lists_every_device_of(
        &self,
        person: &PublicKey,
        listed: &[DeviceCut],
        epoch: u64,
    ) -> Result<bool> {
        for device in self.devices_of(person)? {
            if self.was_member_at(epoch, &device)? && !listed.iter().any(|cut| cut.device == device) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
