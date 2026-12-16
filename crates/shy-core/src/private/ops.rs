//! What travels inside a sealed payload, and inside a key wrap.

use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::crypto::{ChannelKey, Commitment};
use crate::ops::{EntityId, MAX_STORED_NUMBER, Op, SignatureKind};

/// Most wraps one grant may carry, so nobody can make every device try
/// thousands of decryptions. With [`MAX_KEYS_PER_GRANT`], the largest grant
/// fits in an op and goes out live even with X-Wing's wraps of about
/// 1.17 KB: about 6.5 KB under each limit.
pub const MAX_WRAPS_PER_GRANT: usize = 195;
/// Most channel keys one grant may carry.
pub const MAX_KEYS_PER_GRANT: usize = 512;
/// Most members a private channel starts with.
pub const MAX_INITIAL_MEMBERS: usize = 500;

/// The real op inside a sealed payload. `generation` is the key it was sealed
/// with (0 for a DM).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrivateBody {
    pub channel: EntityId,
    pub generation: u64,
    pub op: PrivateOp,
}

/// Most devices one person's entry in an owner op may list. The admin's app
/// keeps at most 5 of a person's devices current at once.
pub const MAX_LISTED_DEVICES: usize = 8;

/// One of a person's devices and a point in its log: for a start, its ops
/// after `seq` count; for an end, its ops up to and including `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCut {
    pub device: PublicKey,
    pub seq: u64,
}

/// A first member of a channel started with device cuts: the member's key
/// device in `invitee`, and their other devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstMember {
    pub invitee: Invitee,
    pub siblings: Vec<DeviceCut>,
}

/// Someone joining a private channel, and the last op of theirs the owner had
/// seen: only their later ops can count as theirs in the channel.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Invitee {
    pub member: PublicKey,
    pub after_seq: u64,
}

/// Owner ops form the channel's own numbered log: each names its `position`
/// (the creation is 1) and counts only as exactly the next one, written by
/// whoever owns the channel at that position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PrivateOp {
    /// Starts a private channel; only the creator its id names may. Lists
    /// the other devices of the creator and of each first member.
    Create {
        name: String,
        commitment: Commitment,
        creator_siblings: Vec<DeviceCut>,
        members: Vec<FirstMember>,
    },
    /// An owner op, at its position in the owner log.
    Owner { position: u64, change: OwnerChange },
    /// The owner deletes a message (or the whole channel), judged like
    /// content: it counts if its author's person owned the channel at that
    /// point of the author's log.
    OwnerDelete { id: EntityId },
    /// Ends its author's time in the channel, listing the leaving device's
    /// siblings' last ops in the channel; its own cut is the leave itself.
    Leave { siblings: Vec<DeviceCut> },
    /// A message, reaction, edit, delete (of the author's own) or rename
    /// inside the channel.
    Content(Op),
    /// A member's device has the key and they opened the channel: written
    /// once per membership, so others can tell who really reads it (#110).
    /// The key it's sealed with is the proof.
    Joined,
}

/// What an [`PrivateOp::Owner`] op changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OwnerChange {
    /// `siblings`: the invitee's other devices, with their start cuts.
    Add {
        invitee: Invitee,
        from_generation: u64,
        siblings: Vec<DeviceCut>,
    },
    /// `siblings`: the member's other devices, with their end cuts.
    Remove {
        member: PublicKey,
        last_seq: u64,
        generation: u64,
        commitment: Commitment,
        siblings: Vec<DeviceCut>,
    },
    Rotate {
        generation: u64,
        commitment: Commitment,
    },
    /// `old_siblings`: the writing device's siblings, with the end of their
    /// ownership; `new_devices`: every device of `to`, with its start.
    HandOver {
        to: PublicKey,
        old_siblings: Vec<DeviceCut>,
        new_devices: Vec<DeviceCut>,
    },
    /// Takes over a channel whose owner was removed from the workspace (see
    /// `private/succession.rs`). `siblings`: the claiming device's
    /// siblings, with the start of their ownership.
    Claim {
        siblings: Vec<DeviceCut>,
    },
}

/// The device cuts an owner op lists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListedDevices {
    /// Each named person's other devices.
    pub siblings: Vec<(PublicKey, Vec<DeviceCut>)>,
    /// The old owner's other devices, at the end of their ownership.
    pub old_owner: Vec<DeviceCut>,
    /// The new owner's devices, at the start of their ownership.
    pub new_owner: Vec<DeviceCut>,
}

impl OwnerChange {
    /// The key generation and commitment it announces, if any.
    pub fn announced_key(&self) -> Option<(u64, Commitment)> {
        match self {
            Self::Remove {
                generation,
                commitment,
                ..
            }
            | Self::Rotate {
                generation,
                commitment,
            } => Some((*generation, *commitment)),
            Self::Add { .. } | Self::HandOver { .. } | Self::Claim { .. } => None,
        }
    }

    /// The device cuts it lists.
    pub fn listed(&self) -> ListedDevices {
        let mut listed = ListedDevices::default();
        match self {
            Self::Add {
                invitee, siblings, ..
            } => listed.siblings.push((invitee.member, siblings.clone())),
            Self::Remove { member, siblings, .. } => listed.siblings.push((*member, siblings.clone())),
            Self::Rotate { .. } => {}
            Self::HandOver {
                old_siblings,
                new_devices,
                ..
            } => {
                listed.old_owner = old_siblings.clone();
                listed.new_owner = new_devices.clone();
            }
            Self::Claim { siblings } => listed.new_owner = siblings.clone(),
        }
        listed
    }

    /// Whether every list in it stays within [`MAX_LISTED_DEVICES`] and
    /// names each device once.
    pub fn has_bounded_lists(&self) -> bool {
        let listed = self.listed();
        listed
            .siblings
            .iter()
            .map(|(_, siblings)| siblings.as_slice())
            .chain([listed.old_owner.as_slice(), listed.new_owner.as_slice()])
            .all(is_bounded_list)
    }
}

/// Whether `cuts` lists at most [`MAX_LISTED_DEVICES`], each device once.
pub fn is_bounded_list(cuts: &[DeviceCut]) -> bool {
    let mut devices: Vec<&[u8; 32]> = cuts.iter().map(|cut| cut.device.as_bytes()).collect();
    devices.sort_unstable();
    devices.dedup();
    cuts.len() <= MAX_LISTED_DEVICES && devices.len() == cuts.len()
}

impl PrivateBody {
    /// Whether every number in it fits the store; one that doesn't makes the
    /// op broken, not a local failure that would hold up its author.
    pub fn has_storable_numbers(&self) -> bool {
        let numbers: Vec<u64> = match &self.op {
            PrivateOp::Content(_) | PrivateOp::Joined | PrivateOp::OwnerDelete { .. } => Vec::new(),
            PrivateOp::Owner { position, change } => {
                let mut numbers = vec![*position];
                numbers.extend(match change {
                    OwnerChange::Add {
                        invitee,
                        from_generation,
                        ..
                    } => vec![invitee.after_seq, *from_generation],
                    OwnerChange::Remove {
                        last_seq, generation, ..
                    } => vec![*last_seq, *generation],
                    OwnerChange::Rotate { generation, .. } => vec![*generation],
                    OwnerChange::HandOver { .. } | OwnerChange::Claim { .. } => Vec::new(),
                });
                let listed = change.listed();
                numbers.extend(
                    listed
                        .siblings
                        .iter()
                        .flat_map(|(_, siblings)| siblings)
                        .chain(&listed.old_owner)
                        .chain(&listed.new_owner)
                        .map(|cut| cut.seq),
                );
                numbers
            }
            PrivateOp::Create {
                creator_siblings,
                members,
                ..
            } => creator_siblings
                .iter()
                .map(|cut| cut.seq)
                .chain(members.iter().flat_map(|member| {
                    std::iter::once(member.invitee.after_seq).chain(member.siblings.iter().map(|cut| cut.seq))
                }))
                .collect(),
            PrivateOp::Leave { siblings } => siblings.iter().map(|cut| cut.seq).collect(),
        };
        std::iter::once(self.generation)
            .chain(numbers)
            .all(|number| number <= MAX_STORED_NUMBER)
    }
}

impl PrivateOp {
    /// Where an owner op sits in the channel's owner log.
    pub fn position(&self) -> Option<u64> {
        match self {
            Self::Create { .. } => Some(1),
            Self::Owner { position, .. } => Some(*position),
            Self::OwnerDelete { .. } | Self::Leave { .. } | Self::Content(_) | Self::Joined => None,
        }
    }

    /// The key generation and commitment it announces, if any.
    pub fn announced_key(&self) -> Option<(u64, Commitment)> {
        match self {
            Self::Create { commitment, .. } => Some((1, *commitment)),
            Self::Owner { change, .. } => change.announced_key(),
            _ => None,
        }
    }

    /// Whether it changes the channel's owner log: a creation or an owner op.
    pub fn is_owner_op(&self) -> bool {
        matches!(self, Self::Create { .. } | Self::Owner { .. })
    }

    /// The signature the sealed op carrying it must have: content takes the
    /// kind of the op inside, everything else is hybrid.
    pub fn signature_kind(&self) -> SignatureKind {
        match self {
            // The channel's rules let content delete only its author's own.
            Self::Content(Op::Delete { .. }) => SignatureKind::Ed25519,
            // A sealed op is never content; the channel's rules drop it.
            Self::Content(op) => op.signature_kind().unwrap_or(SignatureKind::Hybrid),
            Self::Create { .. }
            | Self::Owner { .. }
            | Self::OwnerDelete { .. }
            | Self::Leave { .. }
            | Self::Joined => SignatureKind::Hybrid,
        }
    }
}

/// Keys of one channel, each with its generation, sealed once for all of a
/// grant's recipients. A DM's grant names its members, which its id is a
/// hash of.
#[derive(Serialize, Deserialize)]
pub struct GrantBody {
    pub channel: EntityId,
    pub keys: Vec<(u64, ChannelKey)>,
    pub dm_members: Vec<PublicKey>,
}
