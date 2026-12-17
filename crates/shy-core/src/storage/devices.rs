//! Which person each linked device belongs to, and the rules every device
//! applies to decide whether a commit's device certificate counts. A device
//! without a row is its own person.

use anyhow::{Context, Result, ensure};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{Store, to_public_key};
use crate::{
    membership::{
        commit,
        device::{CarriedCertificate, DeviceCertificate, DeviceRecord, ensure_rules_followed},
    },
    signing::SignerId,
};

/// Where a device row came from: a commit this device followed, or the
/// admin's grant when this device joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceSource {
    Commit,
    Grant,
}

/// At most this many of a person's devices are members at once.
pub(crate) const MAX_DEVICES_PER_PERSON: usize = 5;
/// A certificate signed in epoch `e` counts in commits leaving `e` to
/// `e + 4`, and never after: it can't be taken back, so it goes stale.
pub(crate) const CERTIFICATE_LIFETIME_EPOCHS: u64 = 4;
const JOINED_EPOCH_META: &str = "joined_epoch";

impl Store {
    /// The person `device` spoke for in `epoch`.
    pub fn person_at(&self, device: &PublicKey, epoch: u64) -> Result<PublicKey> {
        let person: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT person FROM devices WHERE device = ? AND added_epoch <= ?",
                params![device.as_bytes(), epoch],
                |row| row.get(0),
            )
            .optional()?;
        person.map_or(Ok(*device), to_public_key)
    }

    /// The people `current_devices` belong to: a person is current while any
    /// of their devices that was never removed is.
    pub fn current_people(&self, current_devices: &[PublicKey]) -> Result<Vec<PublicKey>> {
        let mut people = Vec::new();
        for device in current_devices {
            if self.was_removed(device)? {
                continue;
            }
            let person = self.person_of(device)?;
            if !people.contains(&person) {
                people.push(person);
            }
        }
        Ok(people)
    }

    /// The person `device` belongs to, as far as this device knows now.
    pub fn person_of(&self, device: &PublicKey) -> Result<PublicKey> {
        let person: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT person FROM devices WHERE device = ?",
                [device.as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        person.map_or(Ok(*device), to_public_key)
    }

    /// The person's first device and every device linked to them, members
    /// or not.
    pub fn devices_of(&self, person: &PublicKey) -> Result<Vec<PublicKey>> {
        let mut statement = self
            .db
            .prepare("SELECT device FROM devices WHERE person = ? ORDER BY added_epoch, device")?;
        let linked = statement.query_map([person.as_bytes()], |row| row.get::<_, Vec<u8>>(0))?;
        std::iter::once(Ok(*person))
            .chain(linked.map(|bytes| to_public_key(bytes?)))
            .collect()
    }

    /// `person`'s devices among `current` that were never removed.
    pub fn current_devices_of(&self, person: &PublicKey, current: &[PublicKey]) -> Result<Vec<PublicKey>> {
        let mut devices = Vec::new();
        for device in self.devices_of(person)? {
            if current.contains(&device) && !self.was_removed(&device)? {
                devices.push(device);
            }
        }
        Ok(devices)
    }

    /// Whether `device` was removed once: its log is frozen, or its
    /// membership stops before the latest epoch, even if it starts again.
    /// The freeze is the admin's app's to make, the gap isn't. Only an
    /// admin's app that skips its own checks lets such a key in again, and
    /// then it counts as nobody's current device.
    pub fn was_removed(&self, device: &PublicKey) -> Result<bool> {
        if self.frozen_last_seq(device)?.is_some() {
            return Ok(true);
        }
        self.has_membership_gap(device)
    }

    /// When this device recorded `device` as linked; `None` for a person's
    /// first device, or one recorded from a grant (`added_ms` 0).
    pub fn device_linked_ms(&self, device: &PublicKey) -> Result<Option<i64>> {
        let added: Option<i64> = self
            .db
            .query_row(
                "SELECT added_ms FROM devices WHERE device = ?",
                [device.as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(added.filter(|added_ms| *added_ms > 0))
    }

    /// The devices `voucher` vouched for.
    pub fn devices_vouched_by(&self, voucher: &PublicKey) -> Result<Vec<PublicKey>> {
        let mut statement = self
            .db
            .prepare("SELECT device FROM devices WHERE voucher = ? ORDER BY added_epoch, device")?;
        let devices = statement.query_map([voucher.as_bytes()], |row| row.get::<_, Vec<u8>>(0))?;
        devices.map(|bytes| to_public_key(bytes?)).collect()
    }

    /// Records that a device is its person's from `record.added_epoch` on.
    /// Putting the same record again changes nothing; a different one for
    /// the same device is refused, as a device's person never changes.
    pub fn put_device(&self, record: &DeviceRecord, source: DeviceSource, added_ms: i64) -> Result<()> {
        let certificate = &record.certificate;
        let stored: Option<(Vec<u8>, u64)> = self
            .db
            .query_row(
                "SELECT certificate, added_epoch FROM devices WHERE device = ?",
                [certificate.device.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((stored_certificate, added_epoch)) = stored {
            ensure!(
                stored_certificate == certificate.to_bytes()? && added_epoch == record.added_epoch,
                "this device is already recorded as someone's, from another certificate or epoch"
            );
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO devices (device, person, voucher, certificate, added_epoch, from_grant, added_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                certificate.device.as_bytes(),
                certificate.person.as_bytes(),
                certificate.voucher.as_bytes(),
                certificate.to_bytes()?,
                record.added_epoch,
                source == DeviceSource::Grant,
                added_ms
            ],
        )?;
        Ok(())
    }

    /// Every device `device` vouched for, directly or through a device it
    /// vouched for: what should go with it when it is stolen.
    pub fn devices_vouched_through(&self, device: &PublicKey) -> Result<Vec<PublicKey>> {
        let mut statement = self
            .db
            .prepare("SELECT device FROM devices WHERE voucher = ? ORDER BY added_epoch, device")?;
        let mut found: Vec<PublicKey> = Vec::new();
        let mut to_visit = vec![*device];
        while let Some(voucher) = to_visit.pop() {
            let vouched = statement
                .query_map([voucher.as_bytes()], |row| row.get::<_, Vec<u8>>(0))?
                .map(|row| to_public_key(row?))
                .collect::<Result<Vec<_>>>()?;
            for linked in vouched {
                if linked != *device && !found.contains(&linked) {
                    found.push(linked);
                    to_visit.push(linked);
                }
            }
        }
        Ok(found)
    }

    /// How many of `person`'s devices this device recorded linking at or
    /// after `since_ms`, removed ones included.
    pub fn links_since(&self, person: &PublicKey, since_ms: i64) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM devices WHERE person = ? AND added_ms >= ?",
            params![person.as_bytes(), since_ms],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count)?)
    }

    /// Whether `key` was a device linked to someone else as of `epoch`.
    pub fn is_linked_device_at(&self, key: &PublicKey, epoch: u64) -> Result<bool> {
        Ok(self.person_at(key, epoch)? != *key)
    }

    /// Whether any device of `person` was a member in `epoch`.
    pub fn was_person_member_at(&self, epoch: u64, person: &PublicKey) -> Result<bool> {
        for device in self.devices_of(person)? {
            if self.was_counted_member_at(epoch, &device)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The device that manages a private channel handed to `person` in
    /// `epoch`: their first device if it was a member then, else their
    /// device with the lowest key that was. Every member works it out the
    /// same way from the epochs' members.
    pub fn designated_device_at(&self, person: &PublicKey, epoch: u64) -> Result<PublicKey> {
        self.designated_device_if_any_at(person, epoch)?
            .context("a person with no device in the workspace can't manage a channel")
    }

    /// Like `designated_device_at`, or None if `person` had no device
    /// among the members in `epoch`.
    pub fn designated_device_if_any_at(&self, person: &PublicKey, epoch: u64) -> Result<Option<PublicKey>> {
        let mut current = Vec::new();
        for device in self.devices_of(person)? {
            if self.was_counted_member_at(epoch, &device)? {
                current.push(device);
            }
        }
        if current.contains(person) {
            return Ok(Some(*person));
        }
        Ok(current.into_iter().min_by_key(|device| *device.as_bytes()))
    }

    /// Whether `device` was a member in `epoch`, before it was first
    /// removed: a removed key let in again counts as nobody's device. This
    /// answer for an epoch doesn't change as later epochs arrive.
    fn was_counted_member_at(&self, epoch: u64, device: &PublicKey) -> Result<bool> {
        Ok(self.was_member_at(epoch, device)?
            && self.first_membership_end(device)?.is_some_and(|end| epoch <= end))
    }

    /// The epochs in which one of `person`'s devices was first removed,
    /// earliest first.
    pub fn device_removal_epochs(&self, person: &PublicKey) -> Result<Vec<u64>> {
        let Some(latest) = self.latest_epoch()? else {
            return Ok(Vec::new());
        };
        let mut removals = Vec::new();
        for device in self.devices_of(person)? {
            if let Some(last) = self.first_membership_end(&device)?
                && last < latest
            {
                removals.push(last + 1);
            }
        }
        removals.sort_unstable();
        removals.dedup();
        Ok(removals)
    }

    /// Whether `key` can be named as a person in an op of `epoch` (an add, a
    /// creation, a DM's members): it belonged to the workspace in some epoch
    /// up to then, and wasn't a linked device by then. Ops name people, so a
    /// linked device's own key names no one.
    pub fn is_nameable_at(&self, key: &PublicKey, epoch: u64) -> Result<bool> {
        Ok(self.exists(
            "SELECT 1 FROM epoch_members WHERE member = ? AND epoch <= ? LIMIT 1",
            params![key.as_bytes(), epoch],
        )? && !self.is_linked_device_at(key, epoch)?)
    }

    /// Notes the epoch this device joined at (or created the workspace in).
    pub fn record_joined_epoch(&self, epoch: u64) -> Result<()> {
        self.set_meta(JOINED_EPOCH_META, &epoch.to_le_bytes())
    }

    /// The epoch this device joined at, or made the workspace at.
    fn joined_epoch(&self) -> Result<u64> {
        let bytes = self
            .meta(JOINED_EPOCH_META)?
            .context("this device kept no record of the epoch it joined at")?;
        let bytes: [u8; 8] = bytes.as_slice().try_into().context("a damaged joined epoch")?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Counts again, oldest first, the certificates of every commit this
    /// device followed, keeping the rows it got from the grant: the map is a
    /// function of those two, so this repairs a damaged one.
    pub fn recompute_device_map(&self, workspace_id: &str, admin: &PublicKey) -> Result<()> {
        self.atomically(|store| {
            let mut added_ms = std::collections::HashMap::new();
            {
                let mut statement = store
                    .db
                    .prepare("SELECT device, added_ms FROM devices WHERE from_grant = 0")?;
                let rows =
                    statement.query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)))?;
                for row in rows {
                    let (device, ms) = row?;
                    added_ms.insert(device, ms);
                }
            }
            store.db.execute("DELETE FROM devices WHERE from_grant = 0", [])?;
            // The grant's rows stand for every commit before the join.
            let joined_epoch = store.joined_epoch()?;
            for (from_epoch, signed) in store.commit_records()? {
                if from_epoch < joined_epoch {
                    continue;
                }
                let Some(to_epoch) = from_epoch.checked_add(1) else {
                    continue;
                };
                let members_after = store
                    .epoch_members(to_epoch)?
                    .iter()
                    .map(|member| store.credential_signer(member))
                    .collect::<Result<Vec<_>>>()?;
                let Some(from_epoch_key) = store.epoch_key(from_epoch)? else {
                    continue;
                };
                // Only commits this device followed: it knows both epochs.
                if members_after.is_empty() || store.epoch_members(from_epoch)?.is_empty() {
                    continue;
                }
                let verified = commit::verify(&signed, from_epoch, &store.credential_signer(admin)?)?;
                let certificates = verified.certificates(from_epoch, &from_epoch_key)?;
                for record in store.count_certificates(
                    verified.rules,
                    workspace_id,
                    from_epoch,
                    &members_after,
                    &certificates,
                )? {
                    // A row that was missing keeps no link time; it only
                    // feeds the admin's rate limit.
                    let ms = added_ms
                        .get(record.certificate.device.as_bytes().as_slice())
                        .copied()
                        .unwrap_or_default();
                    store.put_device(&record, DeviceSource::Commit, ms)?;
                }
            }
            Ok(())
        })
    }

    /// Every device row, oldest link first.
    pub fn device_records(&self) -> Result<Vec<DeviceRecord>> {
        let mut statement = self
            .db
            .prepare("SELECT certificate, added_epoch FROM devices ORDER BY added_epoch, device")?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, u64>(1)?)))?;
        rows.map(|row| {
            let (certificate, added_epoch) = row?;
            Ok(DeviceRecord {
                certificate: DeviceCertificate::from_bytes(&certificate)
                    .context("a stored device certificate is damaged")?,
                added_epoch,
            })
        })
        .collect()
    }

    /// Which of a commit's certificates count, under the device rules it was
    /// made under, for the commit that moves from `from_epoch` to the epoch
    /// whose members are `members_after`, as the tree names them. One that
    /// doesn't count leaves its device its own person; the commit is
    /// followed either way.
    ///
    /// A certificate counts only in a commit that adds exactly one leaf, so
    /// at most one does. Certificates naming no added leaf are dropped
    /// before any signature is checked, and only the first naming it is
    /// looked at, so every device does the same, bounded work.
    pub fn count_certificates(
        &self,
        rules: u32,
        workspace_id: &str,
        from_epoch: u64,
        members_after: &[SignerId],
        certificates: &[CarriedCertificate],
    ) -> Result<Vec<DeviceRecord>> {
        ensure_rules_followed(rules)?;
        // Only the epoch left is checked here; the member history of earlier
        // epochs, which check 3 reads, is taken as complete.
        let members_before = self.epoch_members(from_epoch)?;
        ensure!(
            !members_before.is_empty(),
            "the members of epoch {from_epoch} aren't known, so its commit's devices can't be checked"
        );
        let keys_after: Vec<PublicKey> = members_after.iter().map(|member| member.ed25519).collect();
        let is_any_key_twice = keys_after
            .iter()
            .enumerate()
            .any(|(index, member)| keys_after[..index].contains(member));
        if is_any_key_twice {
            return Ok(Vec::new());
        }
        let added: Vec<&SignerId> = members_after
            .iter()
            .filter(|member| !members_before.contains(&member.ed25519))
            .collect();
        let [added] = added.as_slice() else {
            return Ok(Vec::new());
        };
        let Some(carried) = certificates
            .iter()
            .find(|carried| carried.certificate.device == added.ed25519)
        else {
            return Ok(Vec::new());
        };
        let counts = self.certificate_counts(
            workspace_id,
            from_epoch,
            &members_before,
            members_after,
            added,
            carried,
        )?;
        Ok(if counts {
            vec![DeviceRecord {
                certificate: carried.certificate.clone(),
                added_epoch: from_epoch.checked_add(1).context("no epoch after the last one")?,
            }]
        } else {
            Vec::new()
        })
    }

    /// Checks 1 and 3 to 6 for the one certificate naming the added leaf:
    /// both of its key hashes must be the pins the tree gives the voucher
    /// and the device, and both whole signatures must verify.
    fn certificate_counts(
        &self,
        workspace_id: &str,
        from_epoch: u64,
        members_before: &[PublicKey],
        members_after: &[SignerId],
        added: &SignerId,
        carried: &CarriedCertificate,
    ) -> Result<bool> {
        let certificate = &carried.certificate;
        let is_voucher_pinned = members_after.iter().any(|member| {
            member.ed25519 == certificate.voucher && member.key_hash == certificate.voucher_key_hash
        });
        if !is_voucher_pinned || added.key_hash != certificate.device_key_hash {
            return Ok(false);
        }
        if carried.verify(workspace_id).is_err() {
            return Ok(false);
        }
        let DeviceCertificate {
            person,
            device,
            voucher,
            ..
        } = certificate;
        let was_member_before = self.exists(
            "SELECT 1 FROM epoch_members WHERE member = ? AND epoch <= ? LIMIT 1",
            params![device.as_bytes(), from_epoch],
        )?;
        // Rows from earlier commits only, so counting this commit again finds
        // the same answer after its own row was written.
        let has_person = self.exists(
            "SELECT 1 FROM devices WHERE device = ? AND added_epoch <= ?",
            params![device.as_bytes(), from_epoch],
        )?;
        if was_member_before || has_person {
            return Ok(false);
        }
        let can_vouch = members_before.contains(voucher)
            && members_after.iter().any(|member| member.ed25519 == *voucher)
            && self.person_at(voucher, from_epoch)? == *person;
        let is_fresh =
            certificate.epoch <= from_epoch && from_epoch - certificate.epoch <= CERTIFICATE_LIFETIME_EPOCHS;
        if !can_vouch || !is_fresh {
            return Ok(false);
        }
        // The map before this commit, as the digest uses.
        let mut siblings: usize = 0;
        for member in members_after.iter().filter(|member| member.ed25519 != *device) {
            if self.person_at(&member.ed25519, from_epoch)? == *person {
                siblings = siblings.saturating_add(1);
            }
        }
        Ok(siblings < MAX_DEVICES_PER_PERSON)
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::membership::device::{DEVICE_RULES, OLDEST_DEVICE_RULES, VERIFIED, accept};
    use crate::signing::SigningKeys;
    use crate::storage::TEST_DB_KEY;

    thread_local! {
        static PINS: std::cell::RefCell<std::collections::HashMap<PublicKey, SignerId>> =
            std::cell::RefCell::default();
    }

    /// A fresh key, whose pin [`pinned`] knows.
    fn key() -> SecretKey {
        let key = SecretKey::generate();
        let signer = SigningKeys::derive(&key).unwrap().signer_id();
        PINS.with(|pins| pins.borrow_mut().insert(key.public(), signer));
        key
    }

    /// The members as an MLS tree pins them.
    fn pinned(members: &[PublicKey]) -> Vec<SignerId> {
        PINS.with(|pins| members.iter().map(|member| pins.borrow()[member]).collect())
    }

    /// `carried` with its certificate changed by `change`.
    fn altered(
        carried: &CarriedCertificate,
        change: impl FnOnce(&mut DeviceCertificate),
    ) -> CarriedCertificate {
        let mut altered = carried.clone();
        change(&mut altered.certificate);
        altered
    }

    const WORKSPACE: &str = "workspace-1";

    struct World {
        store: Store,
        _dir: tempfile::TempDir,
        admin: SecretKey,
        ada: SecretKey,
    }

    fn world() -> World {
        let world = world_without_epochs();
        world.epoch(1, &[world.admin.public(), world.ada.public()]);
        world
    }

    fn world_without_epochs() -> World {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        World {
            store,
            _dir: dir,
            admin: key(),
            ada: key(),
        }
    }

    impl World {
        fn epoch(&self, epoch: u64, members: &[PublicKey]) {
            self.store.put_epoch(epoch, &[epoch as u8; 32], members).unwrap();
        }

        fn members(&self, epoch: u64) -> Vec<PublicKey> {
            self.store.epoch_members(epoch).unwrap()
        }

        fn count(
            &self,
            from_epoch: u64,
            members_after: &[PublicKey],
            certificates: &[CarriedCertificate],
        ) -> usize {
            self.store
                .count_certificates(
                    DEVICE_RULES,
                    WORKSPACE,
                    from_epoch,
                    &pinned(members_after),
                    certificates,
                )
                .unwrap()
                .len()
        }

        /// Links `device` to `person` as a followed commit into `epoch` would.
        fn put(&self, voucher: &SecretKey, person: &SecretKey, device: &SecretKey, epoch: u64) {
            let record = DeviceRecord {
                certificate: certificate(voucher, &person.public(), device, epoch - 1).certificate,
                added_epoch: epoch,
            };
            self.store.put_device(&record, DeviceSource::Commit, 1).unwrap();
        }
    }

    fn certificate(
        voucher: &SecretKey,
        person: &PublicKey,
        device: &SecretKey,
        epoch: u64,
    ) -> CarriedCertificate {
        let acceptance = accept(device, WORKSPACE, person).unwrap();
        DeviceCertificate::vouch(voucher, WORKSPACE, *person, device.public(), epoch, acceptance).unwrap()
    }

    fn with(members: &[PublicKey], added: &[PublicKey]) -> Vec<PublicKey> {
        members.iter().chain(added).copied().collect()
    }

    /// An edit sealed before the phone was linked gets the same verdict
    /// whether a member followed the link's commit before judging it or not.
    #[test]
    fn ownership_through_a_device_counts_only_from_the_epoch_it_was_linked() {
        let world = world();
        let phone = key();
        let edit = crate::ops::Op::MessageEdit {
            id: crate::ops::new_owned_id(&phone.public()),
            text: "changed".into(),
        };
        let (ada, admin) = (world.ada.public(), world.admin.public());
        let may_edit = |epoch| world.store.is_permitted(&edit, &ada, epoch, &admin).unwrap();

        assert!(!may_edit(4), "before the phone's row arrived");
        world.put(&world.ada, &world.ada, &phone, 5);
        assert!(
            !may_edit(4),
            "after it arrived, for an edit sealed before the link"
        );
        assert!(may_edit(5), "from the link on");
    }

    #[test]
    fn the_devices_a_device_vouched_for_are_found_through_every_link() {
        let world = world();
        let (phone, tablet, watch, other) = (key(), key(), key(), key());
        world.put(&world.ada, &world.ada, &phone, 2);
        world.put(&phone, &world.ada, &tablet, 3);
        world.put(&tablet, &world.ada, &watch, 4);
        world.put(&world.ada, &world.ada, &other, 5);

        let mut found = world.store.devices_vouched_through(&phone.public()).unwrap();
        found.sort_unstable();
        let mut expected = vec![tablet.public(), watch.public()];
        expected.sort_unstable();

        assert_eq!(found, expected);
    }

    /// A person's first device manages for them while it is a member, even
    /// with a higher key than another of theirs; without it, the device with
    /// the lowest key does.
    #[test]
    fn the_designated_device_is_the_first_one_while_a_member_then_the_lowest_key() {
        let world = world();
        let mut keys = [key(), key(), key()];
        keys.sort_unstable_by_key(|key| *key.public().as_bytes());
        let [lower, first, higher] = keys;
        let (admin, ada) = (world.admin.public(), world.ada.public());
        world.epoch(2, &[admin, ada, first.public()]);
        world.put(&first, &first, &lower, 3);
        world.put(&first, &first, &higher, 3);
        world.epoch(3, &[admin, ada, first.public(), lower.public(), higher.public()]);
        world.epoch(4, &[admin, ada, lower.public(), higher.public()]);

        let designated = |epoch| world.store.designated_device_at(&first.public(), epoch).unwrap();
        assert_eq!(designated(3), first.public());
        assert_eq!(designated(4), lower.public());
    }

    /// A removed device let in again (only an admin's app skipping its
    /// checks does that) neither keeps its person in nor manages for them.
    #[test]
    fn a_removed_device_let_in_again_counts_for_its_person_in_no_later_epoch() {
        let world = world();
        let phone = key();
        let (admin, ada) = (world.admin.public(), world.ada.public());
        world.put(&world.ada, &world.ada, &phone, 2);
        world.epoch(2, &[admin, ada, phone.public()]);
        world.epoch(3, &[admin]);
        world.epoch(4, &[admin, phone.public()]);

        assert!(world.store.was_person_member_at(2, &ada).unwrap());
        assert!(!world.store.was_person_member_at(4, &ada).unwrap());
        assert_eq!(world.store.designated_device_if_any_at(&ada, 4).unwrap(), None);
        assert_eq!(world.store.device_removal_epochs(&ada).unwrap(), vec![3]);
    }

    #[test]
    fn a_device_without_a_row_is_its_own_person() {
        let world = world();
        let ada = world.ada.public();
        assert_eq!(world.store.person_at(&ada, 1).unwrap(), ada);
        assert_eq!(world.store.person_of(&ada).unwrap(), ada);
        assert_eq!(world.store.devices_of(&ada).unwrap(), vec![ada]);
    }

    #[test]
    fn a_device_counts_as_its_persons_only_from_the_epoch_it_was_added() {
        let world = world();
        let phone = key();
        world.put(&world.ada, &world.ada, &phone, 5);
        let ada = world.ada.public();

        assert_eq!(world.store.person_at(&phone.public(), 4).unwrap(), phone.public());
        assert_eq!(world.store.person_at(&phone.public(), 5).unwrap(), ada);
        assert_eq!(world.store.person_at(&phone.public(), 9).unwrap(), ada);
        assert_eq!(world.store.person_of(&phone.public()).unwrap(), ada);
        assert_eq!(world.store.devices_of(&ada).unwrap(), vec![ada, phone.public()]);
    }

    #[test]
    fn a_device_vouched_for_by_its_person_counts_from_the_next_epoch() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let after = with(&world.members(1), &[phone.public()]);

        let counted = world
            .store
            .count_certificates(
                DEVICE_RULES,
                WORKSPACE,
                1,
                &pinned(&after),
                std::slice::from_ref(&certificate),
            )
            .unwrap();

        assert_eq!(
            counted,
            vec![DeviceRecord {
                certificate: certificate.certificate,
                added_epoch: 2
            }]
        );
    }

    #[test]
    fn a_certificate_whose_key_hashes_are_not_the_pins_does_not_count() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let after = pinned(&with(&world.members(1), &[phone.public()]));
        let count = |members_after: &[SignerId]| {
            world
                .store
                .count_certificates(
                    DEVICE_RULES,
                    WORKSPACE,
                    1,
                    members_after,
                    std::slice::from_ref(&certificate),
                )
                .unwrap()
                .len()
        };
        assert_eq!(count(&after), 1);

        // The tree pins another ML-DSA key for the voucher, then for the device.
        let another_key_hash = pinned(&[key().public()])[0].key_hash;
        for signer in [world.ada.public(), phone.public()] {
            let mut repinned = after.clone();
            for member in repinned.iter_mut().filter(|member| member.ed25519 == signer) {
                member.key_hash = another_key_hash;
            }
            assert_eq!(count(&repinned), 0, "{signer}");
        }
    }

    #[test]
    fn a_linked_device_can_vouch_for_its_person() {
        let world = world();
        let laptop = key();
        world.put(&world.ada, &world.ada, &laptop, 2);
        world.epoch(2, &with(&world.members(1), &[laptop.public()]));
        let phone = key();
        let certificate = certificate(&laptop, &world.ada.public(), &phone, 2);

        assert_eq!(
            world.count(2, &with(&world.members(2), &[phone.public()]), &[certificate]),
            1
        );
    }

    #[test]
    fn a_forged_or_altered_certificate_does_not_count() {
        let world = world();
        let phone = key();
        let genuine = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let altered = altered(&genuine, |certificate| certificate.epoch = 0);
        let signed_by_the_admin = certificate(&world.admin, &world.ada.public(), &phone, 1);
        let after = with(&world.members(1), &[phone.public()]);

        assert_eq!(world.count(1, &after, &[altered]), 0);
        assert_eq!(world.count(1, &after, &[signed_by_the_admin]), 0);
    }

    #[test]
    fn a_certificate_for_a_device_the_commit_does_not_add_does_not_count() {
        let world = world();
        let phone = key();
        let stranger = key().public();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);

        assert_eq!(
            world.count(1, &with(&world.members(1), &[stranger]), &[certificate]),
            0
        );
    }

    #[test]
    fn certificates_naming_no_added_leaf_are_dropped_before_any_signature_is_checked() {
        let world = world();
        let phone = key();
        let decoy = certificate(&world.ada, &world.ada.public(), &key(), 1);
        let mut certificates =
            vec![altered(&decoy, |certificate| certificate.device = key().public()); 1_000];
        certificates.push(certificate(&world.ada, &world.ada.public(), &phone, 1));
        let before = VERIFIED.with(std::cell::Cell::get);

        let counted = world.count(1, &with(&world.members(1), &[phone.public()]), &certificates);

        assert_eq!(counted, 1);
        assert_eq!(VERIFIED.with(std::cell::Cell::get) - before, 1);
    }

    #[test]
    fn only_the_first_certificate_naming_a_device_is_looked_at() {
        let world = world();
        let phone = key();
        let genuine = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let forged = altered(&genuine, |certificate| certificate.epoch = 0);
        let after = with(&world.members(1), &[phone.public()]);

        assert_eq!(world.count(1, &after, &[forged.clone(), genuine.clone()]), 0);
        assert_eq!(world.count(1, &after, &[genuine, forged]), 1);
    }

    #[test]
    fn a_key_that_was_a_member_before_cannot_become_a_device() {
        let world = world_without_epochs();
        let former = key();
        world.epoch(0, &[world.admin.public(), former.public()]);
        world.epoch(1, &[world.admin.public(), world.ada.public()]);
        let certificate = certificate(&world.ada, &world.ada.public(), &former, 1);

        assert_eq!(
            world.count(1, &with(&world.members(1), &[former.public()]), &[certificate]),
            0
        );
    }

    #[test]
    fn a_device_that_already_has_a_person_cannot_be_linked_again() {
        let world = world();
        let bob = key();
        let phone = key();
        world.put(&bob, &bob, &phone, 1);
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);

        assert_eq!(
            world.count(1, &with(&world.members(1), &[phone.public()]), &[certificate]),
            0
        );
    }

    #[test]
    fn a_removed_device_cannot_vouch() {
        let world = world();
        let removed = key();
        world.put(&world.ada, &world.ada, &removed, 1);
        let phone = key();
        let certificate = certificate(&removed, &world.ada.public(), &phone, 1);

        assert_eq!(
            world.count(1, &with(&world.members(1), &[phone.public()]), &[certificate]),
            0
        );
    }

    #[test]
    fn a_certificate_from_a_voucher_removed_in_the_same_commit_does_not_count() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);

        assert_eq!(
            world.count(1, &[world.admin.public(), phone.public()], &[certificate]),
            0
        );
    }

    #[test]
    fn a_voucher_added_by_the_same_commit_cannot_vouch() {
        let world = world();
        let laptop = key();
        let phone = key();
        let certificates = [
            certificate(&world.ada, &world.ada.public(), &laptop, 1),
            certificate(&laptop, &world.ada.public(), &phone, 1),
        ];
        let after = with(&world.members(1), &[laptop.public(), phone.public()]);

        assert_eq!(world.count(1, &after, &certificates), 0);
    }

    #[test]
    fn another_persons_device_cannot_vouch() {
        let world = world();
        let bob = key();
        world.epoch(2, &with(&world.members(1), &[bob.public()]));
        let phone = key();
        let certificate = certificate(&bob, &world.ada.public(), &phone, 2);

        assert_eq!(
            world.count(2, &with(&world.members(2), &[phone.public()]), &[certificate]),
            0
        );
    }

    #[test]
    fn a_certificate_whose_person_is_a_linked_device_or_an_unknown_key_does_not_count() {
        let world = world();
        let laptop = key();
        world.put(&world.ada, &world.ada, &laptop, 2);
        world.epoch(2, &with(&world.members(1), &[laptop.public()]));
        let phone = key();
        let naming_the_linked_device = certificate(&laptop, &laptop.public(), &phone, 2);
        let naming_an_unknown_key = certificate(&world.ada, &key().public(), &phone, 2);
        let after = with(&world.members(2), &[phone.public()]);

        assert_eq!(world.count(2, &after, &[naming_the_linked_device]), 0);
        assert_eq!(world.count(2, &after, &[naming_an_unknown_key]), 0);
    }

    #[test]
    fn a_certificate_older_than_four_epochs_does_not_count() {
        let world = world();
        for epoch in 2..=6 {
            world.epoch(epoch, &world.members(1));
        }
        let phone = key();
        let after = with(&world.members(6), &[phone.public()]);
        let four_old = certificate(&world.ada, &world.ada.public(), &phone, 2);
        let five_old = certificate(&world.ada, &world.ada.public(), &phone, 1);

        assert_eq!(world.count(6, &after, &[five_old]), 0);
        assert_eq!(world.count(6, &after, &[four_old]), 1);
    }

    #[test]
    fn a_certificate_dated_in_the_future_does_not_count() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 2);

        assert_eq!(
            world.count(1, &with(&world.members(1), &[phone.public()]), &[certificate]),
            0
        );
    }

    #[test]
    fn a_sixth_device_does_not_count() {
        let world = world();
        // Ada's first device and three linked ones.
        let linked: Vec<SecretKey> = (0..3).map(|_| key()).collect();
        for device in &linked {
            world.put(&world.ada, &world.ada, device, 1);
        }
        let members = with(
            &world.members(1),
            &linked.iter().map(SecretKey::public).collect::<Vec<_>>(),
        );
        world.epoch(2, &members);
        let fifth = key();
        let sixth = key();

        let fifth_certificate = certificate(&world.ada, &world.ada.public(), &fifth, 2);
        assert_eq!(
            world.count(2, &with(&members, &[fifth.public()]), &[fifth_certificate]),
            1
        );
        world.put(&world.ada, &world.ada, &fifth, 3);
        world.epoch(3, &with(&members, &[fifth.public()]));

        let sixth_certificate = certificate(&world.ada, &world.ada.public(), &sixth, 3);
        assert_eq!(
            world.count(
                3,
                &with(&world.members(3), &[sixth.public()]),
                &[sixth_certificate]
            ),
            0
        );
    }

    #[test]
    fn a_removed_device_does_not_count_toward_the_cap() {
        let world = world();
        let linked: Vec<SecretKey> = (0..4).map(|_| key()).collect();
        for device in &linked {
            world.put(&world.ada, &world.ada, device, 1);
        }
        // Three of the four are members; the fourth was removed.
        let members = with(
            &world.members(1),
            &linked[..3].iter().map(SecretKey::public).collect::<Vec<_>>(),
        );
        world.epoch(2, &members);
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 2);

        assert_eq!(
            world.count(2, &with(&members, &[phone.public()]), &[certificate]),
            1
        );
    }

    #[test]
    fn a_certificate_in_a_commit_that_adds_two_leaves_does_not_count() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let after = with(&world.members(1), &[phone.public(), key().public()]);

        assert_eq!(world.count(1, &after, &[certificate]), 0);
    }

    #[test]
    fn counting_needs_the_members_of_the_epoch_the_commit_leaves() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);

        let unknown_epoch = world.store.count_certificates(
            DEVICE_RULES,
            WORKSPACE,
            7,
            &pinned(&[phone.public()]),
            &[certificate],
        );

        assert!(unknown_epoch.is_err());
    }

    /// 0.1.7 made commits under rules 1.
    #[test]
    fn certificates_are_counted_only_under_rules_this_version_follows() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let after = pinned(&with(&world.members(1), &[phone.public()]));
        for rules in [1, OLDEST_DEVICE_RULES - 1, DEVICE_RULES + 1] {
            let error = world
                .store
                .count_certificates(rules, WORKSPACE, 1, &after, std::slice::from_ref(&certificate))
                .unwrap_err();
            assert!(
                error.to_string().contains("aren't ones this version follows"),
                "{error:#}"
            );
        }
        let counted = world
            .store
            .count_certificates(OLDEST_DEVICE_RULES, WORKSPACE, 1, &after, &[certificate])
            .unwrap();
        assert_eq!(counted.len(), 1);
    }

    #[test]
    fn counting_a_commit_again_after_its_row_was_written_gives_the_same_answer() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let after = with(&world.members(1), &[phone.public()]);
        let first = world
            .store
            .count_certificates(
                DEVICE_RULES,
                WORKSPACE,
                1,
                &pinned(&after),
                std::slice::from_ref(&certificate),
            )
            .unwrap();
        world
            .store
            .put_device(&first[0], DeviceSource::Commit, 1)
            .unwrap();

        let again = world
            .store
            .count_certificates(DEVICE_RULES, WORKSPACE, 1, &pinned(&after), &[certificate])
            .unwrap();

        assert_eq!(again, first);
    }

    #[test]
    fn a_different_record_for_a_recorded_device_is_refused() {
        let world = world();
        let phone = key();
        world.put(&world.ada, &world.ada, &phone, 2);
        let as_the_admins = DeviceRecord {
            certificate: certificate(&world.admin, &world.admin.public(), &phone, 1).certificate,
            added_epoch: 2,
        };
        let at_another_epoch = DeviceRecord {
            added_epoch: 3,
            ..world.store.device_records().unwrap().remove(0)
        };

        for different in [as_the_admins, at_another_epoch] {
            assert!(
                world
                    .store
                    .put_device(&different, DeviceSource::Commit, 1)
                    .is_err()
            );
        }
        assert_eq!(
            world.store.person_of(&phone.public()).unwrap(),
            world.ada.public()
        );
    }

    #[test]
    fn a_commit_listing_a_key_twice_counts_nothing() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1);
        let after = with(&world.members(1), &[phone.public(), world.admin.public()]);

        assert_eq!(world.count(1, &after, &[certificate]), 0);
    }

    #[test]
    fn a_commit_that_removes_a_member_and_adds_a_device_counts_it() {
        let world = world();
        let bob = key();
        world.epoch(2, &with(&world.members(1), &[bob.public()]));
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 2);
        let after = [world.admin.public(), world.ada.public(), phone.public()];

        assert_eq!(world.count(2, &after, &[certificate]), 1);
    }

    #[test]
    fn the_cap_counts_a_persons_devices_after_their_first_one_was_removed() {
        let world = world();
        let linked: Vec<SecretKey> = (0..5).map(|_| key()).collect();
        for device in &linked {
            world.put(&world.ada, &world.ada, device, 1);
        }
        // Ada's first device is gone; four linked ones are members.
        let four: Vec<PublicKey> = linked[..4].iter().map(SecretKey::public).collect();
        world.epoch(2, &with(&[world.admin.public()], &four));
        let phone = key();
        let fifth = certificate(&linked[0], &world.ada.public(), &phone, 2);
        assert_eq!(
            world.count(2, &with(&world.members(2), &[phone.public()]), &[fifth]),
            1
        );

        // With five linked members, a sixth device doesn't count.
        let five: Vec<PublicKey> = linked.iter().map(SecretKey::public).collect();
        world.epoch(3, &with(&[world.admin.public()], &five));
        let sixth = certificate(&linked[0], &world.ada.public(), &phone, 3);
        assert_eq!(
            world.count(3, &with(&world.members(3), &[phone.public()]), &[sixth]),
            0
        );
    }

    #[test]
    fn putting_a_device_twice_keeps_one_row() {
        let world = world();
        let phone = key();
        world.put(&world.ada, &world.ada, &phone, 2);
        world.put(&world.ada, &world.ada, &phone, 2);

        assert_eq!(world.store.device_records().unwrap().len(), 1);
    }

    #[test]
    fn the_certificate_hash_is_the_same_from_a_commit_a_row_and_a_grant() {
        let world = world();
        let phone = key();
        let certificate = certificate(&world.ada, &world.ada.public(), &phone, 1).certificate;
        // A commit's list and a grant's records both carry certificates inside a larger encoding.
        let in_a_list: Vec<DeviceCertificate> =
            postcard::from_bytes(&postcard::to_stdvec(&vec![certificate.clone()]).unwrap()).unwrap();
        world.put(&world.ada, &world.ada, &phone, 2);
        let from_a_row = world.store.device_records().unwrap().remove(0).certificate;

        let hash = certificate.hash().unwrap();
        assert_eq!(in_a_list[0].hash().unwrap(), hash);
        assert_eq!(from_a_row.hash().unwrap(), hash);
    }

    #[test]
    fn a_certificate_with_an_over_long_number_encoding_hashes_like_its_plain_form() {
        let world = world();
        let certificate = DeviceCertificate {
            epoch: 1,
            ..certificate(&world.ada, &world.ada.public(), &key(), 1).certificate
        };
        let plain = postcard::to_stdvec(&vec![certificate.clone()]).unwrap();
        // The list's length, then three 32-byte keys, then the epoch.
        let epoch_at = 1 + 96;
        assert_eq!(plain[epoch_at], 1);
        let over_long = [&plain[..epoch_at], &[0x81, 0x80, 0x00], &plain[epoch_at + 1..]].concat();
        let decoded: Vec<DeviceCertificate> = postcard::from_bytes(&over_long).unwrap();

        assert_eq!(decoded[0].hash().unwrap(), certificate.hash().unwrap());
    }
}
