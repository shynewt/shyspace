//! Private ops as an attacker, or a test standing in for an app, writes them
//! by hand: owner ops listing no devices, and creations from invitees.

use iroh::PublicKey;

use crate::private::{
    crypto::Commitment,
    ops::{FirstMember, Invitee, OwnerChange, PrivateOp},
};

pub(super) fn creation_op(name: &str, commitment: Commitment, members: &[Invitee]) -> PrivateOp {
    PrivateOp::Create {
        name: name.into(),
        commitment,
        creator_siblings: Vec::new(),
        members: first_members(members),
    }
}

/// `invitees` as first members with no other devices.
pub(super) fn first_members(invitees: &[Invitee]) -> Vec<FirstMember> {
    invitees
        .iter()
        .map(|invitee| FirstMember {
            invitee: *invitee,
            siblings: Vec::new(),
        })
        .collect()
}

pub(super) fn add_op(position: u64, invitee: Invitee, from_generation: u64) -> PrivateOp {
    PrivateOp::Owner {
        position,
        change: OwnerChange::Add {
            invitee,
            from_generation,
            siblings: Vec::new(),
        },
    }
}

pub(super) fn removal_op(
    position: u64,
    member: PublicKey,
    last_seq: u64,
    generation: u64,
    commitment: Commitment,
) -> PrivateOp {
    PrivateOp::Owner {
        position,
        change: OwnerChange::Remove {
            member,
            last_seq,
            generation,
            commitment,
            siblings: Vec::new(),
        },
    }
}

pub(super) fn rotation_op(position: u64, generation: u64, commitment: Commitment) -> PrivateOp {
    PrivateOp::Owner {
        position,
        change: OwnerChange::Rotate {
            generation,
            commitment,
        },
    }
}

pub(super) fn claim_op(position: u64) -> PrivateOp {
    PrivateOp::Owner {
        position,
        change: OwnerChange::Claim { siblings: Vec::new() },
    }
}
