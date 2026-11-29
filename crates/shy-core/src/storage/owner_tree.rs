//! Every owner op that counted on its own branch, losers too, with what it
//! builds on (see `private/owner_tree.rs`). Kept across rebuilds while its
//! op, and the op it builds on, are: whether an op counts on its branch
//! never changes. A numbered op builds on whatever was chosen before its
//! position, so once that is gone it is placed again.

use anyhow::{Context, Result};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::Store;
use crate::{
    ops::VerifiedOp,
    private::{
        ops::{OpRef, PrivateBody},
        owner_tree::TreeNode,
    },
};

/// What keeping an owner op did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TryKept {
    Kept,
    /// Kept in place of a later op of the same device under the same parent.
    InPlaceOfALaterOne,
    /// Not kept: the device has an earlier op under the same parent.
    NotEarliest,
}

/// A kept owner op.
pub(crate) struct OwnerTry {
    pub parent: Option<OpRef>,
    pub epoch: u64,
    pub body: PrivateBody,
    /// Its branch had put this device's person out by then.
    pub excludes_me: bool,
}

/// A kept owner op's row: the op it builds on, its epoch, its body and
/// whether it excludes this device's person.
type TryRow = (Option<Vec<u8>>, Option<u64>, u64, Vec<u8>, bool);
/// A tree node's row: its op, the op it builds on, its lamport clock, its
/// body, whether its branch had put this device's person out, its epoch and
/// the epoch its device was linked in.
type NodeRow = (
    Vec<u8>,
    u64,
    Option<Vec<u8>>,
    Option<u64>,
    u64,
    Vec<u8>,
    bool,
    u64,
    u64,
    Option<Vec<u8>>,
);

fn op_ref(device: Option<Vec<u8>>, seq: Option<u64>) -> Result<Option<OpRef>> {
    let (Some(device), Some(seq)) = (device, seq) else {
        return Ok(None);
    };
    let device: [u8; 32] = device
        .try_into()
        .ok()
        .context("a stored device key of the wrong length")?;
    Ok(Some(OpRef {
        device: PublicKey::from_bytes(&device)?,
        seq,
    }))
}

impl Store {
    /// A kept owner op of `channel`; one of another channel isn't its.
    pub(crate) fn owner_try(&self, channel: &str, op: &OpRef) -> Result<Option<OwnerTry>> {
        let row: Option<TryRow> = self
            .db
            .query_row(
                "SELECT parent_author, parent_seq, epoch, body, excludes_me
                 FROM private_owner_ops WHERE channel = ? AND author = ? AND seq = ?",
                params![channel, op.device.as_bytes(), op.seq],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        let Some((parent_author, parent_seq, epoch, body, excludes_me)) = row else {
            return Ok(None);
        };
        Ok(Some(OwnerTry {
            parent: op_ref(parent_author, parent_seq)?,
            epoch,
            body: postcard::from_bytes(&body).context("a kept owner op that doesn't decode")?,
            excludes_me,
        }))
    }

    /// Keeps an owner op that counts on its branch, unless the same device
    /// has an earlier op under the same parent: only that one counts, and a
    /// later one it replaces.
    pub(crate) fn record_owner_try(
        &self,
        channel: &str,
        verified: &VerifiedOp,
        body: &PrivateBody,
        parent: Option<OpRef>,
        excludes_me: bool,
        replaces: Option<PublicKey>,
    ) -> Result<TryKept> {
        let parent_author = parent.map(|parent| parent.device.as_bytes().to_vec());
        let parent_seq = parent.map(|parent| parent.seq);
        let sibling: Option<u64> = self
            .db
            .query_row(
                "SELECT seq FROM private_owner_ops
                 WHERE channel = ? AND author = ? AND parent_author IS ? AND parent_seq IS ?",
                params![channel, verified.author.as_bytes(), parent_author, parent_seq],
                |row| row.get(0),
            )
            .optional()?;
        let kept = match sibling {
            Some(sibling) if sibling < verified.seq => return Ok(TryKept::NotEarliest),
            Some(sibling) => {
                self.db.execute(
                    "DELETE FROM private_owner_ops WHERE author = ? AND seq = ?",
                    params![verified.author.as_bytes(), sibling],
                )?;
                // What built on it goes too, so every kept op still reaches
                // the creation; it's placed again in the rebuild this owes.
                self.forget_owner_tries_without_a_parent()?;
                self.last_branch.borrow_mut().take();
                TryKept::InPlaceOfALaterOne
            }
            None => TryKept::Kept,
        };
        self.db.execute(
            "INSERT INTO private_owner_ops
                 (channel, author, seq, parent_author, parent_seq, epoch, lamport, names_parent, body, excludes_me, replaces, announces)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                channel,
                verified.author.as_bytes(),
                verified.seq,
                parent_author,
                parent_seq,
                verified.epoch,
                verified.body.lamport,
                matches!(body.op, crate::private::ops::PrivateOp::Owner { .. }),
                postcard::to_stdvec(body)?,
                excludes_me,
                replaces.map(|person| person.as_bytes().to_vec()),
                body.op.announced_key().map(|(_, announced)| announced.to_vec()),
            ],
        )?;
        Ok(kept)
    }

    pub(crate) fn owner_tree(&self, channel: &str) -> Result<Vec<TreeNode>> {
        let mut statement = self.db.prepare(
            "SELECT o.author, o.seq, o.parent_author, o.parent_seq, o.lamport, o.body, o.excludes_me, o.epoch,
                    COALESCE(d.added_epoch, 0), o.replaces
             FROM private_owner_ops o LEFT JOIN devices d ON d.device = o.author
             WHERE o.channel = ?",
        )?;
        let rows: Vec<NodeRow> = statement
            .query_map(params![channel], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(
                |(
                    author,
                    seq,
                    parent_author,
                    parent_seq,
                    lamport,
                    body,
                    excludes_me,
                    epoch,
                    device_added_epoch,
                    replaces,
                )| {
                    let body: PrivateBody =
                        postcard::from_bytes(&body).context("a kept owner op that doesn't decode")?;
                    Ok(TreeNode {
                        op: op_ref(Some(author), Some(seq))?.context("a kept owner op without its own op")?,
                        parent: op_ref(parent_author, parent_seq)?,
                        lamport,
                        announces: body.op.announced_key(),
                        excludes_me,
                        epoch,
                        device_added_epoch,
                        changes_owner: body.op.changes_owner(),
                        replaces: op_ref(replaces, Some(0))?.map(|replaced| replaced.device),
                    })
                },
            )
            .collect()
    }

    /// The position `op` holds in `channel`'s chosen chain, if any.
    pub(crate) fn position_of(&self, channel: &str, op: &OpRef) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT position FROM private_positions WHERE channel = ? AND origin_author = ? AND origin_seq = ?",
                params![channel, op.device.as_bytes(), op.seq],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// How many kept owner ops build on `parent`.
    pub(crate) fn owner_children_count(&self, channel: &str, parent: &OpRef) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM private_owner_ops WHERE channel = ? AND parent_author = ? AND parent_seq = ?",
            params![channel, parent.device.as_bytes(), parent.seq],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count)?)
    }

    /// The kept owner ops of `channel` that announced `commitment`.
    pub(crate) fn kept_ops_announcing(
        &self,
        channel: &str,
        commitment: &[u8; 32],
    ) -> Result<Vec<(OpRef, PrivateBody)>> {
        self.kept_ops(
            "SELECT author, seq, body FROM private_owner_ops WHERE channel = ? AND announces = ?",
            params![channel, commitment.as_slice()],
        )
    }

    /// The kept owner ops of `channel` off its chosen chain.
    pub(crate) fn kept_ops_off_the_chain(&self, channel: &str) -> Result<Vec<(OpRef, PrivateBody)>> {
        self.kept_ops(
            "SELECT o.author, o.seq, o.body FROM private_owner_ops o
             WHERE o.channel = ?1 AND NOT EXISTS (
                 SELECT 1 FROM private_positions p
                 WHERE p.channel = ?1 AND p.origin_author = o.author AND p.origin_seq = o.seq)",
            params![channel],
        )
    }

    fn kept_ops(&self, query: &str, parameters: impl rusqlite::Params) -> Result<Vec<(OpRef, PrivateBody)>> {
        let mut statement = self.db.prepare(query)?;
        let rows: Vec<(Vec<u8>, u64, Vec<u8>)> = statement
            .query_map(parameters, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(author, seq, body)| {
                Ok((
                    op_ref(Some(author), Some(seq))?.context("a kept owner op without its own op")?,
                    postcard::from_bytes(&body).context("a kept owner op that doesn't decode")?,
                ))
            })
            .collect()
    }

    /// Whether a kept owner op of `channel` announced `commitment`.
    pub(crate) fn is_announced_by_a_kept_op(&self, channel: &str, commitment: &[u8; 32]) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM private_owner_ops WHERE channel = ? AND announces = ?",
            params![channel, commitment.as_slice()],
        )
    }

    /// Whether `channel` has a kept owner op, its creation first of all.
    pub(crate) fn has_kept_owner_ops(&self, channel: &str) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM private_owner_ops WHERE channel = ? LIMIT 1",
            params![channel],
        )
    }

    pub(crate) fn owner_try_count(&self, channel: &str) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM private_owner_ops WHERE channel = ?",
            params![channel],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count)?)
    }

    /// Whether an op before `position` on the chosen chain names its parent.
    /// After one does, numbered ops no longer count.
    pub(crate) fn chain_names_parents_before(&self, channel: &str, position: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM private_owner_ops o
                 JOIN private_positions p ON p.origin_author = o.author AND p.origin_seq = o.seq
             WHERE o.channel = ?1 AND o.names_parent AND p.channel = ?1 AND p.position < ?2",
            params![channel, position],
        )
    }

    /// Whether `op` waits to be opened and may still turn out to be one of
    /// `channel`'s: no key matched it yet, or one of that channel did.
    pub(crate) fn may_be_waiting_in(&self, channel: &str, op: &OpRef) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM sealed_pending WHERE author = ? AND seq = ? AND (channel IS NULL OR channel = ?)",
            params![op.device.as_bytes(), op.seq, channel],
        )
    }

    /// Forgets kept owner ops whose op left the log, like a removed
    /// member's past their cut, then those that build on an op no longer
    /// kept, so they are placed again as they replay. Each round forgets at
    /// least one, so it ends.
    pub(super) fn forget_owner_tries_out_of_the_log(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM private_owner_ops WHERE NOT EXISTS
                 (SELECT 1 FROM ops WHERE ops.author = private_owner_ops.author AND ops.seq = private_owner_ops.seq)",
            [],
        )?;
        self.last_branch.borrow_mut().take();
        self.forget_owner_tries_without_a_parent()
    }

    /// Forgets kept owner ops that build on an op no longer kept, and so on
    /// down. Each round forgets at least one, so it ends.
    fn forget_owner_tries_without_a_parent(&self) -> Result<()> {
        while self.db.execute(
            "DELETE FROM private_owner_ops WHERE parent_author IS NOT NULL AND NOT EXISTS
                 (SELECT 1 FROM private_owner_ops parent
                  WHERE parent.author = private_owner_ops.parent_author AND parent.seq = private_owner_ops.parent_seq)",
            [],
        )? > 0
        {}
        Ok(())
    }
}
