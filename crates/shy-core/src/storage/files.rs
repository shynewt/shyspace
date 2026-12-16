//! Shared files and profile pictures, and the bucket removals they leave
//! behind. A blob stays in the bucket until its file is deleted or its
//! picture replaced; then the device that deleted or replaced it takes it
//! out (see `workspace/files.rs`).

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, Row, named_params, params};

use iroh::PublicKey;

use super::{Store, to_public_key};
use crate::{
    files::{MAX_FILES_PER_MESSAGE, SharedFile, blob::BlobRef, clean_file_name, clean_media_type},
    ops::VerifiedOp,
    views::Change,
};

/// A file as every member sees it.
#[derive(Debug, Clone)]
pub struct StoredFile {
    pub id: String,
    pub place: String,
    pub message: Option<String>,
    pub author: Vec<u8>,
    pub name: String,
    pub media_type: String,
    pub created_ms: i64,
    pub blob: BlobRef,
}

/// A blob that no file or picture uses any more, waiting to leave the
/// bucket. Only the author's device or the one that asked acts on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRemoval {
    pub author: Vec<u8>,
    pub blob_id: String,
    pub requested_by: Vec<u8>,
}

/// A file with its latest name.
const FILE_COLUMNS: &str =
    "f.id, f.place, f.message, f.author, COALESCE(n.name, f.name), f.media_type, f.created_ms, f.blob";
const FILES: &str = "files f LEFT JOIN file_names n ON n.file = f.id";

/// The ids of the files the message `message` (an SQL expression) shows:
/// its earliest [`MAX_FILES_PER_MESSAGE`] in its author's log. Stored files
/// merge the same in any order, so every device shows the same ones, and a
/// crafted message with more can't make anyone list, show or fetch the
/// rest. The `files_by_message` index keeps this to the message's first rows.
fn shown_of(message: &str) -> String {
    format!("SELECT id FROM files WHERE message = {message} ORDER BY seq, id LIMIT {MAX_FILES_PER_MESSAGE}")
}

/// Whether file `f` is shown: every file outside a message, and of a message
/// only those it shows.
fn is_shown() -> String {
    format!("(f.message IS NULL OR f.id IN ({}))", shown_of("f.message"))
}

/// Where a picture is kept: a member's own, or the workspace's icon.
#[derive(Clone, Copy)]
pub(super) enum PictureSlot<'a> {
    Member(&'a [u8]),
    Workspace,
}

impl Store {
    /// Keeps a file from someone else, cleaned. For an id used twice, the
    /// op earliest in its author's log wins, whatever order they opened in.
    pub(super) fn put_file(&self, file: &SharedFile, verified: &VerifiedOp) -> Result<()> {
        self.db.execute(
            "INSERT INTO files (id, place, message, author, name, media_type, size, blob, created_ms, seq)
             VALUES (:id, :place, :message, :author, :name, :media_type, :size, :blob, :now, :seq)
             ON CONFLICT (id) DO UPDATE SET place = :place, message = :message, name = :name,
                 media_type = :media_type, size = :size, blob = :blob, created_ms = :now, seq = :seq
             WHERE :seq < seq",
            named_params! {
                ":id": file.id,
                ":place": file.place,
                ":message": file.message,
                ":author": verified.author.as_bytes().as_slice(),
                ":name": clean_file_name(&file.name),
                ":media_type": clean_media_type(&file.media_type),
                ":size": i64::try_from(file.blob.size)?,
                ":blob": postcard::to_stdvec(&file.blob)?,
                ":now": super::apply::shown_time(verified)?,
                ":seq": verified.seq,
            },
        )?;
        Ok(())
    }

    /// Removes the files `id` names: the file itself, a message's files or a
    /// channel's or page's. Each is marked deleted, so it can't come back, and
    /// its blob waits to leave the bucket. Returns what changed for them.
    pub(super) fn purge_files_of(&self, id: &str, deleter: &[u8]) -> Result<Vec<Change>> {
        let doomed: Vec<DoomedFile> = self
            .db
            .prepare(
                "SELECT id, place, message, author, blob FROM files WHERE id = ?1 OR message = ?1 OR place = ?1",
            )?
            .query_map([id], |row| {
                Ok(DoomedFile {
                    id: row.get(0)?,
                    place: row.get(1)?,
                    message: row.get(2)?,
                    author: row.get(3)?,
                    blob: row.get(4)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut changes = Vec::new();
        for doomed in doomed {
            let blob: BlobRef = postcard::from_bytes(&doomed.blob).context("reading a stored file")?;
            self.mark_deleted(&doomed.id)?;
            self.db.execute("DELETE FROM files WHERE id = ?", [&doomed.id])?;
            self.db
                .execute("DELETE FROM file_names WHERE file = ?", [&doomed.id])?;
            self.request_blob_removal(&doomed.author, &blob.id, deleter)?;
            let change = file_change(doomed.place, doomed.message.as_deref());
            if !changes.contains(&change) {
                changes.push(change);
            }
        }
        Ok(changes)
    }
    /// Keeps a rename from the file's sharer, cleaned, unless a later one
    /// is kept (on the same clock, the higher device key's). The file may
    /// not have arrived yet; it shows the name when it does.
    pub(super) fn apply_file_rename(
        &self,
        id: &str,
        name: &str,
        lamport: u64,
        device: &[u8],
    ) -> Result<Option<Change>> {
        let changed = self.db.execute(
            "INSERT INTO file_names (file, name, lamport, device) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (file) DO UPDATE SET name = ?2, lamport = ?3, device = ?4
             WHERE lamport < ?3 OR (lamport = ?3 AND device < ?4)",
            params![id, clean_file_name(name), lamport, device],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let file: Option<(String, Option<String>)> = self
            .db
            .query_row("SELECT place, message FROM files WHERE id = ?", [id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        Ok(file.map(|(place, message)| file_change(place, message.as_deref())))
    }

    /// The files shared into `page`, oldest first.
    pub fn files_of_page(&self, page: &str) -> Result<Vec<StoredFile>> {
        self.db
            .prepare(&format!(
                "SELECT {FILE_COLUMNS} FROM {FILES} WHERE f.place = ? AND f.message IS NULL ORDER BY f.seq, f.id"
            ))?
            .query_map([page], stored_file)?
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    pub fn file(&self, id: &str) -> Result<Option<StoredFile>> {
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT {FILE_COLUMNS} FROM {FILES} WHERE f.id = ? AND {}",
                    is_shown()
                ),
                [id],
                stored_file,
            )
            .optional()?)
    }

    /// The files shared with `message` in `channel`, oldest first.
    pub fn files_of_message(&self, message: &str, channel: &str) -> Result<Vec<StoredFile>> {
        // The `+` keeps SQLite from reading the channel's index to find the
        // few files it can look up by id.
        self.db
            .prepare(&format!(
                "SELECT {FILE_COLUMNS} FROM {FILES} WHERE f.id IN ({}) AND +f.place = ?2 ORDER BY f.seq, f.id",
                shown_of("?1")
            ))?
            .query_map([message, channel], stored_file)?
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    /// Where the kept file with this id sits in its author's log.
    pub(super) fn file_seq(&self, id: &str) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row("SELECT seq FROM files WHERE id = ?", [id], |row| row.get(0))
            .optional()?)
    }

    /// Every file this device can see, newest first.
    pub fn all_files(&self) -> Result<Vec<StoredFile>> {
        self.db
            .prepare(&format!(
                "SELECT {FILE_COLUMNS} FROM {FILES}
                 LEFT JOIN messages sent ON sent.id = f.message
                 WHERE {}
                 ORDER BY COALESCE(sent.lamport, 0) DESC, f.author DESC, f.seq DESC, f.id",
                is_shown()
            ))?
            .query_map([], stored_file)?
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    /// Keeps `owner`'s picture in `slot` unless a newer one is kept.
    /// Whichever loses leaves the bucket, through its owner's device, unless
    /// it is the one still shown; the same picture arriving again changes
    /// nothing. Returns whether the picture shown changed.
    pub(super) fn put_picture(
        &self,
        slot: PictureSlot<'_>,
        owner: &[u8],
        picture: Option<&BlobRef>,
        lamport: u64,
    ) -> Result<bool> {
        let kept = self.kept_picture(slot)?;
        if kept.as_ref().is_some_and(|(kept_picture, kept_lamport)| {
            *kept_lamport == lamport && kept_picture.as_ref() == picture
        }) {
            return Ok(false);
        }
        // The later clock wins; a tie, which only a forged op makes, goes to
        // the larger encoded picture, so every order ends the same.
        let encoded = picture.map(postcard::to_stdvec).transpose()?;
        let kept_encoded = kept
            .as_ref()
            .map(|(kept_picture, _)| kept_picture.as_ref().map(postcard::to_stdvec).transpose())
            .transpose()?;
        let is_newer = match (&kept, &kept_encoded) {
            (Some((_, kept_lamport)), Some(kept_encoded)) => {
                (*kept_lamport, kept_encoded) < (lamport, &encoded)
            }
            _ => true,
        };
        let id_of = |picture: Option<&BlobRef>| picture.map(|picture| picture.id.clone());
        let kept_id = kept
            .as_ref()
            .and_then(|(kept_picture, _)| id_of(kept_picture.as_ref()));
        if !is_newer {
            if let Some(picture) = picture
                && kept_id.as_deref() != Some(picture.id.as_str())
            {
                self.request_blob_removal(owner, &picture.id, owner)?;
            }
            return Ok(false);
        }
        if let Some(old_id) = kept_id
            && Some(&old_id) != id_of(picture).as_ref()
        {
            self.request_blob_removal(owner, &old_id, owner)?;
        }
        if let Some(picture) = picture {
            // A picture shown again (only a forged op reuses an id) stays.
            self.db.execute(
                "DELETE FROM blob_removals WHERE author = ? AND blob_id = ?",
                params![owner, picture.id],
            )?;
        }
        match slot {
            PictureSlot::Member(member) => self.db.execute(
                "INSERT INTO profile_pictures (member, blob, lamport) VALUES (?1, ?2, ?3)
                 ON CONFLICT (member) DO UPDATE SET blob = ?2, lamport = ?3",
                params![member, encoded, lamport],
            )?,
            PictureSlot::Workspace => self.db.execute(
                "INSERT INTO workspace_icon (id, blob, lamport) VALUES (1, ?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET blob = ?1, lamport = ?2",
                params![encoded, lamport],
            )?,
        };
        Ok(true)
    }

    pub fn profile_picture(&self, member: &[u8]) -> Result<Option<BlobRef>> {
        Ok(self
            .kept_picture(PictureSlot::Member(member))?
            .and_then(|(picture, _)| picture))
    }

    /// A person's picture, the newest any of their devices set, with the
    /// device whose blob it is. `member` may be any of their devices. One
    /// from a newer version is kept but not shown.
    pub fn person_picture(&self, member: &PublicKey) -> Result<Option<(PublicKey, BlobRef)>> {
        let person = self.person_of(member)?;
        let newest: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT member FROM profile_pictures
                 WHERE member = ?1 OR member IN (SELECT device FROM devices WHERE person = ?1)
                 ORDER BY lamport DESC, member DESC LIMIT 1",
                [person.as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(device) = newest else {
            return Ok(None);
        };
        let Some(picture) = self.profile_picture(&device)? else {
            return Ok(None);
        };
        if picture.is_newer() {
            return Ok(None);
        }
        Ok(Some((to_public_key(device)?, picture)))
    }

    /// The icon this version can show; one from a newer version is kept but
    /// not shown.
    pub fn workspace_icon(&self) -> Result<Option<BlobRef>> {
        Ok(self
            .kept_picture(PictureSlot::Workspace)?
            .and_then(|(picture, _)| picture)
            .filter(|picture| !picture.is_newer()))
    }

    fn kept_picture(&self, slot: PictureSlot<'_>) -> Result<Option<(Option<BlobRef>, u64)>> {
        let read = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
        let row: Option<(Option<Vec<u8>>, u64)> = match slot {
            PictureSlot::Member(member) => self
                .db
                .query_row(
                    "SELECT blob, lamport FROM profile_pictures WHERE member = ?",
                    [member],
                    read,
                )
                .optional()?,
            PictureSlot::Workspace => self
                .db
                .query_row("SELECT blob, lamport FROM workspace_icon WHERE id = 1", [], read)
                .optional()?,
        };
        row.map(|(blob, lamport)| {
            let picture = blob
                .map(|bytes| postcard::from_bytes(&bytes))
                .transpose()
                .context("reading a stored picture")?;
            Ok((picture, lamport))
        })
        .transpose()
    }

    pub(super) fn request_blob_removal(
        &self,
        author: &[u8],
        blob_id: &str,
        requested_by: &[u8],
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO blob_removals (author, blob_id, requested_by) VALUES (?1, ?2, ?3)",
            params![author, blob_id, requested_by],
        )?;
        Ok(())
    }

    pub fn blob_removals(&self) -> Result<Vec<BlobRemoval>> {
        self.db
            .prepare("SELECT author, blob_id, requested_by FROM blob_removals")?
            .query_map([], |row| {
                Ok(BlobRemoval {
                    author: row.get(0)?,
                    blob_id: row.get(1)?,
                    requested_by: row.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    pub fn forget_blob_removal(&self, removal: &BlobRemoval) -> Result<()> {
        self.db.execute(
            "DELETE FROM blob_removals WHERE author = ? AND blob_id = ? AND requested_by = ?",
            params![removal.author, removal.blob_id, removal.requested_by],
        )?;
        Ok(())
    }
}

struct DoomedFile {
    id: String,
    place: String,
    message: Option<String>,
    author: Vec<u8>,
    blob: Vec<u8>,
}

/// What changed for a file in `place`: a file without a message belongs to
/// a page, so its page's files changed; any other changes its channel.
pub(super) fn file_change(place: String, message: Option<&str>) -> Change {
    match message {
        None => Change::PageFiles { page: place },
        Some(_) => Change::Messages { channel: place },
    }
}

fn stored_file(row: &Row<'_>) -> rusqlite::Result<StoredFile> {
    let blob: Vec<u8> = row.get(7)?;
    let blob = postcard::from_bytes(&blob).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Blob, Box::new(error))
    })?;
    Ok(StoredFile {
        id: row.get(0)?,
        place: row.get(1)?,
        message: row.get(2)?,
        author: row.get(3)?,
        name: row.get(4)?,
        media_type: row.get(5)?,
        created_ms: row.get(6)?,
        blob,
    })
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use crate::{
        files::{SharedFile, blob},
        ops::{Op, new_owned_id},
        storage::test_channel::TestChannel,
    };

    fn shared_file(channel: &TestChannel, message: Option<String>) -> SharedFile {
        let content = b"notes".to_vec();
        SharedFile {
            id: new_owned_id(&channel.author),
            place: channel.id.clone(),
            message,
            name: "notes.txt".into(),
            media_type: "text/plain".into(),
            blob: blob::seal(&mut content.as_slice(), content.len() as u64, |_, _, _| Ok(())).unwrap(),
        }
    }

    fn picture(content: &[u8]) -> crate::files::blob::BlobRef {
        blob::seal(&mut &content[..], content.len() as u64, |_, _, _| Ok(())).unwrap()
    }

    /// Only a forged op ties on lamport; still, every order shows the same
    /// picture, and only the other one leaves the bucket.
    #[test]
    fn pictures_tied_on_the_clock_settle_the_same_in_any_order() {
        let (first, second) = (picture(b"\x89PNG first"), picture(b"\x89PNG second"));
        let winner = first.id.clone().max(second.id.clone());
        let loser = first.id.clone().min(second.id.clone());
        for order in [[&first, &second], [&second, &first]] {
            let mut channel = TestChannel::new();
            channel.apply(Op::ProfilePicture {
                picture: Some(order[0].clone()),
            });
            channel.apply_again(Op::ProfilePicture {
                picture: Some(order[1].clone()),
            });
            let member = channel.author;

            let shown = channel.store.profile_picture(member.as_bytes()).unwrap().unwrap();
            let removed: Vec<String> = channel
                .store
                .blob_removals()
                .unwrap()
                .into_iter()
                .map(|removal| removal.blob_id)
                .collect();
            assert_eq!(shown.id, winner);
            assert_eq!(removed, std::slice::from_ref(&loser));
        }
    }

    /// The same blob id again (only a forged op reuses one) never sends the
    /// picture still shown out of the bucket.
    #[test]
    fn the_picture_shown_never_leaves_the_bucket() {
        let mut channel = TestChannel::new();
        let shown = picture(b"\x89PNG mine");
        channel.apply(Op::ProfilePicture {
            picture: Some(shown.clone()),
        });
        let mut same_id = picture(b"\x89PNG other");
        same_id.id = shown.id.clone();
        channel.apply(Op::ProfilePicture {
            picture: Some(same_id),
        });
        assert!(channel.store.blob_removals().unwrap().is_empty());

        // Replaced, then shown again: it stays, and only the other one goes.
        let other = picture(b"\x89PNG between");
        channel.apply(Op::ProfilePicture {
            picture: Some(other.clone()),
        });
        channel.apply(Op::ProfilePicture { picture: Some(shown) });
        let removed: Vec<String> = channel
            .store
            .blob_removals()
            .unwrap()
            .into_iter()
            .map(|removal| removal.blob_id)
            .collect();
        assert_eq!(removed, [other.id]);
    }

    /// Two pictures sharing an id but not a key, tied on the clock (only a
    /// forged op), still settle the same in either order.
    #[test]
    fn pictures_sharing_an_id_settle_the_same_in_any_order() {
        let first = picture(b"\x89PNG first");
        let mut second = picture(b"\x89PNG second");
        second.id = first.id.clone();
        let shown = [[&first, &second], [&second, &first]].map(|order| {
            let mut channel = TestChannel::new();
            channel.apply(Op::ProfilePicture {
                picture: Some(order[0].clone()),
            });
            channel.apply_again(Op::ProfilePicture {
                picture: Some(order[1].clone()),
            });
            channel
                .store
                .profile_picture(channel.author.as_bytes())
                .unwrap()
                .unwrap()
                .key
        });
        assert_eq!(shown[0], shown[1]);
    }

    /// The delete can apply before the file: a rebuild or restore reads the
    /// bucket in a new order. The deleter's device still removes the pieces.
    #[test]
    fn a_file_that_arrives_after_its_delete_still_leaves_the_bucket() {
        let mut channel = TestChannel::new();
        let admin = SecretKey::generate().public();
        let file = shared_file(&channel, None);
        let message = new_owned_id(&channel.author);
        let file_of_message = shared_file(&channel, Some(message.clone()));
        channel.apply_as(admin, Op::Delete { id: file.id.clone() });
        channel.apply_as(admin, Op::Delete { id: message });

        channel.apply(Op::File { file: file.clone() });
        channel.apply(Op::File {
            file: file_of_message.clone(),
        });

        let mut removals: Vec<(Vec<u8>, String, Vec<u8>)> = channel
            .store
            .blob_removals()
            .unwrap()
            .into_iter()
            .map(|removal| (removal.author, removal.blob_id, removal.requested_by))
            .collect();
        removals.sort();
        let bob = channel.author.as_bytes().to_vec();
        let mut expected = vec![
            (bob.clone(), file.blob.id, admin.as_bytes().to_vec()),
            (bob, file_of_message.blob.id, admin.as_bytes().to_vec()),
        ];
        expected.sort();
        assert_eq!(removals, expected);
        assert!(
            channel
                .store
                .files_of_message(&file_of_message.message.unwrap(), &channel.id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn applying_a_picture_twice_changes_nothing() {
        let mut channel = TestChannel::new();
        let content = b"\x89PNG\r\n\x1a\npicture".to_vec();
        let picture = blob::seal(&mut content.as_slice(), content.len() as u64, |_, _, _| Ok(())).unwrap();
        let op = Op::ProfilePicture {
            picture: Some(picture.clone()),
        };
        channel.apply(op.clone());
        channel.apply_again(op);

        let author = channel.author;
        assert!(
            channel.store.blob_removals().unwrap().is_empty(),
            "the shown picture stays"
        );
        assert_eq!(
            channel
                .store
                .profile_picture(author.as_bytes())
                .unwrap()
                .map(|kept| kept.id),
            Some(picture.id)
        );
    }
}
