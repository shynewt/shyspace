//! A private channel's owner log as a machine: who may write each position
//! and what an owner op changes, judged only from facts about the chain so
//! far ([`OwnerFacts`]). The owner is a person; one of their devices, the
//! managing device, writes the owner ops, so no two devices ever race for
//! a position. The store keeps the chain's facts in its tables; in tests,
//! `OwnerLog` keeps them in memory and runs the same rules.

use anyhow::{Result, bail};
use iroh::PublicKey;

use super::{
    crypto::Commitment,
    ids::{is_creator_of, private_channel_id},
    ops::{DeviceCut, FirstMember, MAX_INITIAL_MEMBERS, OwnerChange, PrivateOp, is_bounded_list},
};
use crate::{ops::is_valid_channel_name, storage::Membership};

/// What a channel's rules say about a private op.
pub(crate) enum Verdict {
    Apply,
    Wait,
    Void(&'static str),
    /// An owner op earlier in its device's log than the one that took its
    /// position: it should have won.
    Supersede,
}

/// Why an owner op from any other device than the managing one is void.
pub(crate) const NOT_MANAGING: &str = "only the device managing the channel can do that";

/// What the owner log's rules read about a channel's chain so far.
pub(crate) trait OwnerFacts {
    /// The position the next owner op must take (the creation is 1).
    fn next_position(&self) -> Result<u64>;
    /// Who owns the channel at `position`, as far as the positions before
    /// it say.
    fn owner_at(&self, position: u64) -> Result<Option<PublicKey>>;
    /// The device that may write `position`.
    fn managing_at(&self, position: u64) -> Result<Option<PublicKey>>;
    /// The newest key generation announced, or 0.
    fn latest_generation(&self) -> Result<u64>;
    /// The position of the owner op that announced `generation`.
    #[cfg(test)]
    fn generation_position(&self, generation: u64) -> Result<Option<u64>>;
    /// Whether some generation was announced with `commitment`.
    fn is_announced(&self, commitment: &Commitment) -> Result<bool>;
    /// The op that took `position`.
    #[cfg(test)]
    fn position_origin(&self, position: u64) -> Result<Option<(PublicKey, u64)>>;
    /// The member's most recent add, unless an owner removed them since.
    fn owner_membership(&self, member: &PublicKey) -> Result<Option<Membership>>;
    /// The members no owner removed, the earliest added first (those added
    /// together by key): the order of succession.
    fn members_in_order(&self) -> Result<Vec<PublicKey>>;
}

/// What the owner log's rules read about people, as of an op's epoch.
pub(crate) trait People {
    /// Whether `key` can be named as a person.
    fn is_nameable(&self, key: &PublicKey) -> Result<bool>;
    /// The device that manages a channel handed to `person`: their first
    /// device if it is current, else their current device with the lowest
    /// key.
    fn designated_device(&self, person: &PublicKey) -> Result<PublicKey>;
}

/// An owner op, and the key it was sealed with.
#[derive(Clone, Copy)]
pub(crate) struct Writing<'a> {
    pub author: &'a PublicKey,
    /// The author's person as of the op's epoch.
    pub person: &'a PublicKey,
    pub generation: u64,
}

/// What an owner op changes in the chain's facts.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OwnerEffect {
    /// The op takes this position.
    Position(u64),
    /// `owner` owns the channel from `from_position` on, and `managing`,
    /// one of their devices, writes its owner ops; `devices` are where each
    /// of their devices' ownership starts.
    OwnerFrom {
        from_position: u64,
        owner: PublicKey,
        managing: PublicKey,
        devices: Vec<DeviceCut>,
    },
    /// Where the ownership that ends at `from_position` ends for each of the
    /// old owner's devices.
    OwnerUntil {
        from_position: u64,
        devices: Vec<DeviceCut>,
    },
    /// A key generation, announced by the op taking this effect's position.
    Generation { generation: u64, commitment: Commitment },
    /// `member`'s key device starts after `membership.after_seq`; their
    /// other devices after their cuts in `siblings`.
    Add {
        member: PublicKey,
        membership: Membership,
        siblings: Vec<DeviceCut>,
    },
    /// An owner ends `member`'s times that started before
    /// `before_generation`, after their key device's op `at_seq` and their
    /// other devices' cuts in `siblings`.
    Removal {
        member: PublicKey,
        at_seq: u64,
        before_generation: u64,
        siblings: Vec<DeviceCut>,
    },
}

/// The verdict on a creation of `channel`: only as its first position,
/// with its own key, by the creator its id names.
pub(crate) fn judge_creation(
    facts: &impl OwnerFacts,
    channel: &str,
    writing: Writing<'_>,
    op: &PrivateOp,
    key_commitment: &Commitment,
) -> Result<Verdict> {
    let PrivateOp::Create {
        name,
        commitment: announced,
        creator_siblings,
        members,
    } = op
    else {
        return Ok(Verdict::Void("not a creation"));
    };
    let has_bounded_lists =
        is_bounded_list(creator_siblings) && members.iter().all(|member| is_bounded_list(&member.siblings));
    Ok(if facts.next_position()? != 1 {
        Verdict::Void("the channel was already started")
    } else if writing.generation != 1 || key_commitment != announced {
        Verdict::Void("a channel must start with the key it announces")
    } else if members.len() > MAX_INITIAL_MEMBERS {
        Verdict::Void("too many first members")
    } else if names_someone_twice_or_the_creator(members, writing.person) {
        Verdict::Void("a member list naming someone twice, or the creator")
    } else if !has_bounded_lists {
        Verdict::Void("a device list too long, or naming a device twice")
    } else if !is_valid_channel_name(name) {
        Verdict::Void("invalid channel name")
    } else if !is_creator_of(channel, writing.author)
        || private_channel_id(writing.author, announced, name, creator_siblings, members)? != channel
    {
        Verdict::Void("a creation that doesn't match the channel's id")
    } else {
        Verdict::Apply
    })
}

fn names_someone_twice_or_the_creator(members: &[FirstMember], creator: &PublicKey) -> bool {
    let mut named: Vec<&PublicKey> = members.iter().map(|member| &member.invitee.member).collect();
    named.sort_unstable_by_key(|member| member.as_bytes());
    named.dedup();
    named.len() != members.len() || named.contains(&creator)
}

/// The verdict on an owner change other than a claim: it counts only as the
/// chain's next position, written by the device managing the channel, and
/// only if the change is allowed where the chain stands.
pub(crate) fn judge_owner_change(
    facts: &impl OwnerFacts,
    writing: Writing<'_>,
    position: u64,
    change: &OwnerChange,
) -> Result<Verdict> {
    if position != facts.next_position()? {
        return Ok(Verdict::Void("not the next position"));
    }
    if facts.managing_at(position)? != Some(*writing.author) {
        return Ok(Verdict::Void(NOT_MANAGING));
    }
    Ok(match change {
        OwnerChange::Add {
            invitee,
            from_generation,
            ..
        } => {
            if *from_generation != facts.latest_generation()? {
                Verdict::Void("an add from another key generation")
            } else if facts.owner_membership(&invitee.member)?.is_some() {
                Verdict::Void("they are already in the channel")
            } else {
                Verdict::Apply
            }
        }
        OwnerChange::Remove {
            member,
            generation,
            commitment,
            ..
        } => {
            if *generation != facts.latest_generation()? + 1 {
                Verdict::Void("not the next key generation")
            } else if facts.is_announced(commitment)? {
                Verdict::Void("a key announced before")
            } else if facts.owner_membership(member)?.is_none() {
                Verdict::Void("they aren't in the channel")
            } else {
                Verdict::Apply
            }
        }
        OwnerChange::Rotate {
            generation,
            commitment,
        } => {
            if *generation != facts.latest_generation()? + 1 {
                Verdict::Void("not the next key generation")
            } else if facts.is_announced(commitment)? {
                Verdict::Void("a key announced before")
            } else {
                Verdict::Apply
            }
        }
        OwnerChange::HandOver { to, .. } => {
            if to == writing.person || facts.owner_membership(to)?.is_none() {
                Verdict::Void("handed over to someone who isn't in the channel")
            } else {
                Verdict::Apply
            }
        }
        OwnerChange::Claim { .. } => Verdict::Void("a claim is judged as a succession"),
    })
}

/// The creator's person joining their channel: the writing device from
/// just before the creation, and the person's other devices from the cuts
/// the creation lists, their key device's as the add's own start. A key
/// device the creation doesn't list counts from its first op: nothing can
/// be sealed with the channel's first key before the creation.
fn creator_added(author: PublicKey, person: PublicKey, seq: u64, listed: &[DeviceCut]) -> OwnerEffect {
    let writer = DeviceCut {
        device: author,
        seq: seq - 1,
    };
    let (after_seq, siblings) = match author == person {
        true => (writer.seq, listed.to_vec()),
        false => (
            listed
                .iter()
                .find(|cut| cut.device == person)
                .map_or(0, |cut| cut.seq),
            std::iter::once(writer)
                .chain(listed.iter().copied().filter(|cut| cut.device != person))
                .collect(),
        ),
    };
    OwnerEffect::Add {
        member: person,
        membership: Membership {
            after_seq,
            from_generation: 1,
        },
        siblings,
    }
}

/// What an owner op the rules allowed changes, in order. A removal ends the
/// member's latest time even if the owner hadn't seen that far into their
/// log.
pub(crate) fn owner_effects(
    facts: &impl OwnerFacts,
    author: PublicKey,
    person: PublicKey,
    seq: u64,
    op: &PrivateOp,
    people: &impl People,
) -> Result<Vec<OwnerEffect>> {
    // The writing device's own ownership starts just before its op.
    let writer_and = |others: &[DeviceCut]| -> Vec<DeviceCut> {
        std::iter::once(DeviceCut {
            device: author,
            seq: seq - 1,
        })
        .chain(others.iter().copied())
        .collect()
    };
    let (position, change) = match op {
        PrivateOp::Create {
            commitment,
            creator_siblings,
            members,
            ..
        } => {
            let mut effects = vec![
                OwnerEffect::Position(1),
                OwnerEffect::OwnerFrom {
                    from_position: 1,
                    owner: person,
                    managing: author,
                    devices: writer_and(creator_siblings),
                },
                OwnerEffect::Generation {
                    generation: 1,
                    commitment: *commitment,
                },
                creator_added(author, person, seq, creator_siblings),
            ];
            for member in members {
                // A key that can't be named as a person adds nobody.
                if !people.is_nameable(&member.invitee.member)? {
                    continue;
                }
                effects.push(OwnerEffect::Add {
                    member: member.invitee.member,
                    membership: Membership {
                        after_seq: member.invitee.after_seq,
                        from_generation: 1,
                    },
                    siblings: member.siblings.clone(),
                });
            }
            return Ok(effects);
        }
        PrivateOp::Owner { position, change } => (*position, change),
        PrivateOp::OwnerDelete { .. }
        | PrivateOp::Leave { .. }
        | PrivateOp::Content(_)
        | PrivateOp::Joined => {
            bail!("not an owner op")
        }
    };
    Ok(match change {
        OwnerChange::Add { invitee, .. } if !people.is_nameable(&invitee.member)? => {
            vec![OwnerEffect::Position(position)]
        }
        OwnerChange::Add {
            invitee,
            from_generation,
            siblings,
        } => vec![
            OwnerEffect::Position(position),
            OwnerEffect::Add {
                member: invitee.member,
                membership: Membership {
                    after_seq: invitee.after_seq,
                    from_generation: *from_generation,
                },
                siblings: siblings.clone(),
            },
        ],
        OwnerChange::Remove {
            member,
            last_seq,
            generation,
            commitment,
            siblings,
        } => {
            let started_after = facts
                .owner_membership(member)?
                .map_or(0, |membership| membership.after_seq);
            vec![
                OwnerEffect::Position(position),
                OwnerEffect::Removal {
                    member: *member,
                    at_seq: (*last_seq).max(started_after),
                    before_generation: *generation,
                    siblings: siblings.clone(),
                },
                OwnerEffect::Generation {
                    generation: *generation,
                    commitment: *commitment,
                },
            ]
        }
        OwnerChange::Rotate {
            generation,
            commitment,
        } => vec![
            OwnerEffect::Position(position),
            OwnerEffect::Generation {
                generation: *generation,
                commitment: *commitment,
            },
        ],
        OwnerChange::HandOver {
            to,
            old_siblings,
            new_devices,
        } => {
            let old_devices = std::iter::once(DeviceCut { device: author, seq })
                .chain(old_siblings.iter().copied())
                .collect();
            vec![
                OwnerEffect::Position(position),
                OwnerEffect::OwnerUntil {
                    from_position: position + 1,
                    devices: old_devices,
                },
                OwnerEffect::OwnerFrom {
                    from_position: position + 1,
                    owner: *to,
                    managing: people.designated_device(to)?,
                    devices: new_devices.clone(),
                },
            ]
        }
        OwnerChange::Claim { siblings } => vec![
            OwnerEffect::Position(position),
            OwnerEffect::OwnerFrom {
                from_position: position + 1,
                owner: person,
                managing: author,
                devices: writer_and(siblings),
            },
        ],
    })
}

/// A chain's owner-log facts in memory: the same facts the store's tables
/// hold, built by the same effects.
#[cfg(test)]
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct OwnerLog {
    /// Each position, with the op that took it.
    positions: Vec<(u64, PublicKey, u64)>,
    /// From which position each owner, and their managing device, held it.
    owners: Vec<(u64, PublicKey, PublicKey)>,
    /// Each generation, its commitment, and the position that announced it.
    generations: Vec<(u64, Commitment, u64)>,
    /// Each add, with the position of the op that made it.
    adds: Vec<(PublicKey, Membership, u64)>,
    removals: Vec<(PublicKey, u64, u64)>,
}

#[cfg(test)]
impl OwnerLog {
    /// Records what the op `author`'s `seq` changed.
    pub(crate) fn apply(&mut self, author: &PublicKey, seq: u64, effects: &[OwnerEffect]) {
        let mut position = 0;
        for effect in effects {
            match effect {
                OwnerEffect::Position(taken) => {
                    position = *taken;
                    self.positions.push((*taken, *author, seq));
                }
                OwnerEffect::OwnerFrom {
                    from_position,
                    owner,
                    managing,
                    ..
                } => self.owners.push((*from_position, *owner, *managing)),
                OwnerEffect::OwnerUntil { .. } => {}
                OwnerEffect::Generation {
                    generation,
                    commitment,
                } => {
                    self.generations.push((*generation, *commitment, position));
                }
                OwnerEffect::Add {
                    member, membership, ..
                } => self.adds.push((*member, *membership, position)),
                OwnerEffect::Removal {
                    member,
                    at_seq,
                    before_generation,
                    ..
                } => self.removals.push((*member, *at_seq, *before_generation)),
            }
        }
    }

    /// Members whose time no owner ended, in the order they were added.
    pub(crate) fn members(&self) -> Vec<PublicKey> {
        let mut members: Vec<PublicKey> = Vec::new();
        for (member, ..) in &self.adds {
            if !members.contains(member) && self.owner_membership_of(member).is_some() {
                members.push(*member);
            }
        }
        members
    }

    fn owner_membership_of(&self, member: &PublicKey) -> Option<Membership> {
        self.open_adds_of(member)
            .map(|(_, membership, _)| *membership)
            .max_by_key(|membership| (membership.from_generation, membership.after_seq))
    }

    /// `member`'s adds that no owner's removal ended.
    fn open_adds_of<'a>(
        &'a self,
        member: &'a PublicKey,
    ) -> impl Iterator<Item = &'a (PublicKey, Membership, u64)> {
        self.adds.iter().filter(move |(added, membership, _)| {
            added == member
                && !self.removals.iter().any(|(removed, at_seq, before_generation)| {
                    removed == member
                        && membership.from_generation < *before_generation
                        && *at_seq >= membership.after_seq
                })
        })
    }

    /// The owner and managing device that hold `position`.
    fn holder_at(&self, position: u64) -> Option<&(u64, PublicKey, PublicKey)> {
        self.owners
            .iter()
            .filter(|(from_position, ..)| *from_position <= position)
            .max_by_key(|(from_position, ..)| *from_position)
    }
}

#[cfg(test)]
impl OwnerFacts for OwnerLog {
    fn next_position(&self) -> Result<u64> {
        Ok(self
            .positions
            .iter()
            .map(|(position, ..)| *position)
            .max()
            .unwrap_or(0)
            + 1)
    }

    fn owner_at(&self, position: u64) -> Result<Option<PublicKey>> {
        Ok(self.holder_at(position).map(|(_, owner, _)| *owner))
    }

    fn managing_at(&self, position: u64) -> Result<Option<PublicKey>> {
        Ok(self.holder_at(position).map(|(.., managing)| *managing))
    }

    fn latest_generation(&self) -> Result<u64> {
        Ok(self
            .generations
            .iter()
            .map(|(generation, ..)| *generation)
            .max()
            .unwrap_or(0))
    }

    fn generation_position(&self, generation: u64) -> Result<Option<u64>> {
        Ok(self
            .generations
            .iter()
            .find(|(announced, ..)| *announced == generation)
            .map(|(.., position)| *position))
    }

    fn is_announced(&self, commitment: &Commitment) -> Result<bool> {
        Ok(self
            .generations
            .iter()
            .any(|(_, announced, _)| announced == commitment))
    }

    fn position_origin(&self, position: u64) -> Result<Option<(PublicKey, u64)>> {
        Ok(self
            .positions
            .iter()
            .find(|(taken, ..)| *taken == position)
            .map(|(_, author, seq)| (*author, *seq)))
    }

    fn owner_membership(&self, member: &PublicKey) -> Result<Option<Membership>> {
        Ok(self.owner_membership_of(member))
    }

    fn members_in_order(&self) -> Result<Vec<PublicKey>> {
        let mut members: Vec<(u64, PublicKey)> = Vec::new();
        for (member, ..) in &self.adds {
            if members.iter().any(|(_, listed)| listed == member) {
                continue;
            }
            if let Some(earliest) = self.open_adds_of(member).map(|(.., position)| *position).min() {
                members.push((earliest, *member));
            }
        }
        members.sort_by_key(|(position, member)| (*position, *member.as_bytes()));
        Ok(members.into_iter().map(|(_, member)| member).collect())
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::private::{
        crypto::{commitment, new_channel_key},
        ops::{Invitee, MAX_LISTED_DEVICES},
    };

    struct Chain {
        log: OwnerLog,
        channel: String,
        /// The device that writes the owner's ops.
        managing: PublicKey,
        devices: Devices,
        seq: u64,
    }

    /// Everyone is nameable, and each person's designated device is the
    /// one `devices` names, or their first.
    #[derive(Default)]
    struct Devices {
        designated: Vec<(PublicKey, PublicKey)>,
    }

    impl People for Devices {
        fn is_nameable(&self, _: &PublicKey) -> Result<bool> {
            Ok(true)
        }

        fn designated_device(&self, person: &PublicKey) -> Result<PublicKey> {
            Ok(self
                .designated
                .iter()
                .find(|(named, _)| named == person)
                .map_or(*person, |(_, device)| *device))
        }
    }

    impl Chain {
        /// A channel `owner` created with `members`, at the owner's op 1.
        fn created(owner: PublicKey, members: &[PublicKey]) -> Self {
            Self::created_at(owner, members, 1)
        }

        /// A channel `owner` created with `members`, as the owner's op `seq`.
        fn created_at(owner: PublicKey, members: &[PublicKey], seq: u64) -> Self {
            let (channel, create, announced) = creation(owner, members);
            let mut chain = Chain {
                log: OwnerLog::default(),
                channel,
                managing: owner,
                devices: Devices::default(),
                seq: 0,
            };
            let writing = Writing {
                author: &owner,
                person: &owner,
                generation: 1,
            };
            let verdict = judge_creation(&chain.log, &chain.channel, writing, &create, &announced).unwrap();
            assert!(matches!(verdict, Verdict::Apply));
            chain.apply(owner, seq, &create);
            chain.seq = seq;
            chain
        }

        /// `author`'s next op, sealed with the newest key.
        fn next_writing<'a>(&self, author: &'a PublicKey) -> Writing<'a> {
            Writing {
                author,
                person: author,
                generation: self.log.latest_generation().unwrap(),
            }
        }

        fn judge_at(&self, author: PublicKey, position: u64, change: &OwnerChange) -> Verdict {
            judge_owner_change(&self.log, self.next_writing(&author), position, change).unwrap()
        }

        fn judge(&self, author: PublicKey, change: &OwnerChange) -> Verdict {
            self.judge_at(author, self.next(), change)
        }

        /// Judges `change` as the managing device's next op and applies it
        /// if allowed.
        fn write(&mut self, change: OwnerChange) -> Verdict {
            let managing = self.managing;
            let verdict = self.judge(managing, &change);
            if matches!(verdict, Verdict::Apply) {
                self.seq += 1;
                let new_owner = match &change {
                    OwnerChange::HandOver { to, .. } => Some(*to),
                    _ => None,
                };
                let op = PrivateOp::Owner {
                    position: self.next(),
                    change,
                };
                self.apply(managing, self.seq, &op);
                if let Some(to) = new_owner {
                    self.managing = self.devices.designated_device(&to).unwrap();
                }
            }
            verdict
        }

        fn apply(&mut self, author: PublicKey, seq: u64, op: &PrivateOp) {
            let effects = owner_effects(&self.log, author, author, seq, op, &self.devices).unwrap();
            self.log.apply(&author, seq, &effects);
        }

        fn next(&self) -> u64 {
            self.log.next_position().unwrap()
        }

        fn add(&self, member: PublicKey) -> OwnerChange {
            OwnerChange::Add {
                invitee: Invitee { member, after_seq: 0 },
                from_generation: self.log.latest_generation().unwrap(),
                siblings: Vec::new(),
            }
        }

        fn remove(&self, member: PublicKey) -> OwnerChange {
            removal(
                member,
                self.log.latest_generation().unwrap() + 1,
                commitment(&new_channel_key()),
            )
        }
    }

    fn removal(member: PublicKey, generation: u64, commitment: Commitment) -> OwnerChange {
        OwnerChange::Remove {
            member,
            last_seq: 0,
            generation,
            commitment,
            siblings: Vec::new(),
        }
    }

    fn rotation(generation: u64) -> OwnerChange {
        OwnerChange::Rotate {
            generation,
            commitment: commitment(&new_channel_key()),
        }
    }

    fn hand_over(to: PublicKey) -> OwnerChange {
        OwnerChange::HandOver {
            to,
            old_siblings: Vec::new(),
            new_devices: Vec::new(),
        }
    }

    /// A channel's id, its creation by `owner` with `members`, and the
    /// commitment of the key it announces.
    fn creation(owner: PublicKey, members: &[PublicKey]) -> (String, PrivateOp, Commitment) {
        let announced = commitment(&new_channel_key());
        let members: Vec<FirstMember> = members
            .iter()
            .map(|member| FirstMember {
                invitee: Invitee {
                    member: *member,
                    after_seq: 0,
                },
                siblings: Vec::new(),
            })
            .collect();
        let channel = private_channel_id(&owner, &announced, "plans", &[], &members).unwrap();
        let create = PrivateOp::Create {
            name: "plans".into(),
            commitment: announced,
            creator_siblings: Vec::new(),
            members,
        };
        (channel, create, announced)
    }

    fn keys<const N: usize>() -> [PublicKey; N] {
        std::array::from_fn(|_| SecretKey::generate().public())
    }

    #[test]
    fn a_chain_of_owner_ops_changes_owner_members_and_generations() {
        let [ada, bob, cyd] = keys();
        let mut chain = Chain::created(ada, &[bob]);
        assert_eq!(chain.log.members(), [ada, bob]);

        assert!(matches!(chain.write(chain.add(cyd)), Verdict::Apply));
        assert!(matches!(chain.write(chain.remove(bob)), Verdict::Apply));
        assert_eq!(chain.log.members(), [ada, cyd]);
        assert_eq!(chain.log.latest_generation().unwrap(), 2);
        assert_eq!(chain.log.generation_position(2).unwrap(), Some(3));

        let position = chain.next();
        assert!(matches!(chain.write(hand_over(cyd)), Verdict::Apply));
        assert_eq!(chain.log.owner_at(position).unwrap(), Some(ada));
        assert_eq!(chain.log.owner_at(position + 1).unwrap(), Some(cyd));
    }

    #[test]
    fn only_the_owner_of_the_next_position_counts() {
        let [ada, bob, cyd] = keys();
        let chain = Chain::created(ada, &[bob]);

        assert!(matches!(
            chain.judge(bob, &chain.add(cyd)),
            Verdict::Void(NOT_MANAGING)
        ));
        for off_the_end in [chain.next() + 1, 1] {
            assert!(matches!(
                chain.judge_at(ada, off_the_end, &rotation(2)),
                Verdict::Void("not the next position")
            ));
        }
    }

    #[test]
    fn changes_are_judged_where_the_chain_stands() {
        let [ada, bob, cyd] = keys();
        let mut chain = Chain::created(ada, &[bob]);

        assert!(matches!(
            chain.write(chain.add(bob)),
            Verdict::Void("they are already in the channel")
        ));
        assert!(matches!(
            chain.write(chain.remove(cyd)),
            Verdict::Void("they aren't in the channel")
        ));
        let stale_add = OwnerChange::Add {
            invitee: Invitee {
                member: cyd,
                after_seq: 0,
            },
            from_generation: 7,
            siblings: Vec::new(),
        };
        assert!(matches!(
            chain.write(stale_add),
            Verdict::Void("an add from another key generation")
        ));
        assert!(matches!(
            chain.write(hand_over(cyd)),
            Verdict::Void("handed over to someone who isn't in the channel")
        ));
    }

    /// A removal ends the member's latest time even when the owner hadn't
    /// seen that far into their log, and a later add starts a new one.
    #[test]
    fn a_removal_ends_the_latest_time_and_a_re_add_starts_a_new_one() {
        let [ada, bob] = keys();
        let mut chain = Chain::created(ada, &[bob]);
        assert!(matches!(chain.write(chain.remove(bob)), Verdict::Apply));
        assert_eq!(chain.log.owner_membership(&bob).unwrap(), None);

        assert!(matches!(chain.write(chain.add(bob)), Verdict::Apply));

        assert_eq!(
            chain.log.owner_membership(&bob).unwrap(),
            Some(Membership {
                after_seq: 0,
                from_generation: 2
            })
        );
    }

    #[test]
    fn a_creation_must_be_sealed_with_the_first_key_it_announces() {
        let [ada] = keys();
        let (channel, create, announced) = creation(ada, &[]);
        let sealed_as = |generation| Writing {
            author: &ada,
            person: &ada,
            generation,
        };
        let log = OwnerLog::default();

        let later_generation = judge_creation(&log, &channel, sealed_as(2), &create, &announced).unwrap();
        let other_key = commitment(&new_channel_key());
        let unmatched_key = judge_creation(&log, &channel, sealed_as(1), &create, &other_key).unwrap();

        for verdict in [later_generation, unmatched_key] {
            assert!(matches!(
                verdict,
                Verdict::Void("a channel must start with the key it announces")
            ));
        }
    }

    #[test]
    fn the_creators_time_starts_just_before_the_creation() {
        let [ada, bob] = keys();

        let chain = Chain::created_at(ada, &[bob], 5);

        assert_eq!(
            chain.log.owner_membership(&ada).unwrap(),
            Some(Membership {
                after_seq: 4,
                from_generation: 1
            })
        );
    }

    #[test]
    fn a_removal_must_start_exactly_the_next_generation() {
        let [ada, bob] = keys();
        let chain = Chain::created(ada, &[bob]);

        for generation in [1, 3] {
            let remove = removal(bob, generation, commitment(&new_channel_key()));
            assert!(matches!(
                chain.judge(ada, &remove),
                Verdict::Void("not the next key generation")
            ));
        }
    }

    #[test]
    fn an_owner_can_t_hand_over_to_themselves() {
        let [ada, bob] = keys();
        let chain = Chain::created(ada, &[bob]);

        assert!(matches!(
            chain.judge(ada, &hand_over(ada)),
            Verdict::Void("handed over to someone who isn't in the channel")
        ));
    }

    #[test]
    fn an_owners_other_device_doesnt_manage_their_channel() {
        let [ada, adas_phone, bob, cyd] = keys();
        let chain = Chain::created(ada, &[bob]);
        let from_the_phone = Writing {
            author: &adas_phone,
            person: &ada,
            generation: chain.log.latest_generation().unwrap(),
        };

        for change in [chain.add(cyd), hand_over(bob)] {
            let verdict = judge_owner_change(&chain.log, from_the_phone, chain.next(), &change).unwrap();
            assert!(matches!(verdict, Verdict::Void(NOT_MANAGING)));
        }
    }

    /// A hand-over makes the new owner's designated device the one that
    /// manages; their other devices don't.
    #[test]
    fn a_hand_over_passes_management_to_the_new_owners_designated_device() {
        let [ada, bob, bobs_phone, cyd] = keys();
        let mut chain = Chain::created(ada, &[bob]);
        chain.devices.designated.push((bob, bobs_phone));
        let position = chain.next();

        assert!(matches!(chain.write(hand_over(bob)), Verdict::Apply));

        assert_eq!(chain.log.owner_at(position + 1).unwrap(), Some(bob));
        assert_eq!(chain.log.managing_at(position + 1).unwrap(), Some(bobs_phone));
        for not_managing in [ada, bob] {
            assert!(matches!(
                chain.judge(not_managing, &chain.add(cyd)),
                Verdict::Void(NOT_MANAGING)
            ));
        }
        assert!(matches!(chain.write(chain.add(cyd)), Verdict::Apply));
    }

    /// A key's commitment is announced once: one announced again, under
    /// another number, would make which number it goes by depend on the
    /// lookup.
    #[test]
    fn a_key_can_t_be_announced_twice() {
        let [ada, bob] = keys();
        let mut chain = Chain::created(ada, &[bob]);
        let second = commitment(&new_channel_key());
        let rotate = |generation| OwnerChange::Rotate {
            generation,
            commitment: second,
        };
        assert!(matches!(chain.write(rotate(2)), Verdict::Apply));

        let first_again = removal(bob, 3, chain.log.generations[0].1);

        for repeat in [rotate(3), first_again] {
            assert!(matches!(
                chain.judge(ada, &repeat),
                Verdict::Void("a key announced before")
            ));
        }
    }

    /// The id commits to every device list, so nobody can start a channel
    /// listing other cuts than the ones its id was made from.
    #[test]
    fn a_creation_listing_other_devices_than_its_id_doesnt_count() {
        let [ada, adas_phone, bob, bobs_phone] = keys();
        let writing = Writing {
            author: &ada,
            person: &ada,
            generation: 1,
        };
        let phone_from = |device| DeviceCut { device, seq: 3 };
        let (channel, create, announced) = creation(ada, &[bob]);
        let PrivateOp::Create {
            name,
            commitment,
            members,
            ..
        } = create
        else {
            unreachable!("a creation")
        };
        let mut other_members = members.clone();
        other_members[0].siblings.push(phone_from(bobs_phone));
        let listing = |creator_siblings, members| PrivateOp::Create {
            name: name.clone(),
            commitment,
            creator_siblings,
            members,
        };

        for altered in [
            listing(vec![phone_from(adas_phone)], members.clone()),
            listing(Vec::new(), other_members),
        ] {
            let verdict =
                judge_creation(&OwnerLog::default(), &channel, writing, &altered, &announced).unwrap();
            assert!(matches!(
                verdict,
                Verdict::Void("a creation that doesn't match the channel's id")
            ));
        }
    }

    /// A forger can make an id for any lists, so the bounds are checked on
    /// the creation itself.
    #[test]
    fn a_creation_past_its_bounds_doesnt_count() {
        let [ada] = keys();
        let too_many: Vec<PublicKey> = (0..=MAX_INITIAL_MEMBERS)
            .map(|_| SecretKey::generate().public())
            .collect();
        let cut = |device| DeviceCut { device, seq: 0 };
        let phone = SecretKey::generate().public();
        let too_long: Vec<DeviceCut> = (0..=MAX_LISTED_DEVICES)
            .map(|_| cut(SecretKey::generate().public()))
            .collect();
        let writing = Writing {
            author: &ada,
            person: &ada,
            generation: 1,
        };
        let listing = |creator_siblings: Vec<DeviceCut>, members_siblings: Vec<DeviceCut>| {
            let (_, create, announced) = creation(ada, &keys::<1>());
            let PrivateOp::Create {
                name, mut members, ..
            } = create
            else {
                unreachable!("a creation")
            };
            members[0].siblings = members_siblings;
            let channel = private_channel_id(&ada, &announced, &name, &creator_siblings, &members).unwrap();
            let create = PrivateOp::Create {
                name,
                commitment: announced,
                creator_siblings,
                members,
            };
            (channel, create, announced)
        };

        let (channel, create, announced) = creation(ada, &too_many);
        let verdict = judge_creation(&OwnerLog::default(), &channel, writing, &create, &announced).unwrap();
        assert!(matches!(verdict, Verdict::Void("too many first members")));
        for (creator_siblings, members_siblings) in [
            (too_long.clone(), Vec::new()),
            (Vec::new(), too_long),
            (vec![cut(phone), cut(phone)], Vec::new()),
            (Vec::new(), vec![cut(phone), cut(phone)]),
        ] {
            let (channel, create, announced) = listing(creator_siblings, members_siblings);
            let verdict =
                judge_creation(&OwnerLog::default(), &channel, writing, &create, &announced).unwrap();
            assert!(matches!(
                verdict,
                Verdict::Void("a device list too long, or naming a device twice")
            ));
        }
    }

    #[test]
    fn a_creation_naming_someone_twice_or_the_creator_doesnt_count() {
        let [ada, bob] = keys();
        for named in [[bob, bob], [bob, ada]] {
            let (channel, create, announced) = creation(ada, &named);
            let writing = Writing {
                author: &ada,
                person: &ada,
                generation: 1,
            };

            let verdict =
                judge_creation(&OwnerLog::default(), &channel, writing, &create, &announced).unwrap();

            assert!(matches!(
                verdict,
                Verdict::Void("a member list naming someone twice, or the creator")
            ));
        }
    }
}
