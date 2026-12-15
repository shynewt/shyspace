//! Commit sizes: the bytes of the admin's commits, a Welcome and a key
//! package as the team grows, at the MLS layer. Every member downloads
//! every commit, and the recovery snapshot and the storage hand-over carry
//! them.

use std::path::Path;

use iroh::SecretKey;

use super::scaled;
use crate::{
    membership::mls::{Mls, binding_by},
    storage::TEST_DB_KEY,
};

const GROUP: &[u8] = b"capacity-commits";
const MAP_KEY: [u8; 32] = [7; 32];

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

    fn id(&self) -> iroh::PublicKey {
        self.identity.public()
    }

    /// A key package and identity binding, as a join request carries them.
    fn join_request(&self) -> (Vec<u8>, Vec<u8>) {
        let key_package = self.mls.key_package().unwrap();
        let binding = binding_by(&self.identity, &key_package);
        (key_package, binding)
    }
}

#[test]
#[ignore = "capacity probe, see tests/capacity/mod.rs"]
fn commit_sizes_as_the_team_grows() {
    println!("\n== Commit sizes by team size ==");
    println!("members | key package | add | Welcome | removal | key-only");
    for count in [scaled(100).max(3), scaled(500).max(3)] {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = Member::new(dir.path(), "admin");
        admin.mls.create_group(GROUP).unwrap();
        let others: Vec<Member> = (0..count - 2)
            .map(|index| Member::new(dir.path(), &format!("m{index}")))
            .collect();
        let key_packages = others
            .iter()
            .map(|member| {
                let (key_package, binding) = member.join_request();
                admin.mls.verify_key_package(&key_package, &binding).unwrap().1
            })
            .collect();
        admin
            .mls
            .commit_adds_and_removals(key_packages, &[], &[], &MAP_KEY)
            .unwrap();
        admin.mls.merge_pending_commit().unwrap();

        let mut last = Member::new(dir.path(), "last");
        let (key_package, binding) = last.join_request();
        let key_package_bytes = key_package.len();
        let (_, key_package) = admin.mls.verify_key_package(&key_package, &binding).unwrap();
        let (add, welcome) = admin.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let admin_key = admin.mls.signer_public().to_vec();
        last.mls.store_map_key(&MAP_KEY).unwrap();
        last.mls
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

        let removal = admin
            .mls
            .remove_members(&[others[0].id()], &[], &MAP_KEY)
            .unwrap();
        admin.mls.merge_pending_commit().unwrap();
        last.mls
            .process_commit(&removal, &admin.id(), |_| Ok(()))
            .unwrap();
        let key_only = admin.mls.update_keys(&[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        last.mls
            .process_commit(&key_only, &admin.id(), |_| Ok(()))
            .unwrap();
        assert_eq!(last.mls.epoch_key().unwrap(), admin.mls.epoch_key().unwrap());

        println!(
            "{count:>7} | {key_package_bytes:>9} B | {:>7} B | {:>9} B | {:>9} B | {:>9} B",
            add.len(),
            welcome.len(),
            removal.len(),
            key_only.len(),
        );
    }
}
