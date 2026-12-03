//! What travels inside a sealed payload, and inside a key wrap.

use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::crypto::{ChannelKey, Commitment};
use crate::ops::{EntityId, MAX_STORED_NUMBER, Op};

/// Most wraps one grant may carry, so nobody can make every device try
/// thousands of decryptions.
pub const MAX_WRAPS_PER_GRANT: usize = 512;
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
    /// Starts a private channel; only the creator its id names may.
    Create {
        name: String,
        commitment: Commitment,
        members: Vec<Invitee>,
    },
    Add {
        invitee: Invitee,
        from_generation: u64,
        position: u64,
    },
    /// Ends a member's time in the channel after their `last_seq`, and starts
    /// the key generation they don't get.
    Remove {
        member: PublicKey,
        last_seq: u64,
        generation: u64,
        commitment: Commitment,
        position: u64,
    },
    Rotate {
        generation: u64,
        commitment: Commitment,
        position: u64,
    },
    HandOver {
        to: PublicKey,
        position: u64,
    },
    /// The owner deletes a message (or the whole channel).
    OwnerDelete {
        id: EntityId,
        position: u64,
    },
    Leave,
    /// A message, reaction, edit, delete (of the author's own) or rename
    /// inside the channel.
    Content(Op),
    /// Takes over a channel whose owner was removed from the workspace (see
    /// `private/succession.rs`).
    Succeed {
        position: u64,
    },
    /// A member's device has the key and they opened the channel: written
    /// once per membership, so others can tell who really reads it (#110).
    /// The key it's sealed with is the proof.
    Joined,
    /// A form of owner op no released version wrote, at this variant's
    /// number. It keeps the number taken, so such an op decodes as this
    /// (postcard ignores what follows) and counts for nothing, instead of
    /// reading as another op.
    RetiredOwnerForm,
    /// A creation that lists the other devices of the creator and of each
    /// first member, written when any of them has one.
    CreateWithDevices {
        name: String,
        commitment: Commitment,
        creator_siblings: Vec<DeviceCut>,
        members: Vec<FirstMember>,
    },
    /// A leave that lists the leaving device's siblings' last ops in the
    /// channel, written when it has any; its own cut is the leave itself.
    LeaveWithSiblings {
        siblings: Vec<DeviceCut>,
    },
    /// The owner deletes a message (or the whole channel), judged like
    /// content: it counts if its author's person owned the channel at that
    /// point of the author's log.
    OwnerDeleteMessage {
        id: EntityId,
    },
    /// An owner op that lists device cuts, at its position in the owner
    /// log.
    Owner {
        position: u64,
        change: OwnerChange,
    },
}

/// What an [`PrivateOp::Owner`] op changes, as the numbered owner ops do.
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

/// The device cuts an owner op lists, beside the numbered op the owner
/// log's rules judge. Old ops list none.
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
    /// The same change as a numbered owner op at `position`, which the
    /// owner log's rules judge.
    pub fn at(&self, position: u64) -> PrivateOp {
        match self.clone() {
            Self::Add {
                invitee,
                from_generation,
                ..
            } => PrivateOp::Add {
                invitee,
                from_generation,
                position,
            },
            Self::Remove {
                member,
                last_seq,
                generation,
                commitment,
                ..
            } => PrivateOp::Remove {
                member,
                last_seq,
                generation,
                commitment,
                position,
            },
            Self::Rotate {
                generation,
                commitment,
            } => PrivateOp::Rotate {
                generation,
                commitment,
                position,
            },
            Self::HandOver { to, .. } => PrivateOp::HandOver { to, position },
            Self::Claim { .. } => PrivateOp::Succeed { position },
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
            PrivateOp::Create { members, .. } => members.iter().map(|invitee| invitee.after_seq).collect(),
            PrivateOp::Add {
                invitee,
                from_generation,
                position,
            } => vec![invitee.after_seq, *from_generation, *position],
            PrivateOp::Remove {
                last_seq,
                generation,
                position,
                ..
            } => vec![*last_seq, *generation, *position],
            PrivateOp::Rotate {
                generation, position, ..
            } => vec![*generation, *position],
            PrivateOp::HandOver { position, .. }
            | PrivateOp::OwnerDelete { position, .. }
            | PrivateOp::Succeed { position } => vec![*position],
            PrivateOp::Leave
            | PrivateOp::Content(_)
            | PrivateOp::Joined
            | PrivateOp::OwnerDeleteMessage { .. }
            | PrivateOp::RetiredOwnerForm => Vec::new(),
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
            PrivateOp::CreateWithDevices {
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
            PrivateOp::LeaveWithSiblings { siblings } => siblings.iter().map(|cut| cut.seq).collect(),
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
            Self::Create { .. } | Self::CreateWithDevices { .. } => Some(1),
            Self::Add { position, .. }
            | Self::Remove { position, .. }
            | Self::Rotate { position, .. }
            | Self::HandOver { position, .. }
            | Self::OwnerDelete { position, .. }
            | Self::Succeed { position }
            | Self::Owner { position, .. } => Some(*position),
            Self::Leave
            | Self::Content(_)
            | Self::Joined
            | Self::LeaveWithSiblings { .. }
            | Self::OwnerDeleteMessage { .. }
            | Self::RetiredOwnerForm => None,
        }
    }

    /// The numbered op the owner log's rules judge for it, and the device
    /// cuts it lists: an op listing cuts stands for the numbered op of its
    /// change, and a creation listing devices for a creation.
    pub fn as_numbered(&self) -> (PrivateOp, ListedDevices) {
        match self {
            Self::Owner { position, change } => (change.at(*position), change.listed()),
            Self::CreateWithDevices {
                name,
                commitment,
                creator_siblings,
                members,
            } => (
                Self::Create {
                    name: name.clone(),
                    commitment: *commitment,
                    members: members.iter().map(|member| member.invitee).collect(),
                },
                ListedDevices {
                    siblings: members
                        .iter()
                        .map(|member| (member.invitee.member, member.siblings.clone()))
                        .collect(),
                    new_owner: creator_siblings.clone(),
                    ..ListedDevices::default()
                },
            ),
            _ => (self.clone(), ListedDevices::default()),
        }
    }

    /// The change a numbered add, removal, new key or hand-over makes, for
    /// the same op listing device cuts.
    pub fn owner_change(&self) -> Option<OwnerChange> {
        Some(match self.clone() {
            Self::Add {
                invitee,
                from_generation,
                ..
            } => OwnerChange::Add {
                invitee,
                from_generation,
                siblings: Vec::new(),
            },
            Self::Remove {
                member,
                last_seq,
                generation,
                commitment,
                ..
            } => OwnerChange::Remove {
                member,
                last_seq,
                generation,
                commitment,
                siblings: Vec::new(),
            },
            Self::Rotate {
                generation,
                commitment,
                ..
            } => OwnerChange::Rotate {
                generation,
                commitment,
            },
            Self::HandOver { to, .. } => OwnerChange::HandOver {
                to,
                old_siblings: Vec::new(),
                new_devices: Vec::new(),
            },
            Self::Succeed { .. } => OwnerChange::Claim { siblings: Vec::new() },
            _ => return None,
        })
    }

    /// The key generation and commitment it announces, if any.
    pub fn announced_key(&self) -> Option<(u64, Commitment)> {
        match self {
            Self::Create { commitment, .. } | Self::CreateWithDevices { commitment, .. } => {
                Some((1, *commitment))
            }
            Self::Remove {
                generation,
                commitment,
                ..
            }
            | Self::Rotate {
                generation,
                commitment,
                ..
            } => Some((*generation, *commitment)),
            Self::Owner { change, .. } => change.at(0).announced_key(),
            _ => None,
        }
    }

    /// Whether it starts the channel.
    pub fn is_creation(&self) -> bool {
        matches!(self, Self::Create { .. } | Self::CreateWithDevices { .. })
    }

    /// Whether it ends its author's time in the channel.
    pub fn is_leave(&self) -> bool {
        matches!(self, Self::Leave | Self::LeaveWithSiblings { .. })
    }

    /// Whether it changes the channel's owner log: a creation, a claim, or
    /// an owner op, numbered or listing device cuts.
    pub fn is_owner_op(&self) -> bool {
        !matches!(
            self,
            Self::Leave
                | Self::Content(_)
                | Self::Joined
                | Self::LeaveWithSiblings { .. }
                | Self::OwnerDeleteMessage { .. }
                | Self::RetiredOwnerForm
        )
    }
}

/// One channel key for one recipient. A DM's grant names its members, which
/// its id is a hash of.
#[derive(Serialize, Deserialize)]
pub struct GrantBody {
    pub channel: EntityId,
    pub generation: u64,
    pub key: ChannelKey,
    pub dm_members: Vec<PublicKey>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An owner op in the tree form no release wrote, which named the op it
    /// built on: variant 10, then that op and the change.
    #[derive(Serialize)]
    enum TreeForm {
        _Before0,
        _Before1,
        _Before2,
        _Before3,
        _Before4,
        _Before5,
        _Before6,
        _Before7,
        _Before8,
        _Before9,
        Owner {
            after: (iroh::PublicKey, u64),
            change: OwnerChange,
        },
    }

    #[derive(Serialize)]
    struct TreeFormBody {
        channel: EntityId,
        generation: u64,
        op: TreeForm,
    }

    #[test]
    fn a_tree_form_owner_op_decodes_as_the_retired_form() {
        let tree_form = TreeFormBody {
            channel: "plans:1".into(),
            generation: 2,
            op: TreeForm::Owner {
                after: (iroh::SecretKey::generate().public(), 7),
                change: OwnerChange::Rotate {
                    generation: 3,
                    commitment: [9; 32],
                },
            },
        };
        let bytes = postcard::to_stdvec(&tree_form).unwrap();

        let body: PrivateBody = postcard::from_bytes(&bytes).unwrap();

        assert_eq!(body.op, PrivateOp::RetiredOwnerForm);
        assert_eq!(body.generation, 2);
    }
}
