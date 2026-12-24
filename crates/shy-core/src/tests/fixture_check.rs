//! How every later version checks a kept workspace: the admin restores from
//! the recovery kit and the untouched bucket, every store opens and
//! upgrades (a member's as their workspace), each link in progress goes on
//! or ends cleanly, each member sees what they saw, syncs and writes, and
//! the admin restores again.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use super::{
    fixture_opening::{changed_on_open, fake_settings_only, open_member, open_store_only},
    fixture_passes::ensure_still_moving_to_passes,
    fixture_scenario::{WELCOME, kinds_as_json},
    fixture_snapshots::check_sees,
    fixture_stores::{copy_files, fresh_schema, load_bucket, stores_in},
    support::{BucketLinkMailbox, channel_id, data_dir, texts_in},
};
use crate::{
    Networking, Workspace,
    ops::tests::KINDS_AT_EACH_VIEW_RULES,
    transport::bucket::{Bucket, Connector, read_only::ReadingConnector},
    workspace::{DeviceLinking, ResumedLink, linking_store::LINKING_SUFFIX},
};

pub async fn check_fixture(kept: &Path) -> Result<()> {
    // Opening upgrades a store in place, and git keeps no empty folders.
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("fixture");
    copy_files(kept, &fixture)?;
    let expected = expected_in(&fixture)?;
    ensure_kinds_kept_in_history(&expected)?;
    let members = members_in(&expected)?;
    let signed_as = signed_as_in(&expected)?;
    let admin = expected["admin"]
        .as_str()
        .context("expected.json names no admin")?;
    let fresh_schema = fresh_schema(dir.path())?;

    // First from the bucket as the release left it, before a member's newer
    // version writes to it.
    let untouched = fake_settings_only(&load_bucket(&fixture.join("bucket")).await?);
    let restored = restore_admin(&fixture, &dir.path().join("restored-first"), untouched).await?;
    let seen_by_admin = members.get(admin).context("the admin isn't a member")?;
    check_sees(admin, &restored, seen_by_admin, "once restored")?;
    restored.shutdown().await?;

    let member_folders: Vec<_> = members.keys().map(|name| fixture.join(name)).collect();
    for store in stores_in(&fixture)? {
        if member_folders.contains(&store.path) {
            continue;
        }
        open_store_only(&store, &fresh_schema)
            .await
            .with_context(|| format!("opening {}", store.path.display()))?;
    }
    let bucket = load_bucket(&fixture.join("bucket")).await?;
    let connect = fake_settings_only(&bucket);
    let mut opened = Vec::new();
    for (name, seen) in members {
        let changed = changed_on_open(&expected, name)?;
        let member = open_member(&fixture.join(name), &connect, &fresh_schema, &changed)
            .await
            .with_context(|| format!("opening {name}'s workspace"))?;
        check_sees(name, &member, seen, "once opened")?;
        opened.push((name, member, seen));
    }
    resume_links(&fixture, &bucket).await?;
    // Everyone is compared before anyone writes, so no one sees another's
    // new message.
    for (name, member, seen) in &opened {
        member.sync().await;
        ensure_synced(name, member, &signed_as)?;
        check_sees(name, member, seen, "after syncing")?;
    }
    for (name, member, _) in &opened {
        let general = channel_id(member, "general");
        member.send_message(&general, &format!("{name} wrote after updating"), None)?;
        member.sync().await;
        ensure_synced(name, member, &signed_as).context("after writing")?;
    }
    for (name, member, _) in &opened {
        ensure_still_moving_to_passes(name, member, &expected["moving_to_passes"])?;
    }
    for (_, member, _) in opened {
        member.shutdown().await?;
    }

    let restored = restore_admin(&fixture, &dir.path().join("restored"), connect).await?;
    let texts = texts_in(&restored, &channel_id(&restored, "general"));
    for text in [WELCOME.to_owned(), format!("{admin} wrote after updating")] {
        ensure!(
            texts.contains(&text),
            "the restored admin lacks {text:?}: {texts:?}"
        );
    }
    restored.shutdown().await
}

/// Picks up each link in progress as a later version's app does once its
/// workspaces are open.
async fn resume_links(fixture: &Path, bucket: &Bucket) -> Result<()> {
    for store in stores_in(fixture)? {
        let Some(folder) = store
            .path
            .to_str()
            .and_then(|path| path.strip_suffix(LINKING_SUFFIX))
        else {
            continue;
        };
        resume_link(Path::new(folder), bucket)
            .await
            .with_context(|| format!("resuming the link into {folder}"))?;
    }
    Ok(())
}

/// A link goes on, waiting or reading, or ends with its store gone, so the
/// next start doesn't trip over it again.
async fn resume_link(folder: &Path, bucket: &Bucket) -> Result<()> {
    let mailbox_bucket = bucket.clone();
    let resumed = DeviceLinking::resume_with(
        data_dir(folder),
        move |code| BucketLinkMailbox {
            bucket: mailbox_bucket,
            token: code.token,
        },
        ReadingConnector::over(fake_settings_only(bucket)),
    )
    .await;
    let ending = match resumed {
        Ok(Some(ResumedLink::Waiting(mut linking))) => match linking.check_after_restart().await {
            Ok(_) => return Ok(()),
            Err(error) => format!(": {error:#}"),
        },
        Ok(Some(ResumedLink::Reading(linking, reading))) => {
            drop(linking);
            return reading.shutdown().await;
        }
        Ok(None) => String::new(),
        Err(error) => format!(": {error:#}"),
    };
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    ensure!(
        !data_dir(folder).linking().store_path().try_exists()?,
        "{name}: the link neither goes on nor ends{ending}"
    );
    Ok(())
}

/// Syncing shows no problem, and only a device someone else signed as, as
/// the fixture expects, keeps warning of it beside the status.
fn ensure_synced(name: &str, member: &Workspace, signed_as: &BTreeSet<String>) -> Result<()> {
    let status = member.status();
    ensure!(status.error.is_none(), "{name} syncs with {:?}", status.error);
    match (signed_as.contains(name), status.signed_as_this_device) {
        (false, true) => bail!("{name} warns that someone signed as it, which the fixture doesn't expect"),
        (true, false) => bail!("{name} stopped warning that someone signed as it"),
        _ => Ok(()),
    }
}

/// The members someone else signed as, by the fixture.
fn signed_as_in(expected: &Value) -> Result<BTreeSet<String>> {
    let Some(listed) = expected.get("signed_as") else {
        return Ok(BTreeSet::new());
    };
    listed
        .as_array()
        .context("signed_as holds no list")?
        .iter()
        .map(|name| {
            name.as_str()
                .map(str::to_owned)
                .context("signed_as lists something other than a name")
        })
        .collect()
}

/// The history's entry for the view rules a fixture was made under must
/// still hold the kinds it recorded: an entry a release used never changes,
/// so new kinds come in a new entry with raised view rules.
fn ensure_kinds_kept_in_history(expected: &Value) -> Result<()> {
    let rules = expected["view_rules"]
        .as_u64()
        .context("expected.json records no view rules")?;
    let (_, kinds) = KINDS_AT_EACH_VIEW_RULES
        .iter()
        .find(|(entry, _)| u64::from(*entry) == rules)
        .with_context(|| format!("view rules {rules} left the history, though a release used them"))?;
    ensure!(
        expected["kinds"] == kinds_as_json(kinds),
        "the kinds at view rules {rules} changed since a release used them: add new kinds in a new \
         entry, with VIEW_RULES raised to it"
    );
    Ok(())
}

async fn restore_admin(fixture: &Path, folder: &Path, connect: Connector) -> Result<Workspace> {
    let kit = std::fs::read_to_string(fixture.join("recovery-kit"))?;
    Workspace::restore_with(&data_dir(folder), &kit, connect, Networking::Offline)
        .await
        .context("restoring from the recovery kit")
}

pub fn expected_in(fixture: &Path) -> Result<Value> {
    let bytes = std::fs::read(fixture.join("expected.json")).context("reading expected.json")?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn members_in(expected: &Value) -> Result<&Map<String, Value>> {
    expected["members"]
        .as_object()
        .context("expected.json lists no members")
}
