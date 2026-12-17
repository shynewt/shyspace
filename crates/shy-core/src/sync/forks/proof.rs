//! How a fork proof is written: its format number first, read before
//! anything else, so a later version can change all that follows it.

use anyhow::Result;
use serde::Deserialize;

use crate::{ops::Envelope, storage::FORK_PROOF_FORMAT};

/// The oldest proof format this version reads: 0.1.8's, for good, as the
/// bucket keeps proofs for years.
const OLDEST_FORK_PROOF_FORMAT: u32 = 1;

/// Two versions of one op, each one byte-for-byte as it arrived.
#[derive(Deserialize)]
pub(super) struct ForkProof {
    pub first: Envelope,
    pub second: Envelope,
}

pub(super) enum Read {
    Proof(Box<ForkProof>),
    /// Written by a newer version, in this format: it can't be judged here.
    Newer(u32),
    /// In a format older than any this version reads: it proves nothing.
    Older,
    Unreadable,
}

pub(crate) fn encode_fork_proof(first: &Envelope, second: &Envelope) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(FORK_PROOF_FORMAT, first, second))?)
}

pub(super) fn read(bytes: &[u8]) -> Read {
    let Ok((format, rest)) = postcard::take_from_bytes::<u32>(bytes) else {
        return Read::Unreadable;
    };
    if format > FORK_PROOF_FORMAT {
        return Read::Newer(format);
    }
    if format < OLDEST_FORK_PROOF_FORMAT {
        return Read::Older;
    }
    match postcard::from_bytes(rest) {
        Ok(proof) => Read::Proof(Box::new(proof)),
        Err(_) => Read::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORED_VERSIONS: [&[u8]; 2] = [
        include_bytes!("../../crypto/envelope_v3_ed25519.bin"),
        include_bytes!("../../crypto/envelope_v3_hybrid.bin"),
    ];

    fn stored_versions() -> [Envelope; 2] {
        STORED_VERSIONS.map(|bytes| postcard::from_bytes(bytes).unwrap())
    }

    /// A proof written once and kept, of the two stored envelopes (one op
    /// signed both ways): every later version must read it the same way,
    /// as the bucket holds proofs for good.
    #[test]
    fn a_stored_proof_keeps_reading() {
        let stored = include_bytes!("fork_proof_v1.bin");

        let Read::Proof(proof) = read(stored) else {
            panic!("the stored proof doesn't read");
        };

        assert_eq!(postcard::take_from_bytes::<u32>(stored).unwrap().0, 1);
        let [first, second] = stored_versions();
        assert_eq!((proof.first, proof.second), (first.clone(), second.clone()));
        assert_eq!(
            encode_fork_proof(&first, &second).unwrap(),
            stored,
            "one encoding"
        );
    }

    #[test]
    fn a_proof_in_a_newer_format_is_only_a_hint() {
        let [first, second] = stored_versions();
        let current = encode_fork_proof(&first, &second).unwrap();
        let (_, rest) = postcard::take_from_bytes::<u32>(&current).unwrap();
        let newer = [
            postcard::to_stdvec(&(FORK_PROOF_FORMAT + 1)).unwrap().as_slice(),
            rest,
        ]
        .concat();

        let claimed = FORK_PROOF_FORMAT + 1;
        assert!(matches!(read(&newer), Read::Newer(format) if format == claimed));
        assert!(
            matches!(read(&newer[..1]), Read::Newer(format) if format == claimed),
            "whatever follows"
        );
    }

    #[test]
    fn a_proof_in_an_older_format_reads_as_older_and_one_cut_short_as_unreadable() {
        let [first, second] = stored_versions();
        let current = encode_fork_proof(&first, &second).unwrap();
        let (_, rest) = postcard::take_from_bytes::<u32>(&current).unwrap();
        let older = [postcard::to_stdvec(&0u32).unwrap().as_slice(), rest].concat();

        assert!(matches!(read(&older), Read::Older));
        assert!(matches!(read(&current[..current.len() - 1]), Read::Unreadable));
        assert!(matches!(read(&[]), Read::Unreadable));
    }

    /// Writes the stored proof's file. Run by hand only, once per format.
    #[test]
    #[ignore = "writes the stored proof's file"]
    fn write_the_stored_proof() {
        let [first, second] = stored_versions();
        crate::tests::samples::write_new_sample(
            &format!("{}/src/sync/forks/fork_proof_v1.bin", env!("CARGO_MANIFEST_DIR")),
            &encode_fork_proof(&first, &second).unwrap(),
        );
    }
}
