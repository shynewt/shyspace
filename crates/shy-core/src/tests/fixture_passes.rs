//! A move to write passes left half way in the kept workspace, so later
//! versions must read what one keeps. Written as the app writes it, though
//! by hand: the fixture's bucket isn't one that takes passes.

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::Value;

use super::{fixture_stores::meta_value, support::test_bucket_config};
use crate::{
    StorageKey, Workspace,
    membership::storage_grant::{LinkSlot, PassGrant, StorageGrant},
    ops::now_ms,
    transport::{
        bucket::{BucketConfig, links::LinkFolder},
        passes::WritePass,
    },
    workspace::passes::{MAIN_KEY_META, NEXT_SETTINGS_META, hold_grant, main_key, start_moving},
};

const LINK_TOKEN: [u8; 16] = [7; 16];

fn fake_main_key() -> StorageKey {
    StorageKey {
        access_key_id: "main-key".into(),
        secret_access_key: "main-key-secret".into(),
    }
}

pub fn fake_next_settings() -> BucketConfig {
    BucketConfig {
        access_key_id: "reading-key".into(),
        secret_access_key: "reading-key-secret".into(),
        ..test_bucket_config()
    }
}

/// Ada has handed out passes, Bob writes with his and shows a link code at
/// a place that came with it. The phone hasn't moved, so the move stays
/// under way.
pub fn leave_a_move_to_passes_half_way(ada: &Workspace, bob: &Workspace) -> Result<()> {
    start_moving(&ada.state().store, &fake_main_key(), &fake_next_settings())?;
    let folder = LinkFolder::new_of(&bob.me());
    let grant = StorageGrant::Pass(PassGrant {
        pass: WritePass {
            key: fake_main_key(),
            session_token: "a pass of the fixture's".into(),
            dated_ms: now_ms()?,
        },
        link_slots: vec![LinkSlot {
            folder: folder.clone(),
            request_url: "https://unused.invalid/request".into(),
            answer_url: "https://unused.invalid/answer".into(),
        }],
    });
    let state = bob.state();
    hold_grant(&state.store, now_ms()?, grant)?;
    state
        .store
        .note_shown_link_code(&LINK_TOKEN, now_ms()? + 60 * 60 * 1000)?;
    state.store.put_link_folder(&LINK_TOKEN, &folder)
}

/// `name` still has its part of the move `expected` says was under way, if
/// one was.
pub fn ensure_still_moving_to_passes(name: &str, member: &Workspace, expected: &Value) -> Result<()> {
    if expected["main_key_on"] == name {
        ensure!(
            main_key(&member.state().store)?.as_ref() == Some(&fake_main_key()),
            "{name}'s main key is gone"
        );
    }
    if expected["pass_on"] == name {
        ensure!(!member.login()?.is_shared(), "{name}'s write pass is gone");
    }
    Ok(())
}

/// Refuses a store that keeps a main key, or settings to move to, other
/// than the fake ones.
pub fn ensure_only_a_fake_move(db: &Connection) -> Result<()> {
    if let Some(saved) = meta_value(db, MAIN_KEY_META)? {
        let key: StorageKey = serde_json::from_slice(&saved).context("reading the main key")?;
        ensure!(
            key == fake_main_key(),
            "the store keeps a main key other than the fake one"
        );
    }
    if let Some(saved) = meta_value(db, NEXT_SETTINGS_META)? {
        let next: BucketConfig = serde_json::from_slice(&saved).context("reading the next settings")?;
        ensure!(
            next == fake_next_settings(),
            "the store keeps bucket settings to move to other than the fake ones"
        );
    }
    Ok(())
}
