//! A private channel's owner ops as a tree. Each owner op builds on one
//! before it: an [`PrivateOp::Owner`] op names it, and a numbered op builds
//! on the chosen op just before its position. The chain everyone uses is
//! the longest branch of ops that count, with ties going to the higher
//! lamport clock and then the higher device key.
//!
//! Every op that counts on its own branch is kept in `private_owner_ops`,
//! losers too, and only a device's earliest op under one parent is kept, so
//! the chain never depends on the order ops arrive in. The tables hold the
//! chosen chain; when a better branch arrives, the views owe a rebuild,
//! done once per sync pass.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use tracing::warn;

use super::{
    apply::Settled,
    crypto::commitment,
    ids::PrivateKind,
    ops::{OpRef, PrivateBody, PrivateOp},
    owner_log::{OwnerFacts, OwnerLog, Verdict, Writing, judge_creation, judge_owner_change, owner_effects},
};
use crate::{
    ops::{Op, VerifiedOp},
    storage::{Applied, ApplyContext, Origin, Store, StoredKey, TryKept},
    views::Change,
};

/// An owner op in the tree: what it builds on, and its clock for ties.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TreeNode {
    pub op: OpRef,
    pub parent: Option<OpRef>,
    pub lamport: u64,
}

/// The chosen chain, from the creation on: at each op, the child with the
/// longest branch below it, then the higher lamport clock, then the higher
/// device key. Ops that don't hang from the creation are left out.
pub(crate) fn choose_chain(nodes: &[TreeNode]) -> Result<Vec<OpRef>> {
    let mut children: HashMap<Option<OpRef>, Vec<usize>> = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        children.entry(node.parent).or_default().push(index);
    }
    // Heights by an explicit stack, so a long chain can't overflow the
    // thread's stack. Each node is pushed at most twice unless the tree
    // loops, which recording can't make.
    let mut height = vec![0_u64; nodes.len()];
    let mut stack: Vec<(usize, bool)> = children
        .get(&None)
        .map(|roots| roots.iter().map(|root| (*root, false)).collect())
        .unwrap_or_default();
    let mut steps_left = 2 * nodes.len();
    while let Some((index, is_expanded)) = stack.pop() {
        let Some(left) = steps_left.checked_sub(1) else {
            bail!("a private channel's owner tree loops");
        };
        steps_left = left;
        let below = children.get(&Some(nodes[index].op));
        if is_expanded {
            let tallest = below.map_or(0, |kids| kids.iter().map(|kid| height[*kid]).max().unwrap_or(0));
            height[index] = tallest + 1;
        } else {
            stack.push((index, true));
            stack.extend(below.into_iter().flatten().map(|kid| (*kid, false)));
        }
    }
    let best = |candidates: Option<&Vec<usize>>| {
        candidates.and_then(|candidates| {
            candidates.iter().copied().max_by_key(|index| {
                (
                    height[*index],
                    nodes[*index].lamport,
                    *nodes[*index].op.device.as_bytes(),
                )
            })
        })
    };
    let mut chain = Vec::new();
    let mut next = best(children.get(&None));
    while let Some(index) = next {
        chain.push(nodes[index].op);
        next = best(children.get(&Some(nodes[index].op)));
    }
    Ok(chain)
}

/// `op` as the numbered owner op it is at `position`.
fn numbered(op: &PrivateOp, position: u64) -> PrivateOp {
    match op {
        PrivateOp::Owner { change, .. } => change.at(position),
        other => other.clone(),
    }
}

/// Where an owner op goes in the tree, once that can be told.
enum Placement {
    Wait,
    Void(&'static str),
    Under(Option<OpRef>),
}

/// The facts of the branch an op builds on: the tables' when it builds on
/// the end of the chosen chain, else replayed from the tree.
enum Branch<'a> {
    Tables(crate::storage::ChannelFacts<'a>),
    Replayed(OwnerLog),
}

impl Store {
    /// Keeps an opened owner op in its channel's tree if it counts on its
    /// own branch, then brings the tables to the chosen chain.
    pub(super) fn settle_owner_op(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
        context: ApplyContext<'_>,
    ) -> Result<Settled> {
        let channel = body.channel.as_str();
        let op = OpRef {
            device: verified.author,
            seq: verified.seq,
        };
        if self.owner_try(channel, &op)?.is_some() {
            // A rebuild replaying a kept op: the channel's first one brings
            // the tables to the chosen chain, so the rest have nothing to do.
            self.delete_waiting_sealed(&verified.author, verified.seq)?;
            if self.next_position(channel)? > 1 {
                return Ok(Settled::Applied(Applied::default()));
            }
            return Ok(Settled::Applied(self.follow_chosen_chain(channel, verified)?));
        }
        let verdict = match self.place_owner_op(verified, body, context)? {
            Placement::Wait => return Ok(Settled::Waiting),
            Placement::Void(reason) => Verdict::Void(reason),
            Placement::Under(None) => {
                let writing = Writing {
                    author: &verified.author,
                    generation: key.generation,
                };
                judge_creation(
                    &OwnerLog::default(),
                    channel,
                    writing,
                    &body.op,
                    &commitment(&key.key),
                )?
            }
            Placement::Under(Some(parent)) => match self.branch_facts(channel, &parent)? {
                Some(Branch::Tables(facts)) => self.judge_on_branch(&facts, verified, body, key)?,
                Some(Branch::Replayed(log)) => self.judge_on_branch(&log, verified, body, key)?,
                None => Verdict::Void("builds on an op that doesn't reach the creation"),
            },
        };
        let parent = match (verdict, &body.op) {
            (Verdict::Apply, PrivateOp::Create { .. }) => None,
            (Verdict::Apply, _) => Some(self.parent_of(body)?),
            (Verdict::Wait, _) => return Ok(Settled::Waiting),
            (Verdict::Void(reason), _) => return self.void_owner_op(verified, reason),
            (Verdict::InOwnerTree, _) => bail!("an owner op judged as needing the tree again"),
        };
        match self.record_owner_try(channel, verified, body, parent)? {
            TryKept::NotEarliest => {
                return self.void_owner_op(verified, "a later op of a device under the same parent");
            }
            // What built on the op it replaced must be placed again.
            TryKept::InPlaceOfALaterOne => self.owe_view_rebuild()?,
            TryKept::Kept => {}
        }
        self.delete_waiting_sealed(&verified.author, verified.seq)?;
        if self.extends_the_chain(channel, parent)? {
            let next = self.next_position(channel)?;
            return Ok(Settled::Applied(
                self.apply_chain_op(channel, &op, next, verified)?,
            ));
        }
        Ok(Settled::Applied(self.follow_chosen_chain(channel, verified)?))
    }

    fn void_owner_op(&self, verified: &VerifiedOp, reason: &str) -> Result<Settled> {
        warn!("skipping a private owner op: {reason}");
        self.delete_waiting_sealed(&verified.author, verified.seq)?;
        Ok(Settled::Void)
    }

    /// Where an owner op goes: a creation at the root, an op naming its
    /// parent under it once that is in the tree, and a numbered op under the
    /// chosen op before its position, while the chain has only numbered ops.
    fn place_owner_op(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        context: ApplyContext<'_>,
    ) -> Result<Placement> {
        let channel = body.channel.as_str();
        if let PrivateOp::Create { .. } = &body.op {
            return Ok(Placement::Under(None));
        }
        if let PrivateOp::Owner { after, .. } = &body.op {
            return Ok(if self.owner_try(channel, after)?.is_some() {
                Placement::Under(Some(*after))
            } else if self.may_join_owner_tree(channel, after)? {
                Placement::Wait
            } else {
                Placement::Void("builds on an op that isn't in the owner tree")
            });
        }
        let position = body
            .op
            .position()
            .context("a numbered owner op without a position")?;
        if position <= 1 {
            return Ok(Placement::Void("a position already taken"));
        }
        // Numbered ops are placed by the tables, which are behind the tree
        // while a rebuild is owed.
        if self.has_view_rebuild_pending()? {
            return Ok(Placement::Wait);
        }
        let next = self.next_position(channel)?;
        if position > next {
            return Ok(Placement::Wait);
        }
        if matches!(body.op, PrivateOp::Succeed { .. }) && position < next {
            return Ok(Placement::Void("a position already taken"));
        }
        if self.chain_names_parents_before(channel, position)? {
            return Ok(Placement::Void(
                "a numbered owner op after one that names its parent",
            ));
        }
        if let PrivateOp::Succeed { .. } = body.op {
            match self.judge_succession(channel, position, &verified.author, verified.epoch, context)? {
                Verdict::Apply => {}
                Verdict::Wait => return Ok(Placement::Wait),
                Verdict::Void(reason) => return Ok(Placement::Void(reason)),
                Verdict::InOwnerTree => bail!("a claim judged as needing the tree"),
            }
        }
        Ok(Placement::Under(Some(self.chosen_at(channel, position - 1)?)))
    }

    /// The op an owner op builds on, now that it's placed.
    fn parent_of(&self, body: &PrivateBody) -> Result<OpRef> {
        match &body.op {
            PrivateOp::Owner { after, .. } => Ok(*after),
            op => {
                let position = op.position().context("a numbered owner op without a position")?;
                let before = position
                    .checked_sub(1)
                    .context("a numbered owner op at position 0")?;
                self.chosen_at(&body.channel, before)
            }
        }
    }

    fn chosen_at(&self, channel: &str, position: u64) -> Result<OpRef> {
        let (device, seq) = self
            .position_origin(channel, position)?
            .context("a position of the chosen chain without its op")?;
        Ok(OpRef { device, seq })
    }

    /// Whether an op that isn't in `channel`'s owner tree may still join
    /// it: it hasn't arrived yet, or it waits for a key and may be one of
    /// that channel's.
    fn may_join_owner_tree(&self, channel: &str, op: &OpRef) -> Result<bool> {
        Ok(op.seq > self.last_seq(&op.device)? || self.may_be_waiting_in(channel, op)?)
    }

    /// The facts of the branch ending at `parent`, or `None` if it doesn't
    /// reach the creation.
    fn branch_facts<'a>(&'a self, channel: &'a str, parent: &OpRef) -> Result<Option<Branch<'a>>> {
        let next = self.next_position(channel)?;
        let is_chain_end = next > 1 && self.chosen_at(channel, next - 1)? == *parent;
        if is_chain_end && !self.has_view_rebuild_pending()? {
            return Ok(Some(Branch::Tables(self.owner_facts(channel))));
        }
        let limit = self.owner_try_count(channel)?;
        let mut path = Vec::new();
        let mut at = Some(*parent);
        while let Some(op) = at {
            let Some(stored) = self.owner_try(channel, &op)? else {
                return Ok(None);
            };
            // Kept ops of one channel can't loop; if they ever did, the op
            // building on them is void rather than a failure.
            if path.len() >= limit {
                return Ok(None);
            }
            at = stored.parent;
            path.push((op, stored));
        }
        let mut log = OwnerLog::default();
        for (position, (op, stored)) in (1..).zip(path.into_iter().rev()) {
            let numbered = numbered(&stored.body.op, position);
            let effects = owner_effects(&log, op.device, op.seq, &numbered, |member| {
                self.is_linked_device_at(member, stored.epoch)
            })?;
            log.apply(&op.device, op.seq, &effects);
        }
        Ok(Some(Branch::Replayed(log)))
    }

    /// The verdict on an owner op at the end of its branch, given that
    /// branch's facts. A claim was judged when placed.
    fn judge_on_branch(
        &self,
        facts: &impl OwnerFacts,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
    ) -> Result<Verdict> {
        let op = numbered(&body.op, facts.next_position()?);
        if let PrivateOp::Create { .. } = op {
            return Ok(Verdict::Void("the channel was already started"));
        }
        if facts.generation_commitment(key.generation)? != Some(commitment(&key.key)) {
            return Ok(Verdict::Void("sealed with a key its branch didn't announce"));
        }
        if let PrivateOp::Succeed { .. } = op {
            return Ok(Verdict::Apply);
        }
        let writing = Writing {
            author: &verified.author,
            generation: key.generation,
        };
        judge_owner_change(facts, &body.channel, writing, &op, |member| {
            self.is_linked_device_at(member, verified.epoch)
        })
    }

    /// Whether an op just kept under `parent` is the chosen chain's next op
    /// without choosing again: it builds on the chain's end, which had no
    /// other kept op under it (or the chain would be longer).
    fn extends_the_chain(&self, channel: &str, parent: Option<OpRef>) -> Result<bool> {
        if self.has_view_rebuild_pending()? {
            return Ok(false);
        }
        let next = self.next_position(channel)?;
        Ok(match parent {
            None => next == 1,
            Some(parent) => next > 1 && self.chosen_at(channel, next - 1)? == parent,
        })
    }

    /// Brings the tables to the chosen chain: the new ops at its end apply;
    /// a chain that no longer starts with what the tables hold owes the
    /// views a rebuild. `settling` is the op being settled, which may not
    /// be in the log yet.
    pub(super) fn follow_chosen_chain(&self, channel: &str, settling: &VerifiedOp) -> Result<Applied> {
        let chosen = choose_chain(&self.owner_tree(channel)?)?;
        let held = self.next_position(channel)? - 1;
        let held_len = usize::try_from(held)?;
        // The tables hold one path from the creation, so they hold a prefix
        // of the chosen chain exactly when its op at their end is theirs.
        let is_prefix = match held_len.checked_sub(1) {
            None => true,
            Some(last) => chosen.get(last) == Some(&self.chosen_at(channel, held)?),
        };
        if !is_prefix {
            self.owe_view_rebuild()?;
            return Ok(Applied::default());
        }
        let mut applied = Applied::default();
        for (position, op) in (held + 1..).zip(&chosen[held_len..]) {
            applied.extend(self.apply_chain_op(channel, op, position, settling)?);
        }
        Ok(applied)
    }

    /// Applies the chosen op at `position` to the tables.
    fn apply_chain_op(
        &self,
        channel: &str,
        op: &OpRef,
        position: u64,
        settling: &VerifiedOp,
    ) -> Result<Applied> {
        let Some(stored) = self.owner_try(channel, op)? else {
            // Chosen from the kept ops a moment ago; if it's gone, start over.
            self.owe_view_rebuild()?;
            return Ok(Applied::default());
        };
        let verified = match (settling.author, settling.seq) == (op.device, op.seq) {
            true => settling.clone(),
            false => self.stored_op(&op.device, op.seq)?,
        };
        let numbered = numbered(&stored.body.op, position);
        let origin = Origin {
            author: &op.device,
            seq: op.seq,
        };
        let mut applied = Applied::default();
        if let PrivateOp::Create { .. } = &numbered {
            self.record_private_channel(channel, PrivateKind::Channel, origin)?;
        }
        let effects = owner_effects(
            &self.owner_facts(channel),
            op.device,
            op.seq,
            &numbered,
            |member| self.is_linked_device_at(member, verified.epoch),
        )?;
        self.apply_owner_effects(channel, &effects, origin)?;
        match &numbered {
            PrivateOp::Create { name, .. } => {
                self.show_channel(channel, name, &verified)?;
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Add { .. } | PrivateOp::HandOver { .. } | PrivateOp::Succeed { .. } => {
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Remove { member, .. } => {
                for effect in &effects {
                    if let super::owner_log::OwnerEffect::Removal { at_seq, .. } = effect {
                        applied.needs_rebuild = self.has_applied_after(channel, member, *at_seq)?;
                    }
                }
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Rotate { .. } => {}
            PrivateOp::OwnerDelete { id, .. } => {
                applied.extend(self.apply_content(&verified, Op::Delete { id: id.clone() })?);
            }
            PrivateOp::Leave | PrivateOp::Content(_) | PrivateOp::Joined | PrivateOp::Owner { .. } => {
                bail!("not a numbered owner op")
            }
        }
        self.record_private_applied(channel, &op.device, op.seq, stored.body.generation)?;
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    /// Makes nodes by name: each is `(name, parent, lamport)`, with the
    /// device key standing for the name.
    struct Tree {
        devices: HashMap<&'static str, iroh::PublicKey>,
        nodes: Vec<TreeNode>,
    }

    impl Tree {
        fn new(names: &[&'static str]) -> Self {
            let mut keys: Vec<iroh::PublicKey> =
                names.iter().map(|_| SecretKey::generate().public()).collect();
            keys.sort_by_key(|key| *key.as_bytes());
            Tree {
                devices: names.iter().copied().zip(keys).collect(),
                nodes: Vec::new(),
            }
        }

        fn op(&self, name: &str) -> OpRef {
            OpRef {
                device: self.devices[name],
                seq: 1,
            }
        }

        fn with(mut self, name: &str, parent: Option<&str>, lamport: u64) -> Self {
            let node = TreeNode {
                op: self.op(name),
                parent: parent.map(|parent| self.op(parent)),
                lamport,
            };
            self.nodes.push(node);
            self
        }

        fn chosen(&self) -> Vec<OpRef> {
            choose_chain(&self.nodes).unwrap()
        }

        fn ops(&self, names: &[&str]) -> Vec<OpRef> {
            names.iter().map(|name| self.op(name)).collect()
        }
    }

    #[test]
    fn the_longest_branch_wins_whatever_its_clocks() {
        let tree = Tree::new(&["root", "short", "long1", "long2"])
            .with("root", None, 1)
            .with("short", Some("root"), 99)
            .with("long1", Some("root"), 2)
            .with("long2", Some("long1"), 3);

        assert_eq!(tree.chosen(), tree.ops(&["root", "long1", "long2"]));
    }

    #[test]
    fn equal_branches_go_to_the_higher_clock_of_the_child_at_the_fork() {
        // "late" gets the lower device key, so only its clock can win.
        let tree = Tree::new(&["root", "late", "late_child", "early", "early_child"])
            .with("root", None, 1)
            .with("early", Some("root"), 5)
            .with("early_child", Some("early"), 50)
            .with("late", Some("root"), 6)
            .with("late_child", Some("late"), 7);

        assert_eq!(tree.chosen(), tree.ops(&["root", "late", "late_child"]));
    }

    #[test]
    fn equal_branches_and_clocks_go_to_the_higher_device_key() {
        // `Tree::new` hands out keys in ascending order, so "b" is higher.
        let tree = Tree::new(&["root", "a", "b"])
            .with("root", None, 1)
            .with("a", Some("root"), 5)
            .with("b", Some("root"), 5);

        assert_eq!(tree.chosen(), tree.ops(&["root", "b"]));
    }

    #[test]
    fn ops_that_dont_hang_from_the_creation_are_left_out() {
        let tree = Tree::new(&["root", "child", "missing", "orphan", "under_orphan"])
            .with("root", None, 1)
            .with("child", Some("root"), 2)
            .with("orphan", Some("missing"), 3)
            .with("under_orphan", Some("orphan"), 4);

        assert_eq!(tree.chosen(), tree.ops(&["root", "child"]));
    }

    #[test]
    fn a_long_chain_is_chosen_without_running_out_of_stack() {
        let mut nodes = Vec::new();
        let device = SecretKey::generate().public();
        for seq in 1..=50_000 {
            nodes.push(TreeNode {
                op: OpRef { device, seq },
                parent: (seq > 1).then(|| OpRef { device, seq: seq - 1 }),
                lamport: seq,
            });
        }

        assert_eq!(choose_chain(&nodes).unwrap().len(), 50_000);
    }
}
