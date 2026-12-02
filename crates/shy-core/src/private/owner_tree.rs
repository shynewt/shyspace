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

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use iroh::PublicKey;
use tracing::warn;

use super::{
    apply::Settled,
    crypto::{Commitment, commitment},
    ids::{PrivateKind, private_kind},
    ops::{OpRef, OwnerChange, PrivateBody, PrivateOp},
    owner_log::{
        OwnerEffect, OwnerFacts, OwnerLog, Verdict, Writing, judge_creation, judge_owner_change,
        owner_effects,
    },
};
use crate::{
    ops::{Op, VerifiedOp},
    storage::{Applied, ApplyContext, Ending, Origin, Store, StoredKey, TryKept},
    views::Change,
};

/// An owner op in the tree: what it builds on, its clock for ties, the key
/// it announced, and whether its branch had put this device's person out
/// by then (so that key isn't one to wait for).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TreeNode {
    pub op: OpRef,
    pub parent: Option<OpRef>,
    pub lamport: u64,
    pub announces: Option<(u64, Commitment)>,
    pub excludes_me: bool,
    pub epoch: u64,
    /// The epoch its device was linked in; 0 for a person's first device.
    pub device_added_epoch: u64,
    /// A hand-over or a claim: a change of owner a later device can't skip.
    pub changes_owner: bool,
    /// For a claim, the person it replaces: the owner at its parent.
    pub replaces: Option<PublicKey>,
}

/// What judging an owner op on its branch found.
struct Judged {
    verdict: Verdict,
    excludes_me: bool,
    replaces: Option<PublicKey>,
}

impl TreeNode {
    fn lacks_key(&self, holds: &impl Fn(u64, &Commitment) -> bool) -> bool {
        self.announces
            .is_some_and(|(generation, commitment)| !self.excludes_me && !holds(generation, &commitment))
    }
}

/// The chosen chain, from the creation on: at each op, the child with the
/// longest branch below it, then the higher lamport clock, then the higher
/// device key. Ops that don't hang from the creation are left out.
///
/// A device can't start a branch at or before a hand-over or claim sealed
/// in an epoch before the device was linked (rule 4): such a node, and
/// everything under it, is left out.
///
/// Nothing is chosen that can't be read (`holds` says which keys this
/// device has): the chain stops after an op announcing a key it lacks, and
/// at a fork where any branch holds such an op, since that branch may be
/// longer than it can see. A key from a branch that had put this device's
/// person out isn't waited for.
pub(crate) fn choose_chain(
    nodes: &[TreeNode],
    holds: impl Fn(u64, &Commitment) -> bool,
) -> Result<Vec<OpRef>> {
    // Rule 8: a claim replacing someone counts only on the end of the chain
    // chosen without the claims that replace them, and what sits under
    // those. Claims replacing other people stay in.
    let mut replaced: Vec<PublicKey> = nodes.iter().filter_map(|node| node.replaces).collect();
    replaced.sort_unstable_by_key(|person| *person.as_bytes());
    replaced.dedup();
    let mut left_out = vec![false; nodes.len()];
    for person in &replaced {
        let without: Vec<bool> = nodes.iter().map(|node| node.replaces == Some(*person)).collect();
        let end = choose_chain_leaving_out(nodes, &holds, &without)?.last().copied();
        for (index, node) in nodes.iter().enumerate() {
            if node.replaces == Some(*person) && node.parent != end {
                left_out[index] = true;
            }
        }
    }
    choose_chain_leaving_out(nodes, &holds, &left_out)
}

/// The chosen chain with the nodes `left_out` marks, and what sits under
/// them, left out.
fn choose_chain_leaving_out(
    nodes: &[TreeNode],
    holds: &impl Fn(u64, &Commitment) -> bool,
    left_out: &[bool],
) -> Result<Vec<OpRef>> {
    let mut children: HashMap<Option<OpRef>, Vec<usize>> = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        children.entry(node.parent).or_default().push(index);
    }
    let kids_of = |index: usize| {
        children
            .get(&Some(nodes[index].op))
            .map_or(&[][..], Vec::as_slice)
    };
    let roots = children.get(&None).map_or(&[][..], Vec::as_slice);
    let post_order = post_order(roots, &kids_of, nodes.len())?;

    // Rule 4: a device can't start a branch at or before a change of owner
    // sealed in an epoch before the device was added. `earliest_change` is
    // the earliest such epoch anywhere in a node's subtree.
    let mut earliest_change = vec![u64::MAX; nodes.len()];
    for &index in &post_order {
        let own = if nodes[index].changes_owner {
            nodes[index].epoch
        } else {
            u64::MAX
        };
        earliest_change[index] = kids_of(index)
            .iter()
            .map(|kid| earliest_change[*kid])
            .fold(own, u64::min);
    }
    // What sits under a node that's out is never reached from the creation.
    let mut is_out = left_out.to_vec();
    for &index in &post_order {
        let kids = kids_of(index);
        for &kid in kids {
            let beside = kids
                .iter()
                .filter(|other| **other != kid)
                .map(|other| earliest_change[*other])
                .min()
                .unwrap_or(u64::MAX);
            is_out[kid] |= beside < nodes[kid].device_added_epoch;
        }
    }

    let mut height = vec![0_u64; nodes.len()];
    let mut hides_a_key = vec![false; nodes.len()];
    for &index in &post_order {
        if is_out[index] {
            continue;
        }
        let kids: Vec<usize> = kids_of(index)
            .iter()
            .copied()
            .filter(|kid| !is_out[*kid])
            .collect();
        height[index] = kids.iter().map(|kid| height[*kid]).max().unwrap_or(0) + 1;
        hides_a_key[index] = nodes[index].lacks_key(holds) || kids.iter().any(|kid| hides_a_key[*kid]);
    }
    let counted = |candidates: &[usize]| -> Vec<usize> {
        candidates
            .iter()
            .copied()
            .filter(|index| !is_out[*index])
            .collect()
    };
    let best = |candidates: &[usize]| {
        candidates.iter().copied().max_by_key(|index| {
            (
                height[*index],
                nodes[*index].lamport,
                *nodes[*index].op.device.as_bytes(),
            )
        })
    };
    let mut chain = Vec::new();
    let mut next = best(&counted(roots));
    while let Some(index) = next {
        chain.push(nodes[index].op);
        if nodes[index].lacks_key(holds) {
            break;
        }
        let kids = counted(kids_of(index));
        if kids.len() > 1 && kids.iter().any(|kid| hides_a_key[*kid]) {
            break;
        }
        next = best(&kids);
    }
    Ok(chain)
}

/// Every node under `roots`, each after all of its children, by an explicit
/// stack so a long chain can't overflow the thread's stack. Each node is
/// pushed at most twice unless the tree loops, which keeping ops can't make.
fn post_order<'a>(
    roots: &[usize],
    kids_of: &impl Fn(usize) -> &'a [usize],
    count: usize,
) -> Result<Vec<usize>> {
    let mut order = Vec::new();
    let mut stack: Vec<(usize, bool)> = roots.iter().map(|root| (*root, false)).collect();
    let mut steps_left = 2 * count;
    while let Some((index, is_expanded)) = stack.pop() {
        let Some(left) = steps_left.checked_sub(1) else {
            bail!("a private channel's owner tree loops");
        };
        steps_left = left;
        if is_expanded {
            order.push(index);
        } else {
            stack.push((index, true));
            stack.extend(kids_of(index).iter().map(|kid| (*kid, false)));
        }
    }
    Ok(order)
}

/// Where a lost key's branch leaves the chosen chain, and the depth of the
/// op that announced the key on that branch.
#[derive(Clone, Copy)]
pub(super) struct LostKey {
    pub fork: u64,
    pub position: u64,
}

/// A private op that counted.
#[derive(Clone, Copy)]
pub(super) struct Counted<'a> {
    pub channel: &'a str,
    pub author: &'a PublicKey,
    pub seq: u64,
    /// The generation of the key it was sealed with.
    pub generation: u64,
}

/// The longest path down from node `index`, counting each node's weight.
fn longest_path_down(
    nodes: &[TreeNode],
    index: usize,
    children: &HashMap<OpRef, Vec<usize>>,
    weight: &impl Fn(&TreeNode) -> u64,
) -> u64 {
    let mut longest = 0;
    let mut stack = vec![(index, weight(&nodes[index]))];
    while let Some((at, so_far)) = stack.pop() {
        longest = longest.max(so_far);
        for child in children.get(&nodes[at].op).into_iter().flatten() {
            stack.push((*child, so_far + weight(&nodes[*child])));
        }
    }
    longest
}

/// A branch's facts after one kept op. It stays right while that op is
/// kept: what an op's branch holds depends only on its path, which never
/// changes.
pub(crate) struct LastBranch {
    channel: String,
    end: OpRef,
    log: OwnerLog,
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
        let mut excludes_me = false;
        let mut replaces = None;
        let mut replayed: Option<OwnerLog> = None;
        let verdict = match self.place_owner_op(verified, body)? {
            Placement::Wait => return Ok(Settled::Waiting),
            Placement::Void(reason) => Verdict::Void(reason),
            Placement::Under(Some(parent)) if self.is_older_than(channel, verified, &parent)? => {
                Verdict::Void("sealed in an epoch before the op it builds on")
            }
            Placement::Under(parent) => {
                let judged = match parent {
                    None => Some(self.judged_with_exclusion(
                        &OwnerLog::default(),
                        verified,
                        body,
                        key,
                        context,
                    )?),
                    Some(parent) => match self.branch_facts(channel, &parent)? {
                        Some(Branch::Tables(facts)) => {
                            Some(self.judged_with_exclusion(&facts, verified, body, key, context)?)
                        }
                        Some(Branch::Replayed(log)) => {
                            let judged = self.judged_with_exclusion(&log, verified, body, key, context)?;
                            replayed = Some(log);
                            Some(judged)
                        }
                        None => None,
                    },
                };
                match judged {
                    Some(judged) => {
                        excludes_me = judged.excludes_me;
                        replaces = judged.replaces;
                        judged.verdict
                    }
                    None => Verdict::Void("builds on an op that doesn't reach the creation"),
                }
            }
        };
        let parent = match verdict {
            Verdict::Apply if body.op.is_creation() => None,
            Verdict::Apply => Some(self.parent_of(body)?),
            Verdict::Wait => return Ok(Settled::Waiting),
            Verdict::Void(reason) => return self.void_owner_op(verified, reason),
            Verdict::InOwnerTree => bail!("an owner op judged as needing the tree again"),
        };
        match self.record_owner_try(channel, verified, body, parent, excludes_me, replaces)? {
            TryKept::NotEarliest => {
                return self.void_owner_op(verified, "a later op of a device under the same parent");
            }
            // What built on the op it replaced must be placed again.
            TryKept::InPlaceOfALaterOne => self.owe_view_rebuild()?,
            TryKept::Kept => {}
        }
        self.match_the_key_it_announces(channel, &body.op, context)?;
        if let Some(mut log) = replayed {
            let (numbered, listed) = body.op.as_numbered(log.next_position()?);
            let effects = owner_effects(
                &log,
                verified.author,
                self.person_at(&verified.author, verified.epoch)?,
                verified.seq,
                &numbered,
                &listed,
                |member| self.is_nameable_at(member, verified.epoch),
            )?;
            log.apply(&verified.author, verified.seq, &effects);
            *self.last_branch.borrow_mut() = Some(LastBranch {
                channel: channel.to_owned(),
                end: op,
                log,
            });
        }
        self.delete_waiting_sealed(&verified.author, verified.seq)?;
        if self.extends_the_chain(channel, parent, &op)? {
            let next = self.next_position(channel)?;
            let applied = self.apply_chain_op(channel, &op, next, verified)?;
            #[cfg(all(test, debug_assertions))]
            self.assert_tables_follow_the_tree(channel)?;
            return Ok(Settled::Applied(applied));
        }
        // Behind a key this device lacks, choosing again would change
        // nothing unless the op forks the chain above its end: every op
        // there has one kept child, or rule 6 would have stopped higher.
        // The key arriving follows the chain.
        if self.is_chain_stopped(channel)? && !self.forks_above_the_end(channel, parent)? {
            #[cfg(all(test, debug_assertions))]
            self.assert_tables_follow_the_tree(channel)?;
            return Ok(Settled::Applied(Applied::default()));
        }
        Ok(Settled::Applied(self.follow_chosen_chain(channel, verified)?))
    }

    /// Whether an owner op was sealed in an epoch before the kept op it
    /// builds on. Honest devices never do that; it stops a backdated op
    /// landing under one written after someone joined.
    fn is_older_than(&self, channel: &str, verified: &VerifiedOp, parent: &OpRef) -> Result<bool> {
        // One whose parent isn't kept is voided by its branch not reaching
        // the creation.
        Ok(self
            .owner_try(channel, parent)?
            .is_some_and(|parent| verified.epoch < parent.epoch))
    }

    /// Matches the waiting ops against a key the op just kept announces:
    /// keys no kept op announced weren't tried on them.
    fn match_the_key_it_announces(
        &self,
        channel: &str,
        op: &PrivateOp,
        context: ApplyContext<'_>,
    ) -> Result<()> {
        let Some((generation, announced)) = op.announced_key() else {
            return Ok(());
        };
        let keys: Vec<StoredKey> = self
            .keys_of_generation(channel, generation)?
            .into_iter()
            .filter(|key| commitment(&key.key) == announced)
            .collect();
        if !keys.is_empty() {
            self.match_new_keys(&keys, context)?;
        }
        Ok(())
    }

    fn void_owner_op(&self, verified: &VerifiedOp, reason: &str) -> Result<Settled> {
        warn!("skipping a private owner op: {reason}");
        self.delete_waiting_sealed(&verified.author, verified.seq)?;
        Ok(Settled::Void)
    }

    /// Where an owner op goes: a creation at the root, an op naming its
    /// parent under it once that is in the tree, and a numbered op under the
    /// chosen op before its position, while the chain has only numbered ops.
    fn place_owner_op(&self, verified: &VerifiedOp, body: &PrivateBody) -> Result<Placement> {
        let channel = body.channel.as_str();
        if body.op.is_creation() {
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
        let person = self.person_at(&verified.author, verified.epoch)?;
        if self.has_linked_device_at(&person, verified.epoch)? {
            return Ok(Placement::Void(
                "a numbered owner op from a person with several devices",
            ));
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
            match self.judge_succession(channel, position, &verified.author, verified.epoch)? {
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
        let cached = self
            .last_branch
            .borrow_mut()
            .take_if(|cached| cached.channel == channel && cached.end == *parent);
        if let Some(cached) = cached {
            return Ok(Some(Branch::Replayed(cached.log)));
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
            let (numbered, listed) = stored.body.op.as_numbered(position);
            let person = self.person_at(&op.device, stored.epoch)?;
            let effects = owner_effects(&log, op.device, person, op.seq, &numbered, &listed, |member| {
                self.is_nameable_at(member, stored.epoch)
            })?;
            log.apply(&op.device, op.seq, &effects);
        }
        Ok(Some(Branch::Replayed(log)))
    }

    /// The verdict on an owner op at the end of its branch, and, if it
    /// counts, whether its branch has put this device's person out once it
    /// applies, and whom a claim replaces.
    fn judged_with_exclusion(
        &self,
        facts: &impl OwnerFacts,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
        context: ApplyContext<'_>,
    ) -> Result<Judged> {
        let verdict = self.judge_on_branch(facts, verified, body, key)?;
        if !matches!(verdict, Verdict::Apply) {
            return Ok(Judged {
                verdict,
                excludes_me: false,
                replaces: None,
            });
        }
        let me = self.person_of(&context.me)?;
        let (op, listed) = body.op.as_numbered(facts.next_position()?);
        let person = self.person_at(&verified.author, verified.epoch)?;
        let effects = owner_effects(
            facts,
            verified.author,
            person,
            verified.seq,
            &op,
            &listed,
            |member| self.is_nameable_at(member, verified.epoch),
        )?;
        let mut is_member = facts.owner_membership(&me)?.is_some();
        for effect in &effects {
            match effect {
                OwnerEffect::Add { member, .. } if *member == me => is_member = true,
                OwnerEffect::Removal { member, .. } if *member == me => is_member = false,
                _ => {}
            }
        }
        let replaces = match op {
            PrivateOp::Succeed { .. } => facts.owner_at(facts.next_position()?)?,
            _ => None,
        };
        Ok(Judged {
            verdict,
            excludes_me: !is_member,
            replaces,
        })
    }

    /// The verdict on an owner op at the end of its branch, given that
    /// branch's facts.
    fn judge_on_branch(
        &self,
        facts: &impl OwnerFacts,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
    ) -> Result<Verdict> {
        let (op, _) = body.op.as_numbered(facts.next_position()?);
        let person = self.person_at(&verified.author, verified.epoch)?;
        if facts.next_position()? == 1 {
            let writing = Writing {
                author: &verified.author,
                person: &person,
                generation: key.generation,
            };
            return judge_creation(facts, &body.channel, writing, &body.op, &commitment(&key.key));
        }
        if let PrivateOp::Create { .. } = op {
            return Ok(Verdict::Void("the channel was already started"));
        }
        if let PrivateOp::Owner { change, .. } = &body.op
            && !change.has_bounded_lists()
        {
            return Ok(Verdict::Void("a device list too long, or naming a device twice"));
        }
        if facts.generation_commitment(key.generation)? != Some(commitment(&key.key)) {
            return Ok(Verdict::Void("sealed with a key its branch didn't announce"));
        }
        if let PrivateOp::Succeed { .. } = op {
            // A numbered claim was judged when placed; one naming its
            // parent is judged on its own branch.
            return match body.op {
                PrivateOp::Owner { .. } => self.judge_claim(facts, &verified.author, verified.epoch),
                _ => Ok(Verdict::Apply),
            };
        }
        let writing = Writing {
            author: &verified.author,
            person: &person,
            generation: key.generation,
        };
        if let PrivateOp::HandOver { to, .. } = &op
            && !self.was_person_member_at(verified.epoch, to)?
        {
            return Ok(Verdict::Void("handed over to someone who isn't in the workspace"));
        }
        if let PrivateOp::Owner {
            change: OwnerChange::HandOver { to, new_devices, .. },
            ..
        } = &body.op
            && !self.lists_every_device_of(to, new_devices, verified.epoch)?
        {
            return Ok(Verdict::Void("a hand-over leaving out a device of the new owner"));
        }
        judge_owner_change(facts, &body.channel, writing, &op)
    }

    /// Whether an op just kept under `parent` is the chosen chain's next op
    /// without choosing again: it builds on the chain's end, is the only
    /// kept op there, and nothing at that end makes rule 6 stop.
    fn extends_the_chain(&self, channel: &str, parent: Option<OpRef>, kept: &OpRef) -> Result<bool> {
        if self.has_view_rebuild_pending()? {
            return Ok(false);
        }
        let next = self.next_position(channel)?;
        let Some(parent) = parent else {
            return Ok(next == 1);
        };
        if next == 1 || self.chosen_at(channel, next - 1)? != parent {
            return Ok(false);
        }
        // Rule 6 may stop the chain at its end (a fork there, or a key this
        // device lacks), or above it: an op announcing a key it lacks makes
        // a fork higher up choose nothing. Then choosing decides.
        if self.owner_children_count(channel, &parent)? != 1 {
            return Ok(false);
        }
        Ok(!self.lacks_the_key_of(channel, &parent)? && !self.lacks_the_key_of(channel, kept)?)
    }

    /// Whether the kept op `op` announced a key this device lacks, on a
    /// branch that hadn't put this device's person out.
    fn lacks_the_key_of(&self, channel: &str, op: &OpRef) -> Result<bool> {
        let Some(kept) = self.owner_try(channel, op)? else {
            return Ok(false);
        };
        Ok(match kept.body.op.announced_key() {
            Some((generation, announced)) if !kept.excludes_me => {
                !self.holds_key(channel, generation, &announced)?
            }
            _ => false,
        })
    }

    /// The chain this device chooses from `channel`'s kept owner ops.
    fn choose_the_chain(&self, channel: &str) -> Result<Vec<OpRef>> {
        let held: HashSet<(u64, Commitment)> = self
            .channel_keys(Some(channel))?
            .iter()
            .map(|key| (key.generation, commitment(&key.key)))
            .collect();
        choose_chain(&self.owner_tree(channel)?, |generation, announced| {
            held.contains(&(generation, *announced))
        })
    }

    /// Checks, in tests, that the shortcuts that skip choosing leave the
    /// tables where choosing would.
    #[cfg(all(test, debug_assertions))]
    fn assert_tables_follow_the_tree(&self, channel: &str) -> Result<()> {
        if self.has_view_rebuild_pending()? {
            return Ok(());
        }
        let next = self.next_position(channel)?;
        let held: Vec<OpRef> = (1..next)
            .map(|position| self.chosen_at(channel, position))
            .collect::<Result<_>>()?;
        assert_eq!(
            self.choose_the_chain(channel)?,
            held,
            "a shortcut left the tables off the chosen chain"
        );
        Ok(())
    }

    /// Whether an op kept under `parent` forks the chosen chain above the
    /// tables' end.
    fn forks_above_the_end(&self, channel: &str, parent: Option<OpRef>) -> Result<bool> {
        let Some(parent) = parent else {
            return Ok(false);
        };
        let end = self.next_position(channel)? - 1;
        Ok(self
            .position_of(channel, &parent)?
            .is_some_and(|position| position < end))
    }

    /// Whether `person` may have been removed from `channel` on a branch
    /// this device can't read past: a kept op off the chosen chain removes
    /// one of their devices, announcing a key they don't hold, and the chosen
    /// chain isn't strictly longer than that branch from where they part,
    /// counting only ops by others (theirs could make it look longer).
    pub(crate) fn may_have_been_removed(&self, channel: &str, person: &PublicKey) -> Result<bool> {
        let devices = self.devices_of(person)?;
        let mut unreadable_removals = Vec::new();
        for (op, body) in self.kept_ops_off_the_chain(channel)? {
            let PrivateOp::Remove {
                member,
                generation,
                commitment,
                ..
            } = body.op.as_numbered(0).0
            else {
                continue;
            };
            if devices.contains(&member) && !self.holds_key(channel, generation, &commitment)? {
                unreadable_removals.push(op);
            }
        }
        if unreadable_removals.is_empty() {
            return Ok(false);
        }
        let nodes = self.owner_tree(channel)?;
        let mut children: HashMap<OpRef, Vec<usize>> = HashMap::new();
        let mut index_of: HashMap<OpRef, usize> = HashMap::new();
        for (index, node) in nodes.iter().enumerate() {
            index_of.insert(node.op, index);
            if let Some(parent) = node.parent {
                children.entry(parent).or_default().push(index);
            }
        }
        let is_by_others = |op: &OpRef| u64::from(!devices.contains(&op.device));
        let mut chain = Vec::new();
        for position in 1..self.next_position(channel)? {
            chain.push(self.chosen_at(channel, position)?);
        }
        for removal in unreadable_removals {
            let Some(&index) = index_of.get(&removal) else {
                continue;
            };
            // The branch counts from the fork: the ops walked up to it, then
            // the longest path down from the removal.
            let mut above = 0;
            let mut fork = nodes[index].parent;
            while let Some(op) = fork {
                if let Some(at) = chain.iter().position(|chained| *chained == op) {
                    let chain_after: u64 = chain[at + 1..].iter().map(is_by_others).sum();
                    let below = longest_path_down(&nodes, index, &children, &|node| is_by_others(&node.op));
                    if chain_after <= above + below {
                        return Ok(true);
                    }
                    break;
                }
                above += is_by_others(&op);
                fork = index_of.get(&op).and_then(|parent| nodes[*parent].parent);
            }
        }
        Ok(false)
    }

    /// Whether `channel`'s chosen chain owes a rotation for a dropped add: a
    /// kept op on a branch that lost added someone who isn't a member at the
    /// chain's end, and so may hold its key, and the chain hasn't announced a
    /// new key since that branch left it.
    pub(crate) fn owes_a_rotation_for_a_dropped_add(&self, channel: &str) -> Result<bool> {
        let members = self.private_members(channel, Ending::Left)?;
        let end = self.next_position(channel)? - 1;
        let last_rotated_at = self
            .generation_position(channel, self.latest_generation(channel)?)?
            .context("the newest key of a channel's chain has no position")?;
        for (op, body) in self.kept_ops_off_the_chain(channel)? {
            let PrivateOp::Add { invitee, .. } = body.op.as_numbered(0).0 else {
                continue;
            };
            // An add that named nobody it could name added nobody.
            let epoch = self
                .owner_try(channel, &op)?
                .context("a kept op that isn't kept")?
                .epoch;
            if members.contains(&invitee.member) || !self.is_nameable_at(&invitee.member, epoch)? {
                continue;
            }
            let is_dropped_since_the_last_key = self
                .where_it_leaves_the_chain(channel, &op)?
                .is_some_and(|(fork, _)| fork >= last_rotated_at && fork < end);
            if is_dropped_since_the_last_key {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// For kept op `op` off the chosen chain, the chain position its branch
    /// leaves the chain at, and how many ops down the branch it sits.
    fn where_it_leaves_the_chain(&self, channel: &str, op: &OpRef) -> Result<Option<(u64, u64)>> {
        let mut steps = 1;
        let mut parent = self.owner_try(channel, op)?.and_then(|kept| kept.parent);
        while let Some(at) = parent {
            if let Some(position) = self.position_of(channel, &at)? {
                return Ok(Some((position, steps)));
            }
            steps += 1;
            parent = self.owner_try(channel, &at)?.and_then(|kept| kept.parent);
        }
        Ok(None)
    }

    /// For a key from a branch that lost (one announced as `generation` by
    /// a kept owner op whose branch leaves the chosen chain at a point the
    /// chain goes past), where that branch leaves and where the op sits on
    /// it; `None` for any other key. A branch under a fork the chain hasn't
    /// passed (it waits for a key there, or ends there) hasn't lost yet.
    pub(super) fn lost_key_position(
        &self,
        channel: &str,
        sealed_with: &Commitment,
        generation: u64,
    ) -> Result<Option<LostKey>> {
        let end = self.next_position(channel)? - 1;
        for (op, body) in self.kept_ops_announcing(channel, sealed_with)? {
            let announces_it = body
                .op
                .announced_key()
                .is_some_and(|(announced, _)| announced == generation);
            if !announces_it || self.position_of(channel, &op)?.is_some() {
                continue;
            }
            let Some((fork, steps)) = self.where_it_leaves_the_chain(channel, &op)? else {
                continue;
            };
            if fork < end {
                return Ok(Some(LostKey {
                    fork,
                    position: fork + steps,
                }));
            }
        }
        Ok(None)
    }

    /// Whether a key arriving could let the chosen chain go on: the tables'
    /// end announced a key this device lacked, or ops kept under it weren't
    /// chosen (a fork that hid a key).
    pub(super) fn may_go_on_with_a_key(&self, channel: &str) -> Result<bool> {
        let next = self.next_position(channel)?;
        if next == 1 {
            return Ok(false);
        }
        let end = self.chosen_at(channel, next - 1)?;
        Ok(self.owner_children_count(channel, &end)? > 0 || self.lacks_the_key_of(channel, &end)?)
    }

    /// Whether rule 6 stopped the chosen chain at the tables' end because
    /// it announced a key this device lacks. Anything else under the end
    /// makes this device choose.
    pub(super) fn is_chain_stopped(&self, channel: &str) -> Result<bool> {
        let next = self.next_position(channel)?;
        if next == 1 {
            return Ok(false);
        }
        let end = self.chosen_at(channel, next - 1)?;
        self.lacks_the_key_of(channel, &end)
    }

    /// Brings the tables to the chosen chain: the new ops at its end apply;
    /// a chain that no longer starts with what the tables hold owes the
    /// views a rebuild. `settling` is the op being settled, which may not
    /// be in the log yet.
    pub(super) fn follow_chosen_chain(&self, channel: &str, settling: &VerifiedOp) -> Result<Applied> {
        let chosen = self.choose_the_chain(channel)?;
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
        let (numbered, listed) = stored.body.op.as_numbered(position);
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
            self.person_at(&op.device, verified.epoch)?,
            op.seq,
            &numbered,
            &listed,
            |member| self.is_nameable_at(member, verified.epoch),
        )?;
        self.apply_owner_effects(channel, &effects, origin, verified.epoch)?;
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
                    if let OwnerEffect::Removal { at_seq, .. } = effect {
                        applied.needs_rebuild = self.has_applied_after(channel, member, *at_seq)?;
                    }
                }
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Rotate { .. } => {}
            PrivateOp::OwnerDelete { id, .. } => {
                applied.extend(self.apply_content(&verified, Op::Delete { id: id.clone() })?);
            }
            PrivateOp::Leave
            | PrivateOp::Content(_)
            | PrivateOp::Joined
            | PrivateOp::Owner { .. }
            | PrivateOp::CreateWithDevices { .. }
            | PrivateOp::LeaveWithSiblings { .. }
            | PrivateOp::OwnerDeleteMessage { .. } => bail!("not a numbered owner op"),
        }
        let sealed_with = self
            .commitment_of(channel, stored.body.generation)?
            .context("a chosen owner op sealed with a key the chain didn't announce")?;
        let counted = Counted {
            channel,
            author: &op.device,
            seq: op.seq,
            generation: stored.body.generation,
        };
        applied.needs_rebuild |= self.record_counted(counted, &sealed_with, None)?;
        Ok(applied)
    }

    /// Records that an op counted, sealed with `sealed_with` (a lost key
    /// whose op sits at `lost_position`, or else a chain key), and returns
    /// whether that makes one of its author's later ops sealed with a lost
    /// key from before this key's position not count: those views rebuild.
    pub(super) fn record_counted(
        &self,
        counted: Counted<'_>,
        sealed_with: &Commitment,
        lost_position: Option<u64>,
    ) -> Result<bool> {
        let Counted {
            channel,
            author,
            seq,
            generation,
        } = counted;
        self.record_private_applied(channel, author, seq, generation, sealed_with, lost_position)?;
        if lost_position.is_some() || private_kind(channel) != Some(PrivateKind::Channel) {
            return Ok(false);
        }
        let Some(position) = self.generation_position(channel, generation)? else {
            return Ok(false);
        };
        self.used_a_lost_key_after(channel, author, seq, position)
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
                announces: None,
                excludes_me: false,
                epoch: 1,
                device_added_epoch: 0,
                changes_owner: false,
                replaces: None,
            };
            self.nodes.push(node);
            self
        }

        /// The last node added announces a key, `held` or not, from a
        /// branch that `excludes_me` or not.
        fn announcing(mut self, held: bool, excludes_me: bool) -> Self {
            let node = self.nodes.last_mut().expect("a node to announce with");
            let generation = if held { 1 } else { 99 };
            node.announces = Some((generation, [7; 32]));
            node.excludes_me = excludes_me;
            self
        }

        /// The last node added hands the channel over, sealed in `epoch`.
        fn changing_owner_in(mut self, epoch: u64) -> Self {
            let node = self.nodes.last_mut().expect("a node to change the owner with");
            node.changes_owner = true;
            node.epoch = epoch;
            self
        }

        /// The last node added is a claim replacing `name`'s device.
        fn claiming_for(mut self, name: &str) -> Self {
            let replaced = self.devices[name];
            let node = self.nodes.last_mut().expect("a node to claim with");
            node.changes_owner = true;
            node.replaces = Some(replaced);
            self
        }

        /// The last node added comes from a device linked in `epoch`.
        fn by_a_device_linked_in(mut self, epoch: u64) -> Self {
            let node = self.nodes.last_mut().expect("a node to date");
            node.device_added_epoch = epoch;
            node.epoch = node.epoch.max(epoch);
            self
        }

        fn chosen(&self) -> Vec<OpRef> {
            choose_chain(&self.nodes, |generation, _| generation == 1).unwrap()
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
                announces: None,
                excludes_me: false,
                epoch: 1,
                device_added_epoch: 0,
                changes_owner: false,
                replaces: None,
            });
        }

        assert_eq!(choose_chain(&nodes, |_, _| true).unwrap().len(), 50_000);
    }

    #[test]
    fn the_chain_stops_after_an_op_announcing_a_key_this_device_lacks() {
        let tree = Tree::new(&["root", "rotate", "under_new_key"])
            .with("root", None, 1)
            .with("rotate", Some("root"), 2)
            .announcing(false, false)
            .with("under_new_key", Some("rotate"), 3);

        assert_eq!(tree.chosen(), tree.ops(&["root", "rotate"]));
    }

    /// A branch holding an op that announced a key this device lacks may be
    /// longer than it can see, so nothing is chosen at that fork.
    #[test]
    fn a_fork_where_a_branch_hides_a_key_chooses_nothing() {
        let tree = Tree::new(&["root", "seen", "seen_child", "hiding"])
            .with("root", None, 1)
            .with("seen", Some("root"), 2)
            .with("seen_child", Some("seen"), 3)
            .with("hiding", Some("root"), 4)
            .announcing(false, false);

        assert_eq!(tree.chosen(), tree.ops(&["root"]));
    }

    #[test]
    fn a_key_from_a_branch_that_put_this_device_out_isnt_waited_for() {
        let tree = Tree::new(&["root", "seen", "seen_child", "removing_me"])
            .with("root", None, 1)
            .with("seen", Some("root"), 2)
            .with("seen_child", Some("seen"), 3)
            .with("removing_me", Some("root"), 4)
            .announcing(false, true);

        assert_eq!(tree.chosen(), tree.ops(&["root", "seen", "seen_child"]));
    }

    #[test]
    fn a_fork_where_every_key_is_held_chooses_as_usual() {
        let tree = Tree::new(&["root", "seen", "seen_child", "rotating"])
            .with("root", None, 1)
            .with("seen", Some("root"), 2)
            .with("seen_child", Some("seen"), 3)
            .with("rotating", Some("root"), 4)
            .announcing(true, false);

        assert_eq!(tree.chosen(), tree.ops(&["root", "seen", "seen_child"]));
    }

    /// A device linked after a hand-over can't undo it by starting a longer
    /// branch beside it, or before it.
    #[test]
    fn a_device_linked_after_a_hand_over_cant_branch_at_or_before_it() {
        let tree = Tree::new(&["root", "hand_over", "rival1", "rival2", "rival3"])
            .with("root", None, 1)
            .with("hand_over", Some("root"), 2)
            .changing_owner_in(3)
            .with("rival1", Some("root"), 3)
            .by_a_device_linked_in(5)
            .with("rival2", Some("rival1"), 4)
            .with("rival3", Some("rival2"), 5);

        assert_eq!(tree.chosen(), tree.ops(&["root", "hand_over"]));
    }

    /// The same branch from a device linked before the hand-over is just a
    /// longer branch, and wins.
    #[test]
    fn a_device_linked_before_a_hand_over_may_branch_beside_it() {
        let tree = Tree::new(&["root", "hand_over", "rival1", "rival2"])
            .with("root", None, 1)
            .with("hand_over", Some("root"), 2)
            .changing_owner_in(6)
            .with("rival1", Some("root"), 3)
            .by_a_device_linked_in(5)
            .with("rival2", Some("rival1"), 4);

        assert_eq!(tree.chosen(), tree.ops(&["root", "rival1", "rival2"]));
    }

    /// Building after the hand-over, on its own line, is what the later
    /// device may do.
    #[test]
    fn a_device_linked_after_a_hand_over_may_build_after_it() {
        let tree = Tree::new(&["root", "hand_over", "after"])
            .with("root", None, 1)
            .with("hand_over", Some("root"), 2)
            .changing_owner_in(3)
            .with("after", Some("hand_over"), 3)
            .by_a_device_linked_in(5);

        assert_eq!(tree.chosen(), tree.ops(&["root", "hand_over", "after"]));
    }

    #[test]
    fn a_claim_at_the_end_of_the_replaced_owners_chain_counts() {
        let tree = Tree::new(&["root", "owner_op", "claim", "owner"])
            .with("root", None, 1)
            .with("owner_op", Some("root"), 2)
            .with("claim", Some("owner_op"), 3)
            .claiming_for("owner");

        assert_eq!(tree.chosen(), tree.ops(&["root", "owner_op", "claim"]));
    }

    /// The removed owner's own branch goes on past the claim's parent, so
    /// the claim isn't at its end and doesn't count.
    #[test]
    fn a_claim_before_the_end_of_the_replaced_owners_chain_doesnt_count() {
        let tree = Tree::new(&["root", "owner_op", "owner_op2", "claim", "owner"])
            .with("root", None, 1)
            .with("owner_op", Some("root"), 2)
            .with("owner_op2", Some("owner_op"), 3)
            .with("claim", Some("owner_op"), 9)
            .claiming_for("owner");

        assert_eq!(tree.chosen(), tree.ops(&["root", "owner_op", "owner_op2"]));
    }

    /// A claim replacing someone else stays in while finding where claims
    /// replacing a later owner must go: a second take-over still counts.
    #[test]
    fn a_second_take_over_counts_after_the_first() {
        let tree = Tree::new(&["root", "first_claim", "tom_op", "second_claim", "ada", "tom"])
            .with("root", None, 1)
            .with("first_claim", Some("root"), 2)
            .claiming_for("ada")
            .with("tom_op", Some("first_claim"), 3)
            .with("second_claim", Some("tom_op"), 4)
            .claiming_for("tom");

        assert_eq!(
            tree.chosen(),
            tree.ops(&["root", "first_claim", "tom_op", "second_claim"])
        );
    }

    /// After the owner's removal, the person a losing hand-over named can
    /// out-build the owner's frozen branch; the claim on that branch then
    /// isn't at the end, and what the claimant built on it goes too.
    #[test]
    fn a_take_over_is_displaced_when_the_hand_overs_person_out_builds_the_branch() {
        let names = [
            "root",
            "hand_over",
            "hal1",
            "hal2",
            "hal3",
            "bob1",
            "bob2",
            "claim",
            "after_claim",
            "bob",
        ];
        let tree = Tree::new(&names)
            .with("root", None, 1)
            .with("hand_over", Some("root"), 2)
            .changing_owner_in(1)
            .with("hal1", Some("hand_over"), 3)
            .with("hal2", Some("hal1"), 4)
            .with("hal3", Some("hal2"), 5)
            .with("bob1", Some("root"), 2)
            .with("bob2", Some("bob1"), 3)
            .with("claim", Some("bob2"), 4)
            .claiming_for("bob")
            .with("after_claim", Some("claim"), 5);

        assert_eq!(
            tree.chosen(),
            tree.ops(&["root", "hand_over", "hal1", "hal2", "hal3"])
        );
    }

    /// The removed owner's late op moves the end of their chain, so a claim
    /// made before it no longer counts, and a claim at the new end does.
    #[test]
    fn a_removed_owners_fork_moving_the_end_voids_a_claim_until_claimed_again() {
        let early = Tree::new(&["root", "bob1", "claim", "bob2", "bob"])
            .with("root", None, 1)
            .with("bob1", Some("root"), 2)
            .with("claim", Some("bob1"), 3)
            .claiming_for("bob");
        assert_eq!(early.chosen(), early.ops(&["root", "bob1", "claim"]));

        let moved = early.with("bob2", Some("bob1"), 2);
        assert_eq!(moved.chosen(), moved.ops(&["root", "bob1", "bob2"]));

        let names = ["root", "bob1", "claim", "bob2", "claim_again", "bob"];
        let claimed_again = Tree::new(&names)
            .with("root", None, 1)
            .with("bob1", Some("root"), 2)
            .with("claim", Some("bob1"), 3)
            .claiming_for("bob")
            .with("bob2", Some("bob1"), 2)
            .with("claim_again", Some("bob2"), 4)
            .claiming_for("bob");
        assert_eq!(
            claimed_again.chosen(),
            claimed_again.ops(&["root", "bob1", "bob2", "claim_again"])
        );
    }

    /// A person is replaced at most once per chain: a later claim replacing
    /// them again sits under the first, which the chain without their
    /// claims leaves out. A hand-over back to someone removed from the
    /// workspace doesn't count, so this doesn't come up.
    #[test]
    fn a_person_is_replaced_at_most_once_per_chain() {
        let tree = Tree::new(&["root", "claim", "hand_back", "claim_again", "bob"])
            .with("root", None, 1)
            .with("claim", Some("root"), 2)
            .claiming_for("bob")
            .with("hand_back", Some("claim"), 3)
            .with("claim_again", Some("hand_back"), 4)
            .claiming_for("bob");

        assert_eq!(tree.chosen(), tree.ops(&["root", "claim", "hand_back"]));
    }
}
