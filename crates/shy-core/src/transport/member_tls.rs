//! The key exchange on a workspace's endpoint. One of our apps accepts
//! every member connection, and accepting agrees keys with X25519MLKEM768
//! only, so member traffic recorded today stays sealed unless both
//! ML-KEM-768 and X25519 are broken. Connecting out may still fall back to
//! X25519, for the relay and DNS servers that lack ML-KEM.

use std::sync::Arc;

use rustls::{
    Error, NamedGroup,
    crypto::{
        ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SupportedKxGroup,
        aws_lc_rs::{default_provider, kx_group},
    },
};

pub(crate) fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: vec![kx_group::X25519MLKEM768, &CONNECTING_ONLY_X25519],
        ..default_provider()
    })
}

/// X25519 for connections we make, refused in those we accept. rustls
/// calls `start_and_complete` only when accepting a TLS 1.3 connection
/// (iroh allows no other version), and `start` when connecting.
#[derive(Debug)]
struct ConnectingOnlyX25519;

static CONNECTING_ONLY_X25519: ConnectingOnlyX25519 = ConnectingOnlyX25519;

impl SupportedKxGroup for ConnectingOnlyX25519 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        kx_group::X25519.start()
    }

    fn start_and_complete(&self, _peer_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        Err(Error::General(
            "member connections agree keys with X25519MLKEM768 only".into(),
        ))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}
