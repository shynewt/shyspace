//! Filing relayed ops: a device with a write pass can put someone else's
//! ops only in a folder of its own (`relay`), where nobody looks for them.
//! The admin's devices take them in like any other segment, put what the
//! author's log lacks there, and clear the folder. A member can fill its
//! own, so a pass handles only so much, and the relayers take turns.

use std::collections::HashSet;

use anyhow::Result;
use iroh::PublicKey;
use tracing::warn;

use super::replicate::{MAX_SKIPPED_SEGMENTS, NewerOwnSegment, REMOVAL_READS, REMOVAL_RETRY_PAUSE};
use crate::{
    ops::now_ms,
    transport::{
        bucket::{
            ListedObject, MAX_OBJECT_SIZE, NewerSegment,
            login::Reach,
            relays::{RelayedObject, RelayedSegment},
        },
        passes::can_have_passes,
    },
    workspace::Workspace,
};

/// How long ops that can't be taken in yet (one before them is missing, or
/// their author isn't known here) stay there.
const KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How many objects one pass reads or deletes.
const HANDLED_PER_PASS: usize = 50;
/// How much of what one relayer left a pass downloads, though always one
/// object.
const READ_PER_RELAYER: u64 = MAX_OBJECT_SIZE;
/// How many segments of one author's log are read from one relayer when all
/// of the log is needed. An honest relayer has a few: what the author sent
/// live and never uploaded.
const READ_BACK_PER_RELAYER: usize = 100;

enum Filing {
    /// Its ops are in the author's log, or it holds none.
    Done,
    Waiting,
}

impl Workspace {
    /// Files what was relayed of anyone's log. One failure doesn't hold up
    /// the rest; the first is returned.
    pub(super) async fn file_relayed_ops(&self) -> Result<()> {
        if !self.files_relayed_ops()? {
            return Ok(());
        }
        let everyone = self.state().store.everyone_ever()?;
        let now = now_ms()?;
        let mut folders = self.bucket().relayed(&everyone).await?;
        for folder in &mut folders {
            self.leave_a_passs_share(folder, &everyone, now);
        }
        let mut first_failure = None;
        for object in taking_turns(folders).take(HANDLED_PER_PASS) {
            if let Err(error) = self.handle_relayed(&object, &everyone, now).await {
                first_failure.get_or_insert(error);
            }
        }
        first_failure.map_or(Ok(()), Err)
    }

    /// The devices with the main key do. Without passes the admin's looks
    /// where there could have been some, as stopping a move to them may
    /// leave a few behind.
    fn files_relayed_ops(&self) -> Result<bool> {
        let login = self.login()?;
        let is_shared = login.is_shared();
        Ok(self.bucket().reach() == Reach::Everywhere
            && (!is_shared || (self.is_admin() && can_have_passes(&login.settings))))
    }

    /// Leaves in one relayer's `folder` what this pass may handle, its ops
    /// first and in order.
    fn leave_a_passs_share(&self, folder: &mut Vec<RelayedObject>, everyone: &[PublicKey], now: i64) {
        let skipped = self.skipped_segments();
        folder.retain(|object| {
            let is_new = !skipped.contains(&object.listed);
            match &object.segment {
                Some(segment) => is_overdue(object, now) || (is_new && everyone.contains(&segment.author)),
                None => is_new,
            }
        });
        folder.sort_by_key(first_seq);
        let mut to_read = 0;
        let fitting = folder
            .iter()
            .take_while(|object| {
                to_read += object.segment.as_ref().map_or(0, |_| object.size);
                to_read <= READ_PER_RELAYER
            })
            .count();
        folder.truncate(fitting.max(1));
    }

    async fn handle_relayed(&self, object: &RelayedObject, everyone: &[PublicKey], now: i64) -> Result<()> {
        let filing = match &object.segment {
            Some(segment) if everyone.contains(&segment.author) => self.file_relayed(object, segment).await?,
            _ => Filing::Done,
        };
        let stays = matches!(filing, Filing::Waiting) && !is_overdue(object, now);
        if stays || object.segment.is_none() {
            // Junk too: a name like `a/` reads as `a`, so deleting it does
            // nothing, and once is enough.
            self.skip_relayed(object.listed.clone());
        }
        match stays {
            true => Ok(()),
            false => self.bucket().delete_relayed(object).await,
        }
    }

    async fn file_relayed(&self, object: &RelayedObject, segment: &RelayedSegment) -> Result<Filing> {
        let author = &segment.author;
        let envelopes = match self.bucket().relayed_ops(object, segment).await {
            Ok(Some(envelopes)) => envelopes,
            Ok(None) => return Ok(Filing::Done),
            Err(error) if error.is::<NewerSegment>() => return Ok(Filing::Waiting),
            Err(error) => {
                return match self.is_given_up_after_failing(&object.listed) {
                    true => Ok(Filing::Waiting),
                    false => Err(error),
                };
            }
        };
        let read = self.receive_segment(author, &segment.key_in_log, &envelopes)?;
        if let Some(error) = read.local_failure {
            return Err(error);
        }
        if !read.is_settled {
            return Ok(Filing::Waiting);
        }
        let known = self.known_uploaded(author)?;
        let held = self.state().store.last_seq(author)?;
        if held > known {
            self.relay(author, known, held).await?;
            self.note_uploaded(author, held);
        }
        Ok(Filing::Done)
    }

    fn skip_relayed(&self, listed: ListedObject) {
        let mut skipped = self.skipped_segments();
        if skipped.len() < MAX_SKIPPED_SEGMENTS {
            skipped.insert(listed);
        }
    }

    /// Takes in all that others kept of `author`'s log past what we hold,
    /// before this device writes on from it (after a restore) or freezes it
    /// (at a removal). An object that keeps failing while the bucket answers
    /// is passed over: any member can plant one that nobody can download.
    pub(crate) async fn read_relayed_ops_of(&self, author: &PublicKey) -> Result<()> {
        let mut relayers = self.state().store.everyone_ever()?;
        relayers.retain(|relayer| relayer != author);
        let mut tried_well = HashSet::new();
        for round in 1..=REMOVAL_READS {
            let mut failure = None;
            for object in self.relayed_past_ours(author, &relayers).await? {
                if tried_well.contains(&object.listed) {
                    continue;
                }
                match self.read_relayed(author, &object).await? {
                    Ok(()) => {
                        tried_well.insert(object.listed);
                    }
                    Err(error) => failure = Some(error),
                }
            }
            let Some(error) = failure else {
                return Ok(());
            };
            if round == REMOVAL_READS {
                warn!("passing over relayed ops that can't be downloaded: {error:#}");
                return Ok(());
            }
            tokio::time::sleep(REMOVAL_RETRY_PAUSE).await;
        }
        Ok(())
    }

    async fn relayed_past_ours(
        &self,
        author: &PublicKey,
        relayers: &[PublicKey],
    ) -> Result<Vec<RelayedObject>> {
        let held = self.state().store.last_seq(author)?;
        let mut past_ours = Vec::new();
        for mut folder in self.bucket().relayed_of(author, relayers).await? {
            folder.retain(|object| {
                object
                    .segment
                    .as_ref()
                    .is_some_and(|segment| segment.name.last > held)
            });
            folder.sort_by_key(first_seq);
            folder.truncate(READ_BACK_PER_RELAYER);
            past_ours.extend(folder);
        }
        past_ours.sort_by_key(first_seq);
        Ok(past_ours)
    }

    /// Reads one object, or says why it can't be downloaded. Fails if it
    /// can't be kept here, or, reading back our own log, if it may hold
    /// changes of ours this version can't read.
    async fn read_relayed(&self, author: &PublicKey, object: &RelayedObject) -> Result<Result<()>> {
        let Some(segment) = &object.segment else {
            return Ok(Ok(()));
        };
        if segment.name.last <= self.state().store.last_seq(author)? {
            return Ok(Ok(()));
        }
        let envelopes = match self.bucket().relayed_ops(object, segment).await {
            Ok(Some(envelopes)) => envelopes,
            Ok(None) => return Ok(Ok(())),
            Err(error) if error.is::<NewerSegment>() => {
                return match self.is_reading_back_our_log(author)? {
                    true => Err(self.stop_at_newer(object)),
                    false => Ok(Ok(())),
                };
            }
            Err(error) => return Ok(Err(error)),
        };
        let read = self.receive_segment(author, &segment.key_in_log, &envelopes)?;
        read.local_failure.map_or(Ok(Ok(())), Err)
    }

    /// Any member can leave one here, so it says how to go on without it.
    fn stop_at_newer(&self, object: &RelayedObject) -> anyhow::Error {
        anyhow::anyhow!(
            "{}. If shyspace is up to date, a member may have planted that file: delete the folder {}/{}/ in the bucket, then restore again",
            NewerOwnSegment::at(&object.listed.key),
            self.inner.config.workspace_id,
            object.folder()
        )
    }
}

fn is_overdue(object: &RelayedObject, now: i64) -> bool {
    now - object.modified_ms >= KEEP_MS
}

/// Junk sorts last.
fn first_seq(object: &RelayedObject) -> u64 {
    object
        .segment
        .as_ref()
        .map_or(u64::MAX, |segment| segment.name.first)
}

/// The first of each folder, then the second of each, and so on.
fn taking_turns<T>(folders: Vec<Vec<T>>) -> impl Iterator<Item = T> {
    let mut turns: Vec<(usize, T)> = folders
        .into_iter()
        .flat_map(|folder| folder.into_iter().enumerate())
        .collect();
    turns.sort_by_key(|(turn, _)| *turn);
    turns.into_iter().map(|(_, object)| object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_folder_waits_behind_the_first_of_every_other() {
        let folders = vec![vec!["a1", "a2", "a3"], vec!["b1"], vec!["c1", "c2"]];
        let order: Vec<&str> = taking_turns(folders).collect();
        assert_eq!(order, ["a1", "b1", "c1", "a2", "c2", "a3"]);
    }
}
