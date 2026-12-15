//! MLS merge time as the team grows: the admin merging its own commit, and
//! a member processing and merging it, each in one transaction of the MLS
//! store.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use iroh::SecretKey;

use super::scaled;
use crate::{
    membership::mls::{Mls, binding_by},
    storage::TEST_DB_KEY,
};

const GROUP: &[u8] = b"capacity-merges";
const MAP_KEY: [u8; 32] = [7; 32];
const ROUNDS: usize = 7;

struct Member {
    identity: SecretKey,
    mls: Mls,
}

impl Member {
    fn new(dir: &Path, name: &str) -> Self {
        let identity = SecretKey::generate();
        let db = dir.join(format!("{name}.db"));
        let mls = Mls::open(&db, TEST_DB_KEY, &identity, None, None).unwrap();
        Self { identity, mls }
    }

    fn join_request(&self) -> (Vec<u8>, Vec<u8>) {
        let key_package = self.mls.key_package().unwrap();
        let binding = binding_by(&self.identity, &key_package);
        (key_package, binding)
    }
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

#[test]
#[ignore = "capacity probe, see tests/capacity/mod.rs"]
fn merge_time_as_the_team_grows() {
    println!("\n== MLS merge time by team size (median of {ROUNDS} key-only commits) ==");
    println!("members | admin merge | member process and merge");
    for count in [scaled(100).max(3), scaled(500).max(3)] {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = Member::new(dir.path(), "admin");
        admin.mls.create_group(GROUP).unwrap();
        let key_packages = (0..count - 2)
            .map(|index| {
                let (key_package, binding) = Member::new(dir.path(), &format!("m{index}")).join_request();
                admin.mls.verify_key_package(&key_package, &binding).unwrap().1
            })
            .collect();
        admin
            .mls
            .commit_adds_and_removals(key_packages, &[], &[], &MAP_KEY)
            .unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let mut member = Member::new(dir.path(), "member");
        let (key_package, binding) = member.join_request();
        let (_, key_package) = admin.mls.verify_key_package(&key_package, &binding).unwrap();
        let (_, welcome) = admin.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let admin_key = admin.mls.signer_public().to_vec();
        member.mls.store_map_key(&MAP_KEY).unwrap();
        member
            .mls
            .join(
                &welcome,
                GROUP,
                &crate::signing::SigningKeys::derive(&admin.identity)
                    .unwrap()
                    .signer_id(),
                &admin_key,
            )
            .unwrap();
        assert_eq!(admin.mls.members().unwrap().len(), count);

        let mut admin_merges = Vec::new();
        let mut member_merges = Vec::new();
        for _ in 0..ROUNDS {
            let commit = admin.mls.update_keys(&[], &MAP_KEY).unwrap();
            let started = Instant::now();
            admin.mls.merge_pending_commit().unwrap();
            admin_merges.push(started.elapsed());
            member.mls.store_map_key(&MAP_KEY).unwrap();
            let started = Instant::now();
            member
                .mls
                .process_commit(&commit, &admin.identity.public(), |_| Ok(()))
                .unwrap();
            member_merges.push(started.elapsed());
        }
        println!(
            "{count:>7} | {:>11.1?} | {:>23.1?}",
            median(admin_merges),
            median(member_merges)
        );
    }
}
