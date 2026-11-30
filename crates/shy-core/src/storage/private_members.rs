//! Who belongs to a private channel when. An add starts a member's time
//! after one of their ops, from a key generation; a removal (by the owner) or
//! a leave (by the member) ends it after one of their ops, for times that
//! started before the key generation it makes.

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{Origin, Store, device_cuts::AddsUpTo, private::read_key};

/// A member's time in a channel: their ops after `after_seq`, sealed with key
/// `from_generation` or newer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Membership {
    pub after_seq: u64,
    pub from_generation: u64,
}

/// Where an owner's removal or a member's leave ends their times: after
/// their key device's op `at_seq`, for times that started before key
/// generation `before_generation`.
#[derive(Clone, Copy)]
pub struct Closure {
    pub at_seq: u64,
    pub before_generation: u64,
    pub ending: Ending,
}

/// How a member's time ended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    RemovedByOwner,
    Left,
}

/// Times not ended by any closure of the given kinds (`?2` is 1 to count
/// leaves too, 0 for owner removals only).
const OPEN_ADD: &str = "NOT EXISTS (SELECT 1 FROM private_closures c
    WHERE c.channel = a.channel AND c.member = a.member AND (c.is_leave = 0 OR ?2 = 1)
      AND a.from_generation < c.before_generation AND c.at_seq >= a.after_seq)";

impl Store {
    /// Records an add made by `origin`, an op of `epoch`.
    pub(crate) fn record_add(
        &self,
        channel: &str,
        member: &PublicKey,
        membership: Membership,
        origin: Origin<'_>,
        epoch: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO private_adds (channel, member, after_seq, from_generation, origin_author, origin_seq, epoch)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                channel,
                member.as_bytes(),
                membership.after_seq,
                membership.from_generation,
                origin.author.as_bytes(),
                origin.seq,
                epoch
            ],
        )?;
        Ok(())
    }

    /// Ends `member`'s times in `channel` that started before key generation
    /// `before_generation`, after their op `at_seq`. A later add starts from
    /// a newer generation, so it isn't ended too.
    pub(crate) fn record_closure(
        &self,
        channel: &str,
        member: &PublicKey,
        closure: Closure,
        origin: Origin<'_>,
        epoch: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO private_closures
                 (channel, member, at_seq, before_generation, is_leave, origin_author, origin_seq, epoch)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                channel,
                member.as_bytes(),
                closure.at_seq,
                closure.before_generation,
                closure.ending == Ending::Left,
                origin.author.as_bytes(),
                origin.seq,
                epoch
            ],
        )?;
        Ok(())
    }

    /// The member's most recent add, if the owner hasn't removed them since.
    /// Leaves don't count here: only owner ops decide this, so every device
    /// agrees on it at each position of the channel's owner log.
    pub fn owner_membership(&self, channel: &str, member: &PublicKey) -> Result<Option<Membership>> {
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT a.after_seq, a.from_generation FROM private_adds a
                     WHERE a.channel = ?1 AND a.member = ?3 AND {OPEN_ADD}
                     ORDER BY a.from_generation DESC, a.after_seq DESC LIMIT 1"
                ),
                params![channel, 0, member.as_bytes()],
                |row| {
                    Ok(Membership {
                        after_seq: row.get(0)?,
                        from_generation: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// Whether our read position in `channel` is at a message sealed with a
    /// key from `member`'s latest add on. Every removal starts a new key, so
    /// a position left from before a re-add never counts.
    pub fn has_read_since_added(&self, channel: &str, member: &PublicKey) -> Result<bool> {
        let Some(membership) = self.owner_membership(channel, member)? else {
            return Ok(false);
        };
        self.exists(
            "SELECT 1 FROM read_markers r
             JOIN messages m ON m.channel = r.channel AND m.lamport = r.lamport AND m.author = r.author
             JOIN private_applied p ON p.channel = m.channel AND p.author = m.author AND p.seq = m.seq
             WHERE r.channel = ? AND p.generation >= ?",
            params![channel, membership.from_generation],
        )
    }

    /// Whether `member`'s op `seq`, sealed with key `generation`, falls in a
    /// time they belonged: added before it, from that generation or earlier,
    /// and not removed (or gone) between.
    pub fn is_covered(&self, channel: &str, member: &PublicKey, seq: u64, generation: u64) -> Result<bool> {
        let person = self.person_of(member)?;
        if person != *member {
            return self.is_sibling_covered(channel, &person, member, seq, AddsUpTo::Generation(generation));
        }
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM private_adds a
                 WHERE a.channel = ?1 AND a.member = ?2 AND a.after_seq < ?3 AND a.from_generation <= ?4
                   AND NOT EXISTS (SELECT 1 FROM private_closures c
                       WHERE c.channel = a.channel AND c.member = a.member
                         AND a.from_generation < c.before_generation
                         AND c.at_seq >= a.after_seq AND c.at_seq < ?3)",
                params![channel, member.as_bytes(), seq, generation],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether `member`'s op `seq` falls in a time they belonged that an owner
    /// op at chain position `position` or before started.
    pub fn is_covered_by_an_add_up_to(
        &self,
        channel: &str,
        member: &PublicKey,
        seq: u64,
        position: u64,
    ) -> Result<bool> {
        let person = self.person_of(member)?;
        if person != *member {
            return self.is_sibling_covered(channel, &person, member, seq, AddsUpTo::Position(position));
        }
        self.exists(
            "SELECT 1 FROM private_adds a
                 JOIN private_positions p
                     ON p.channel = a.channel AND p.origin_author = a.origin_author AND p.origin_seq = a.origin_seq
             WHERE a.channel = ?1 AND a.member = ?2 AND a.after_seq < ?3 AND p.position <= ?4
               AND NOT EXISTS (SELECT 1 FROM private_closures c
                   WHERE c.channel = a.channel AND c.member = a.member
                     AND a.from_generation < c.before_generation
                     AND c.at_seq >= a.after_seq AND c.at_seq < ?3)",
            params![channel, member.as_bytes(), seq, position],
        )
    }

    /// Members whose time hasn't ended, earliest added first. With
    /// `Ending::RemovedByOwner`, those who left but weren't removed count too.
    pub fn private_members(&self, channel: &str, counting: Ending) -> Result<Vec<PublicKey>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT a.member FROM private_adds a WHERE a.channel = ?1 AND {OPEN_ADD}
             GROUP BY a.member ORDER BY MIN(a.rowid)"
        ))?;
        let members = statement
            .query_map(params![channel, counting == Ending::Left], |row| {
                read_key(row.get(0)?)
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(members)
    }

    /// Members the owner hasn't removed, in the order every device agrees
    /// on: by the position of the owner op that added them, then by key.
    /// Leaves don't count, as devices learn of them at different times.
    pub fn members_in_owner_order(&self, channel: &str) -> Result<Vec<PublicKey>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT a.member FROM private_adds a JOIN private_positions p
                 ON p.channel = a.channel AND p.origin_author = a.origin_author AND p.origin_seq = a.origin_seq
             WHERE a.channel = ?1 AND {OPEN_ADD}
             GROUP BY a.member ORDER BY MIN(p.position), a.member"
        ))?;
        let members = statement
            .query_map(params![channel, false], |row| read_key(row.get(0)?))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(members)
    }
}
