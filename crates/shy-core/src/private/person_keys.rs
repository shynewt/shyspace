//! A person's key after one of their devices is removed: the removed device
//! holds every person secret so far, so a remaining device makes a new key
//! (`PersonKey`) and wraps its secret to each remaining sibling. Granters
//! seal to the counted one (`Store::counted_person_key`); every person key
//! written counts as the person's, so its secret reaches every sibling, and
//! a grant sealed to one that lost a race still opens.

use anyhow::Result;
use iroh::PublicKey;
use zeroize::Zeroizing;

use super::{
    crypto::{Handing, SealingKeyPair, is_valid_sealing_public_key, new_sealing_key_pair, sealing_key_name},
    person_secrets::{SecretsWrap, are_bounded, seal_secrets},
};
use crate::{
    ops::{Op, VerifiedOp, now_ms, rule_violation},
    storage::{Applied, ApplyContext, SecretKind, Store},
    views::PresenceState,
    workspace::{OpMaker, Workspace},
};

impl Store {
    /// Records a person key written by a device of its person after one of
    /// their devices was removed, and takes its secret if it was wrapped to
    /// this device.
    pub(crate) fn apply_person_key(
        &self,
        verified: &VerifiedOp,
        public: &[u8],
        wraps: &[SecretsWrap],
        context: ApplyContext<'_>,
    ) -> Result<Applied> {
        let name = sealing_key_name(public);
        let names_only_itself = wraps.iter().all(|wrap| wrap.keys == [name]);
        if !is_valid_sealing_public_key(public) || !are_bounded(wraps) || !names_only_itself {
            return Err(rule_violation("a person key past its limits, or malformed"));
        }
        let person = self.person_at(&verified.author, verified.epoch)?;
        let follows_a_removal = self
            .device_removal_epochs(&person)?
            .first()
            .is_some_and(|removal| *removal <= verified.epoch);
        if !follows_a_removal {
            return Err(rule_violation(
                "a person key before any of the person's devices was removed",
            ));
        }
        self.put_person_key(&person, public, &verified.author, verified.seq, verified.epoch)?;
        self.record_person_public(&person, public)?;
        // Before this op's own wraps are recorded: it isn't stored yet.
        self.reopen_secrets_naming(&person, public, context)?;
        let origin = (&verified.author, verified.seq);
        self.record_secret_given(&verified.author, &name, origin)?;
        for wrap in wraps {
            if self.person_of(&wrap.receiver)? != person {
                continue;
            }
            self.record_secret_given(&wrap.receiver, &name, origin)?;
            if wrap.receiver == context.me
                && self.take_person_secrets(&verified.author, &person, wrap, context)?
            {
                self.owe_view_rebuild()?;
            }
        }
        Ok(Applied::default())
    }
}

impl Workspace {
    /// After one of this person's devices was removed, and until some
    /// device of theirs wrote a new person key, the first of their current
    /// devices that seems online writes one.
    pub(crate) fn write_person_key_if_owed(&self) -> Result<()> {
        let (me, person) = (self.me(), self.my_person());
        {
            let state = self.state();
            if !state.mls.is_active() || state.store.has_person_key_since_latest_removal(&person)? {
                return Ok(());
            }
        }
        let siblings = self.siblings_to_hand_to()?;
        if !self.is_first_in_line(&siblings)? {
            return Ok(());
        }
        let pair = new_sealing_key_pair()?;
        let wraps = {
            let state = self.state();
            let handing = Handing {
                workspace_id: &self.inner.config.workspace_id,
                writer: &me,
                person: &person,
            };
            let mut wraps = Vec::new();
            for sibling in &siblings {
                if let Some(receiver_key) = state.store.device_key_of(sibling)? {
                    wraps.push(seal_secrets(handing, *sibling, &receiver_key, &[&pair])?);
                }
            }
            wraps
        };
        self.write_together(vec![person_key_maker(pair, wraps)])
    }

    /// Whether this device goes first, among itself and `siblings`, for a
    /// duty: the lowest key among those that seem online.
    fn is_first_in_line(&self, siblings: &[PublicKey]) -> Result<bool> {
        let me = self.me();
        let now = now_ms()?;
        let lowest_online_sibling = siblings
            .iter()
            .filter(|sibling| self.presence_of(sibling, now) != PresenceState::Unreachable)
            .min_by_key(|sibling| *sibling.as_bytes());
        Ok(lowest_online_sibling.is_none_or(|sibling| me.as_bytes() < sibling.as_bytes()))
    }
}

/// Keeps the new secret together with the op announcing it: a write that
/// fails leaves no secret nobody else knows of.
fn person_key_maker(pair: SealingKeyPair, wraps: Vec<SecretsWrap>) -> OpMaker<'static> {
    Box::new(move |store: &Store, _| {
        let public = pair.public.clone();
        let kept = SealingKeyPair {
            secret: Zeroizing::new(pair.secret.to_vec()),
            public: pair.public,
        };
        store.put_sealing_secret(&kept, SecretKind::Person)?;
        Ok(Op::PersonKey { public, wraps }.into())
    })
}
