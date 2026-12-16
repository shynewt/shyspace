//! Epoch keys, who belonged to each epoch and the history fold through it,
//! removed members' frozen logs, and the admin's records of commits.

use anyhow::{Context, Result, ensure};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{Store, to_public_key};
use crate::{
    crypto::EpochKey,
    membership::{
        device::BoundFreeze,
        keyring::{HISTORY_START, fold_epoch, sorted_unique},
    },
};

impl Store {
    /// Remembers an epoch's key and who was a member during it, with the
    /// fold of the history through it. An op is only accepted if its author
    /// was a member of the op's epoch. Each fold extends the one before, so
    /// epochs are stored in order with none missing, and once: the same key
    /// and members again change nothing, anything else fails.
    pub fn put_epoch(&self, epoch: u64, key: &EpochKey, members: &[PublicKey]) -> Result<()> {
        let members = sorted_unique(members);
        self.atomically(|store| {
            if let Some(stored_key) = store.epoch_key(epoch)? {
                let mut stored_members = store.epoch_members(epoch)?;
                stored_members.sort_unstable();
                ensure!(
                    stored_key == *key && stored_members == members,
                    "epoch {epoch} is already stored with another key or other members"
                );
                return Ok(());
            }
            let history_fold = fold_epoch(&store.fold_before(epoch)?, epoch, &members, key)?;
            store.db.execute(
                "INSERT INTO epoch_keys (epoch, key, history_fold) VALUES (?, ?, ?)",
                params![epoch, key.as_slice(), history_fold.as_slice()],
            )?;
            for member in &members {
                store.db.execute(
                    "INSERT INTO epoch_members (epoch, member) VALUES (?, ?)",
                    params![epoch, member.as_bytes()],
                )?;
            }
            Ok(())
        })
    }

    /// The fold `epoch` extends: the one through the epoch before, or the
    /// start for the first epoch stored.
    fn fold_before(&self, epoch: u64) -> Result<[u8; 32]> {
        if !self.exists("SELECT 1 FROM epoch_keys LIMIT 1", [])? {
            return Ok(HISTORY_START);
        }
        let previous = match epoch.checked_sub(1) {
            Some(previous) => self.history_fold(previous)?,
            None => None,
        };
        previous.with_context(|| format!("storing epoch {epoch} would leave a gap in the epoch history"))
    }

    /// The fold of every epoch up to and including `epoch`, if it is stored.
    pub fn history_fold(&self, epoch: u64) -> Result<Option<[u8; 32]>> {
        let fold: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT history_fold FROM epoch_keys WHERE epoch = ?",
                [epoch],
                |row| row.get(0),
            )
            .optional()?;
        fold.map(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).context("a stored history fold is damaged"))
            .transpose()
    }

    pub fn epoch_key(&self, epoch: u64) -> Result<Option<EpochKey>> {
        let key: Option<Vec<u8>> = self
            .db
            .query_row("SELECT key FROM epoch_keys WHERE epoch = ?", [epoch], |row| {
                row.get(0)
            })
            .optional()?;
        key.map(to_epoch_key).transpose()
    }

    pub fn epoch_keys(&self) -> Result<Vec<(u64, EpochKey)>> {
        let mut statement = self
            .db
            .prepare("SELECT epoch, key FROM epoch_keys ORDER BY epoch")?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?)))?;
        rows.map(|row| {
            let (epoch, key) = row?;
            Ok((epoch, to_epoch_key(key)?))
        })
        .collect()
    }

    pub fn epoch_members(&self, epoch: u64) -> Result<Vec<PublicKey>> {
        let mut statement = self
            .db
            .prepare("SELECT member FROM epoch_members WHERE epoch = ?")?;
        let rows = statement.query_map([epoch], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|bytes| to_public_key(bytes?)).collect()
    }

    pub fn was_member_at(&self, epoch: u64, member: &PublicKey) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM epoch_members WHERE epoch = ? AND member = ?",
            params![epoch, member.as_bytes()],
        )
    }

    pub fn was_ever_member(&self, member: &PublicKey) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM epoch_members WHERE member = ? LIMIT 1",
            [member.as_bytes()],
        )
    }

    /// Everyone who belonged to any epoch we know of, current or former.
    pub fn everyone_ever(&self) -> Result<Vec<PublicKey>> {
        let mut statement = self.db.prepare("SELECT DISTINCT member FROM epoch_members")?;
        let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|bytes| to_public_key(bytes?)).collect()
    }

    /// Former members stay listed (so their messages keep a name), but only
    /// current MLS members are active.
    pub fn set_current_members(&self, current: &[PublicKey]) -> Result<()> {
        self.atomically(|store| {
            store.db.execute(
                "INSERT OR IGNORE INTO members (member, active) SELECT DISTINCT member, 0 FROM epoch_members",
                [],
            )?;
            store.db.execute("UPDATE members SET active = 0", [])?;
            for member in current {
                store.db.execute(
                    "INSERT INTO members (member, active) VALUES (?, 1) ON CONFLICT (member) DO UPDATE SET active = 1",
                    [member.as_bytes()],
                )?;
            }
            Ok(())
        })
    }

    /// A removed member's log ends at the freeze's `last_seq`; anything
    /// later is forged. Its epoch is the one a commit froze it in, and goes
    /// in the device map's digest. The first freeze of a member stays.
    pub(super) fn record_frozen_author(&self, freeze: &BoundFreeze) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO frozen_authors (member, last_seq, hybrid_count, frozen_epoch)
             VALUES (?, ?, ?, ?)",
            params![
                freeze.member.as_bytes(),
                freeze.last_seq,
                freeze.hybrid_count,
                freeze.epoch
            ],
        )?;
        Ok(())
    }

    /// Every freeze, with the epoch of the commit that made it.
    pub fn bound_freezes(&self) -> Result<Vec<BoundFreeze>> {
        let mut statement = self
            .db
            .prepare("SELECT member, last_seq, hybrid_count, frozen_epoch FROM frozen_authors")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, u64>(1)?,
                row.get::<_, u64>(2)?,
                row.get::<_, u64>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (member, last_seq, hybrid_count, epoch) = row?;
            Ok(BoundFreeze {
                member: to_public_key(member)?,
                last_seq,
                hybrid_count,
                epoch,
            })
        })
        .collect()
    }

    /// The hybrid numbers a removed member's log takes, if they were
    /// removed: any higher is void.
    pub(crate) fn frozen_hybrid_count(&self, member: &PublicKey) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT hybrid_count FROM frozen_authors WHERE member = ?",
                [member.as_bytes()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Where a removed member's log ends, if they were removed.
    pub fn frozen_last_seq(&self, member: &PublicKey) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT last_seq FROM frozen_authors WHERE member = ?",
                [member.as_bytes()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The newest epoch this device knows the members of.
    pub fn latest_epoch(&self) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row("SELECT MAX(epoch) FROM epoch_members", [], |row| row.get(0))?)
    }

    /// Whether `member` is missing from some epoch between its first and the
    /// latest: it was removed, even if it came back. One pass over the
    /// member's own epochs in the `(member, epoch)` index.
    pub fn has_membership_gap(&self, member: &PublicKey) -> Result<bool> {
        let (first, last, count): (Option<u64>, Option<u64>, u64) = self.db.query_row(
            "SELECT MIN(epoch), MAX(epoch), COUNT(*) FROM epoch_members WHERE member = ?1",
            [member.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let (Some(first), Some(last), Some(latest)) = (first, last, self.latest_epoch()?) else {
            return Ok(false);
        };
        Ok(last < latest || count != last - first + 1)
    }

    /// The last epoch `member` belonged to before it was first removed. A
    /// removed key let in again (only an admin's app skipping its checks
    /// does that) doesn't move it, whenever this device learns of that.
    pub fn first_membership_end(&self, member: &PublicKey) -> Result<Option<u64>> {
        let mut statement = self
            .db
            .prepare_cached("SELECT epoch FROM epoch_members WHERE member = ?1 ORDER BY epoch")?;
        let mut epochs = statement.query_map([member.as_bytes()], |row| row.get::<_, u64>(0))?;
        let Some(first) = epochs.next().transpose()? else {
            return Ok(None);
        };
        let mut end = first;
        for epoch in epochs {
            let epoch = epoch?;
            if epoch != end + 1 {
                break;
            }
            end = epoch;
        }
        Ok(Some(end))
    }

    pub fn is_beyond_frozen_log(&self, member: &PublicKey, seq: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM frozen_authors WHERE member = ? AND last_seq < ?",
            params![member.as_bytes(), seq],
        )
    }

    pub fn put_commit_record(&self, from_epoch: u64, signed: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO commits (from_epoch, signed) VALUES (?, ?)",
            params![from_epoch, signed],
        )?;
        Ok(())
    }

    pub fn commit_record(&self, from_epoch: u64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT signed FROM commits WHERE from_epoch = ?",
                [from_epoch],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn commit_records(&self) -> Result<Vec<(u64, Vec<u8>)>> {
        let mut statement = self
            .db
            .prepare("SELECT from_epoch, signed FROM commits ORDER BY from_epoch")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The admin's commits moving on from `first` up to `before`, in order.
    pub fn commit_records_between(&self, first: u64, before: u64) -> Result<Vec<(u64, Vec<u8>)>> {
        let mut statement = self.db.prepare(
            "SELECT from_epoch, signed FROM commits WHERE from_epoch >= ? AND from_epoch < ? ORDER BY from_epoch",
        )?;
        let rows = statement.query_map([first, before], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The size of each of the admin's commits moving on from `first` up to
    /// `before`, in order, without reading the commits.
    pub fn commit_sizes_between(&self, first: u64, before: u64) -> Result<Vec<usize>> {
        let mut statement = self.db.prepare(
            "SELECT length(signed) FROM commits WHERE from_epoch >= ? AND from_epoch < ? ORDER BY from_epoch",
        )?;
        let rows = statement.query_map([first, before], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn to_epoch_key(bytes: Vec<u8>) -> Result<EpochKey> {
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("stored epoch key has the wrong length"))
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::storage::TEST_DB_KEY;

    fn active_members(store: &Store) -> Vec<Vec<u8>> {
        let mut statement = store
            .db
            .prepare("SELECT member FROM members WHERE active = 1 ORDER BY member")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn each_epoch_stored_extends_the_fold_of_the_one_before() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let [ada, bob] = [(); 2].map(|()| SecretKey::generate().public());
        store.put_epoch(4, &[4; 32], &[bob, ada]).unwrap();
        store.put_epoch(5, &[5; 32], &[ada]).unwrap();

        let first = fold_epoch(&HISTORY_START, 4, &[ada, bob], &[4; 32]).unwrap();
        let second = fold_epoch(&first, 5, &[ada], &[5; 32]).unwrap();
        assert_eq!(store.history_fold(4).unwrap(), Some(first));
        assert_eq!(store.history_fold(5).unwrap(), Some(second));
        assert_eq!(store.history_fold(6).unwrap(), None);
    }

    #[test]
    fn an_epoch_that_would_leave_a_gap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let ada = SecretKey::generate().public();
        store.put_epoch(4, &[4; 32], &[ada]).unwrap();

        for epoch in [0, 3, 6] {
            let refused = store.put_epoch(epoch, &[1; 32], &[ada]).unwrap_err();
            assert!(refused.to_string().contains("gap"), "{refused:#}");
            assert_eq!(store.epoch_key(epoch).unwrap(), None);
        }
    }

    #[test]
    fn an_epoch_is_stored_once_and_only_the_same_again_is_let_through() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let [ada, bob] = [(); 2].map(|()| SecretKey::generate().public());
        store.put_epoch(4, &[4; 32], &[ada, bob]).unwrap();
        let fold = store.history_fold(4).unwrap();

        store.put_epoch(4, &[4; 32], &[bob, ada, bob]).unwrap();
        for (key, members) in [
            ([5; 32], vec![ada, bob]),
            ([4; 32], vec![ada]),
            ([4; 32], vec![ada, bob, SecretKey::generate().public()]),
        ] {
            let refused = store.put_epoch(4, &key, &members).unwrap_err();
            assert!(refused.to_string().contains("already stored"), "{refused:#}");
        }

        assert_eq!(store.epoch_key(4).unwrap(), Some([4; 32]));
        let mut members = store.epoch_members(4).unwrap();
        members.sort_unstable();
        assert_eq!(members, sorted_unique(&[ada, bob]));
        assert_eq!(store.history_fold(4).unwrap(), fold);
    }

    #[test]
    fn current_members_failing_halfway_leave_the_old_ones_active() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let [ada, bob, cyd] = [(); 3].map(|()| SecretKey::generate().public());
        store.set_current_members(&[ada, bob]).unwrap();
        let before = active_members(&store);
        store.execute_for_test(&format!(
            "CREATE TRIGGER failing BEFORE INSERT ON members WHEN NEW.member = X'{}'
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
            hex::encode(cyd.as_bytes())
        ));

        assert!(store.set_current_members(&[ada, cyd]).is_err());

        assert_eq!(active_members(&store), before);
    }

    #[test]
    fn a_gap_anywhere_before_the_latest_epoch_marks_a_removal() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let [stays, came_back, left, joined_late, never] = [(); 5].map(|()| SecretKey::generate().public());
        for epoch in 0..10u64 {
            let mut members = vec![stays];
            members.extend((epoch != 6).then_some(came_back));
            members.extend((epoch < 8).then_some(left));
            members.extend((epoch >= 4).then_some(joined_late));
            store
                .put_epoch(epoch, &[0; crate::crypto::EPOCH_KEY_LEN], &members)
                .unwrap();
        }

        let gaps = [stays, came_back, left, joined_late, never]
            .map(|member| store.has_membership_gap(&member).unwrap());

        assert_eq!(gaps, [false, true, true, false, false]);
    }

    #[test]
    fn a_members_first_membership_ends_at_its_first_missing_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let [stays, came_back, left, joined_late, never] = [(); 5].map(|()| SecretKey::generate().public());
        for epoch in 0..10u64 {
            let mut members = vec![stays];
            members.extend((epoch != 6 && epoch != 8).then_some(came_back));
            members.extend((epoch < 8).then_some(left));
            members.extend((epoch >= 4).then_some(joined_late));
            store
                .put_epoch(epoch, &[0; crate::crypto::EPOCH_KEY_LEN], &members)
                .unwrap();
        }

        let ends = [stays, came_back, left, joined_late, never]
            .map(|member| store.first_membership_end(&member).unwrap());

        assert_eq!(ends, [Some(9), Some(5), Some(7), Some(9), None]);
    }
}
