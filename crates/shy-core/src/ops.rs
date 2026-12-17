use std::time::{SystemTime, UNIX_EPOCH};

use crate::views::NotifyLevel;
use anyhow::{Context, Result};
use iroh::PublicKey;

use crate::transport::bucket::BucketConfig;
use serde::{Deserialize, Serialize};

pub type EntityId = String;

pub fn now_ms() -> Result<i64> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the system clock is set before 1970")?;
    Ok(i64::try_from(elapsed.as_millis())?)
}

pub(crate) const OWNER_PREFIX_BYTES: usize = 16;

pub fn new_random_id() -> String {
    hex::encode(rand::random::<[u8; 8]>())
}

/// Ids of channels, messages and pages start with their creator's key, so
/// nobody else can claim (and overwrite) an id they didn't create.
pub fn new_owned_id(author: &PublicKey) -> EntityId {
    format!("{}{}", owner_prefix(author), new_random_id())
}

/// A private message's id names its channel first; the owned part is last.
pub fn is_owned_by(id: &str, author: &PublicKey) -> bool {
    owned_part(id).is_some_and(|owned| owned.starts_with(&owner_prefix(author)))
}

/// The start of the creating device's key that an owned id carries.
pub fn owner_prefix_of(id: &str) -> Option<[u8; OWNER_PREFIX_BYTES]> {
    let prefix = hex::decode(owned_part(id)?.get(..2 * OWNER_PREFIX_BYTES)?).ok()?;
    prefix.try_into().ok()
}

fn owned_part(id: &str) -> Option<&str> {
    let owned = match crate::private::ids::is_private_id(id) {
        true => id.rsplit(['/', ':']).next().unwrap_or(id),
        false => id,
    };
    (owned.len() == 2 * OWNER_PREFIX_BYTES + 16).then_some(owned)
}

fn owner_prefix(author: &PublicKey) -> String {
    hex::encode(&author.as_bytes()[..OWNER_PREFIX_BYTES])
}

/// A single change to the workspace. Every variant merges without needing a
/// global order: names and titles are last-writer-wins by lamport clock,
/// reactions are per-author toggles, and doc updates are Yjs CRDT updates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Op {
    Profile {
        name: String,
        is_bot: bool,
    },
    ChannelCreate {
        id: EntityId,
        name: String,
    },
    Message {
        id: EntityId,
        channel: EntityId,
        text: String,
        reply_to: Option<EntityId>,
    },
    Reaction {
        message: EntityId,
        emoji: String,
        active: bool,
    },
    PageCreate {
        id: EntityId,
        parent: Option<EntityId>,
        title: String,
    },
    PageRename {
        id: EntityId,
        title: String,
    },
    /// A Yjs update from one page editing session. It may only add pieces
    /// for Yjs client `pages::client_id(author, page, nonce)`, so nobody can
    /// write under someone else's editor.
    DocUpdate {
        page: EntityId,
        nonce: [u8; crate::pages::CLIENT_ID_NONCE_BYTES],
        update: Vec<u8>,
    },
    /// New bucket settings (for example rotated keys). Admin only; members
    /// ignore it from anyone else. Removed members can't read it.
    StorageSettings {
        bucket: BucketConfig,
    },
    /// New text for a message. Only its author may edit it.
    MessageEdit {
        id: EntityId,
        text: String,
    },
    /// Anyone may rename a channel; the latest rename wins.
    ChannelRename {
        id: EntityId,
        name: String,
    },
    /// Deletes whatever `id` names: a message, a channel (with its messages)
    /// or a page. Deletes are permanent and win over everything else about
    /// their target, whatever order ops arrive in. The owner or the admin
    /// may delete.
    Delete {
        id: EntityId,
    },
    /// The author's own status: emoji and text, until a time, and which
    /// alerts they want meanwhile. Empty emoji and text clear it.
    Status {
        emoji: String,
        text: String,
        until_ms: Option<i64>,
        alerts: StatusAlerts,
    },
    /// The author's public key for receiving private channel keys. The latest
    /// one wins; their device keeps every secret it announced.
    SealingKey {
        public: Vec<u8>,
    },
    /// Private channel keys, sealed once for all of their recipients.
    KeyGrant {
        grant: crate::private::crypto::SealedGrant,
    },
    /// An op in a private channel or DM, readable only by its members.
    Sealed {
        payload: crate::private::crypto::SealedPayload,
    },
    /// The author's own profile details. The latest one wins.
    ProfileDetails {
        details: crate::profile::ProfileDetails,
    },
    /// A file shared in a channel or DM. Its bytes are encrypted in the
    /// bucket; this op holds the key, so it is as private as its place.
    File {
        file: crate::files::SharedFile,
    },
    /// The author's own picture; `None` removes it. The latest one wins.
    ProfilePicture {
        picture: Option<crate::files::blob::BlobRef>,
    },
    /// A new name for a shared file. Only its sharer may rename it; the
    /// latest rename wins.
    FileRename {
        id: EntityId,
        name: String,
    },
    /// The workspace's icon; `None` shows its first letter instead. Admin
    /// only; the latest one wins.
    WorkspaceIcon {
        picture: Option<crate::files::blob::BlobRef>,
    },
    /// The theme and accent members see unless they choose their own;
    /// `None` leaves the app's default. Admin only; the latest one wins. The
    /// names are bounded (`is_look_name`), not interpreted: an app shows a
    /// name it doesn't know as its default.
    WorkspaceLook {
        theme: Option<String>,
        accent: Option<String>,
    },
    /// A request about the author's person's devices, which the admin's app
    /// acts on (`membership/device_change.rs`).
    DeviceChange {
        change: crate::membership::device_change::DeviceChange,
    },
    /// The author device's own key for receiving its person's secrets from
    /// its siblings, never used for anything else. The latest one wins.
    DeviceKey {
        public: Vec<u8>,
    },
    /// The author's person's secrets, each wrap for one sibling device.
    PersonSecrets {
        wraps: Vec<crate::private::person_secrets::SecretsWrap>,
    },
    /// A new key for the author's person, made after one of their devices
    /// was removed, with its secret wrapped to each remaining sibling.
    PersonKey {
        public: Vec<u8>,
        wraps: Vec<crate::private::person_secrets::SecretsWrap>,
    },
}

const MAX_LOOK_NAME_CHARS: usize = 24;

/// Whether `name` may name a theme or accent: 1 to 24 lowercase letters.
pub fn is_look_name(name: &str) -> bool {
    (1..=MAX_LOOK_NAME_CHARS).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_lowercase())
}

/// An op that is validly signed but breaks a rule (someone else's id, an
/// admin-only change, a damaged page update). Every replica reaches the same
/// verdict, so it is skipped rather than retried. Other errors (a full disk,
/// say) are not rule violations and must not cause a skip.
#[derive(Debug)]
pub struct RuleViolation(pub String);

impl std::fmt::Display for RuleViolation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for RuleViolation {}

/// The largest number the store can hold (SQLite integers are signed).
/// Numbers from others above it break a rule instead of failing the write.
pub(crate) const MAX_STORED_NUMBER: u64 = i64::MAX as u64;

pub(crate) fn rule_violation(reason: impl Into<String>) -> anyhow::Error {
    RuleViolation(reason.into()).into()
}

impl Op {
    /// Every id this op creates, changes or points at.
    pub fn named_ids(&self) -> Vec<&str> {
        match self {
            Op::ChannelCreate { id, .. }
            | Op::PageRename { id, .. }
            | Op::MessageEdit { id, .. }
            | Op::FileRename { id, .. }
            | Op::ChannelRename { id, .. }
            | Op::Delete { id } => vec![id],
            Op::Message {
                id,
                channel,
                reply_to,
                ..
            } => [Some(id), Some(channel), reply_to.as_ref()]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect(),
            Op::Reaction { message, .. } => vec![message],
            Op::PageCreate { id, parent, .. } => [Some(id), parent.as_ref()]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect(),
            Op::DocUpdate { page, .. } => vec![page],
            Op::File { file } => [Some(&file.id), Some(&file.place), file.message.as_ref()]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect(),
            Op::Profile { .. }
            | Op::StorageSettings { .. }
            | Op::Status { .. }
            | Op::SealingKey { .. }
            | Op::KeyGrant { .. }
            | Op::Sealed { .. }
            | Op::ProfileDetails { .. }
            | Op::ProfilePicture { .. }
            | Op::WorkspaceIcon { .. }
            | Op::WorkspaceLook { .. }
            | Op::DeviceChange { .. }
            | Op::DeviceKey { .. }
            | Op::PersonSecrets { .. }
            | Op::PersonKey { .. } => Vec::new(),
        }
    }

    /// The signature an op of this kind must carry: Ed25519 alone for the
    /// kinds written many times a day, hybrid for the rest. `None` for a
    /// sealed op and a delete, judged when they apply: by the private op
    /// inside, and by whose item goes.
    pub fn signature_kind(&self) -> Option<SignatureKind> {
        match self {
            Op::Message { .. }
            | Op::MessageEdit { .. }
            | Op::Reaction { .. }
            | Op::File { .. }
            | Op::FileRename { .. }
            | Op::DocUpdate { .. }
            | Op::PageCreate { .. }
            | Op::PageRename { .. }
            | Op::Status { .. } => Some(SignatureKind::Ed25519),
            Op::Profile { .. }
            | Op::ProfileDetails { .. }
            | Op::ProfilePicture { .. }
            | Op::ChannelCreate { .. }
            | Op::ChannelRename { .. }
            | Op::StorageSettings { .. }
            | Op::WorkspaceIcon { .. }
            | Op::WorkspaceLook { .. }
            | Op::SealingKey { .. }
            | Op::DeviceKey { .. }
            | Op::PersonKey { .. }
            | Op::PersonSecrets { .. }
            | Op::KeyGrant { .. }
            | Op::DeviceChange { .. } => Some(SignatureKind::Hybrid),
            Op::Sealed { .. } | Op::Delete { .. } => None,
        }
    }
}

/// How an op is signed. Ops that hand over keys, change devices, run a
/// private channel or name a person, a channel or the workspace are hybrid,
/// so forging Ed25519 alone can't make one. The kinds written many times a day stay
/// Ed25519 alone: forging one only puts words in someone's mouth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureKind {
    Ed25519,
    Hybrid,
}

impl SignatureKind {
    /// How an op carrying `hybrid_number` is signed: only a hybrid one has
    /// a number.
    pub fn of(hybrid_number: Option<u64>) -> Self {
        match hybrid_number {
            Some(_) => Self::Hybrid,
            None => Self::Ed25519,
        }
    }
}

/// What the author signs and the epoch key encrypts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpBody {
    pub lamport: u64,
    pub timestamp_ms: i64,
    pub op: Op,
}

/// The unit that travels over gossip and sits in the bucket. Only the header
/// is readable without the workspace keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    /// [`crate::crypto::OP_FORMAT`] when sealed. Every later format keeps
    /// these clear fields as they are, so any version can read who wrote
    /// it and that it is newer.
    pub format: u32,
    pub author: PublicKey,
    pub seq: u64,
    pub epoch: u64,
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

/// The most a sealed page update may take: room for a very large paste.
pub const MAX_PAGE_UPDATE_BYTES: usize = 4 * 1024 * 1024;
/// The most any other sealed op may take. The longest message fits with
/// room to spare, and a key grant to the most people takes about 255 KB.
pub const MAX_OP_BYTES: usize = 256 * 1024;

impl Envelope {
    /// This envelope without its content, as kept for one refused for its
    /// size. Sealing always adds an authentication tag, so empty content
    /// can only mean this.
    pub fn header_only(&self) -> Envelope {
        Envelope {
            ciphertext: Vec::new(),
            ..self.clone()
        }
    }

    /// Whether this envelope, holding `op`, is within the size limit for its
    /// kind. Others refuse bigger ones, so every device keeps the same log.
    pub fn fits_size_limit(&self, op: &Op) -> bool {
        let limit = match op {
            Op::DocUpdate { .. } => MAX_PAGE_UPDATE_BYTES,
            _ => MAX_OP_BYTES,
        };
        self.ciphertext.len() <= limit
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedOp {
    pub author: PublicKey,
    pub seq: u64,
    /// The membership epoch it was sealed in.
    pub epoch: u64,
    /// Its number among its author's hybrid ops; `None` when it is signed
    /// with Ed25519 alone.
    pub hybrid_number: Option<u64>,
    pub body: OpBody,
}

impl VerifiedOp {
    pub fn signature_kind(&self) -> SignatureKind {
        SignatureKind::of(self.hybrid_number)
    }
}

const MAX_CHANNEL_NAME_CHARS: usize = 80;
/// Longest message or edit, like Slack's. Longer text from others is cut
/// rather than refused, the same on every device, so the message still
/// exists and its author's later ops aren't held up.
pub const MAX_MESSAGE_CHARS: usize = 40_000;
pub const MAX_PAGE_TITLE_CHARS: usize = 200;

/// `text` cut to at most `max` characters, the same way on every device.
pub(crate) fn cut_to(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}
const MAX_STATUS_TEXT_CHARS: usize = 100;
pub const MAX_PROFILE_NAME_CHARS: usize = 80;
/// Enough for any emoji sequence, and for a custom emoji's `:name:` later.
pub const MAX_EMOJI_CHARS: usize = 32;
/// Distinct reactions one member keeps on one message; more would only crowd it.
pub const MAX_REACTIONS_PER_AUTHOR: usize = 20;
/// The longest id an op may name. Real ones are under about 120 (a private
/// message's), so only forged ops come near.
pub const MAX_ID_CHARS: usize = 200;
/// How much of a page goes into the search index.
pub const MAX_INDEXED_PAGE_CHARS: usize = 200_000;

/// Emoji keep their joiners (U+200D); everything else invisible goes.
fn is_visible_in_emoji(c: char) -> bool {
    (!c.is_control() && !is_invisible_format_char(c)) || c == '\u{200D}'
}

/// An emoji from someone else, as every device shows it: without control or
/// invisible characters, cut short.
pub fn clean_emoji(raw: &str) -> String {
    raw.chars()
        .filter(|c| is_visible_in_emoji(*c))
        .take(MAX_EMOJI_CHARS)
        .collect()
}

/// A display name from someone else, as every device shows it. Besides what
/// `clean_emoji` drops, tag characters go: they only matter inside flag
/// emoji, and in a name they're invisible.
pub fn clean_display_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| is_visible_in_name(*c))
        .take(MAX_PROFILE_NAME_CHARS)
        .collect()
}

/// A page title from someone else, as every device shows it: like a name,
/// without line breaks or invisible characters, cut short. The zero-width
/// non-joiner stays: Persian spelling needs it, and it can't reorder text.
pub fn clean_page_title(raw: &str) -> String {
    raw.chars()
        .filter(|c| is_visible_in_name(*c) || *c == '\u{200C}')
        .take(MAX_PAGE_TITLE_CHARS)
        .collect()
}

/// Whether `c` may show in a name or other short text about a person.
pub(crate) fn is_visible_in_name(c: char) -> bool {
    is_visible_in_emoji(c) && !('\u{E0020}'..='\u{E007F}').contains(&c)
}

const MAX_STATUS_EMOJI_CHARS: usize = 16;

/// Which alerts a status lets through. The variant order is part of the
/// format: earlier builds stored a busy flag here, and `false`/`true` read as
/// `All`/`Nothing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatusAlerts {
    All = 0,
    Nothing = 1,
    Mentions = 2,
}

impl From<NotifyLevel> for StatusAlerts {
    fn from(level: NotifyLevel) -> Self {
        match level {
            NotifyLevel::All => StatusAlerts::All,
            NotifyLevel::Mentions => StatusAlerts::Mentions,
            NotifyLevel::Nothing => StatusAlerts::Nothing,
        }
    }
}

impl TryFrom<u8> for StatusAlerts {
    type Error = anyhow::Error;

    fn try_from(stored: u8) -> anyhow::Result<Self> {
        match stored {
            0 => Ok(StatusAlerts::All),
            1 => Ok(StatusAlerts::Nothing),
            2 => Ok(StatusAlerts::Mentions),
            other => anyhow::bail!("unknown status alert level {other}"),
        }
    }
}

impl From<StatusAlerts> for NotifyLevel {
    fn from(alerts: StatusAlerts) -> Self {
        match alerts {
            StatusAlerts::All => NotifyLevel::All,
            StatusAlerts::Mentions => NotifyLevel::Mentions,
            StatusAlerts::Nothing => NotifyLevel::Nothing,
        }
    }
}

/// Whether `text` is only emoji, with their joiners, variation selectors,
/// skin tones and keycaps, so it can't read as words: no letters, no digits
/// outside a keycap (1️⃣), no spaces, no ASCII punctuation, and at most one
/// flag. A few emoji that Unicode files as letters, like ℹ️, don't pass.
pub fn is_emoji_only(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    !chars.is_empty()
        && has_at_most_one_flag(&chars)
        && chars.iter().enumerate().all(|(index, &c)| {
            if c.is_ascii_digit() || c == '#' || c == '*' {
                return matches!(
                    &chars[index + 1..],
                    ['\u{20E3}', ..] | ['\u{FE0F}', '\u{20E3}', ..]
                );
            }
            !(c.is_alphanumeric() || c.is_whitespace() || c.is_ascii_punctuation() || c.is_control())
        })
}

/// Regional-indicator letters make a flag in pairs, but joined or chained
/// they spell words ("🇴🇰🇦🇾"), so there may only be one pair, side by side.
fn has_at_most_one_flag(chars: &[char]) -> bool {
    let letters: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(_, c)| ('\u{1F1E6}'..='\u{1F1FF}').contains(*c))
        .map(|(index, _)| index)
        .collect();
    match letters.as_slice() {
        [] => true,
        [first, second] => second - first == 1,
        _ => false,
    }
}

/// A status shows next to the author's name everywhere: bounded, on one
/// line, and free of characters that hide or reorder text. Its emoji is
/// emoji only, so it can't read as words beside the name.
pub fn is_valid_status(emoji: &str, text: &str) -> bool {
    let is_sneaky = |c: char| {
        c.is_control()
            || matches!(c, '\u{2028}' | '\u{2029}')
            || (c != '\u{200D}' && is_invisible_format_char(c))
    };
    emoji.chars().count() <= MAX_STATUS_EMOJI_CHARS
        && (emoji.is_empty() || is_emoji_only(emoji))
        && text.chars().count() <= MAX_STATUS_TEXT_CHARS
        && !emoji.chars().chain(text.chars()).any(is_sneaky)
}

/// Turns what someone typed into a channel name: lowercase, words joined by
/// dashes, no leading `#`.
pub fn normalize_channel_name(raw: &str) -> anyhow::Result<String> {
    let name = raw
        .trim()
        .trim_start_matches('#')
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    anyhow::ensure!(
        is_valid_channel_name(&name),
        "channel names use letters, numbers, dashes, dots and underscores (up to {MAX_CHANNEL_NAME_CHARS})"
    );
    Ok(name)
}

/// The rule every channel name from anyone follows, created or renamed. Names
/// reach everyone's sidebar: no control or invisible characters, bounded
/// length.
pub fn is_valid_channel_name(name: &str) -> bool {
    let length = name.chars().count();
    (1..=MAX_CHANNEL_NAME_CHARS).contains(&length)
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Zero-width and text-direction characters, which can disguise a name.
pub(crate) fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            // Blank-looking fillers, joiners and separators.
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{3164}'
            | '\u{FFA0}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::{
        membership::device_change::DeviceChange,
        private::ops::{OwnerChange, PrivateOp},
        signing::HybridSignature,
    };

    #[test]
    fn statuses_saved_as_busy_or_not_still_read_the_same() {
        // Earlier builds stored a busy flag where the alert level now is.
        for (was_busy, alerts) in [(false, StatusAlerts::All), (true, StatusAlerts::Nothing)] {
            let old = postcard::to_stdvec(&("🎧", "Focus", None::<i64>, was_busy)).unwrap();
            let new = postcard::to_stdvec(&("🎧", "Focus", None::<i64>, alerts)).unwrap();
            assert_eq!(old, new);
        }
    }

    #[test]
    fn profile_ops_written_before_profile_details_still_read() {
        // Op::Profile { name: "Ada", is_bot: false } as every version wrote it.
        let written = [0, 3, b'A', b'd', b'a', 0];
        let op: Op = postcard::from_bytes(&written).unwrap();
        assert_eq!(
            op,
            Op::Profile {
                name: "Ada".into(),
                is_bot: false
            }
        );
    }

    /// An enum's name and its kinds, in order.
    pub(crate) type KindsOf = (&'static str, &'static [&'static str]);

    /// The kinds of each enum in an op's body at each view rules version,
    /// oldest first. An op is stored with its kinds' positions, so kinds are
    /// only added at the end. An older version keeps an op with a kind it
    /// doesn't know unread, and only a rebuild under newer view rules applies
    /// it, so new kinds come in a new entry with raised `VIEW_RULES`. Each
    /// release's fixture records the entry it was made under, which pins it.
    pub(crate) const KINDS_AT_EACH_VIEW_RULES: &[(u8, &[KindsOf])] = &[(
        10,
        &[
            (
                "Op",
                &[
                    "Profile",
                    "ChannelCreate",
                    "Message",
                    "Reaction",
                    "PageCreate",
                    "PageRename",
                    "DocUpdate",
                    "StorageSettings",
                    "MessageEdit",
                    "ChannelRename",
                    "Delete",
                    "Status",
                    "SealingKey",
                    "KeyGrant",
                    "Sealed",
                    "ProfileDetails",
                    "File",
                    "ProfilePicture",
                    "FileRename",
                    "WorkspaceIcon",
                    "WorkspaceLook",
                    "DeviceChange",
                    "DeviceKey",
                    "PersonSecrets",
                    "PersonKey",
                ],
            ),
            (
                "PrivateOp",
                &["Create", "Owner", "OwnerDelete", "Leave", "Content", "Joined"],
            ),
            ("OwnerChange", &["Add", "Remove", "Rotate", "HandOver", "Claim"]),
            ("DeviceChange", &["Link", "Remove"]),
            ("StatusAlerts", &["All", "Nothing", "Mentions"]),
            ("HybridSignature", &["Ed25519MlDsa65"]),
        ],
    )];

    #[test]
    fn a_new_kind_in_an_op_comes_with_new_view_rules() {
        for pair in KINDS_AT_EACH_VIEW_RULES.windows(2) {
            let [(older_rules, older), (newer_rules, newer)] = pair else {
                unreachable!("windows of two")
            };
            assert!(newer_rules > older_rules, "each entry raises the view rules");
            assert_ne!(older, newer, "an entry raises the view rules only for new kinds");
            for (name, kinds) in *older {
                let (_, newer_kinds) = newer
                    .iter()
                    .find(|(newer_name, _)| newer_name == name)
                    .unwrap_or_else(|| panic!("{name} left the history"));
                assert!(
                    newer_kinds.starts_with(kinds),
                    "{name}'s kinds were reordered or removed"
                );
            }
        }
        let (rules, kinds) = KINDS_AT_EACH_VIEW_RULES.last().expect("the history isn't empty");
        assert_eq!(
            (*rules, kinds.to_vec()),
            (crate::storage::VIEW_RULES, kinds_now()),
            "the kinds in an op changed: add an entry with the new kinds at the end of their \
             enum and raise VIEW_RULES to it; never reorder or remove a kind"
        );
    }

    /// The kinds of each enum in an op's body, as the code has them now.
    pub(crate) fn kinds_now() -> Vec<KindsOf> {
        vec![
            ("Op", variant_names::<Op>()),
            ("PrivateOp", variant_names::<PrivateOp>()),
            ("OwnerChange", variant_names::<OwnerChange>()),
            ("DeviceChange", variant_names::<DeviceChange>()),
            ("StatusAlerts", variant_names::<StatusAlerts>()),
            // Inside a device link's identity binding, as bytes.
            ("HybridSignature", variant_names::<HybridSignature>()),
        ]
    }

    /// The variants serde's derive names for `T`, in their order.
    fn variant_names<T: serde::de::DeserializeOwned>() -> &'static [&'static str] {
        let names = Cell::new(None);
        assert!(T::deserialize(VariantNames(&names)).is_err());
        names.get().expect("the type is an enum")
    }

    /// Takes the variant names serde's derive hands an enum's deserializer, then stops.
    struct VariantNames<'a>(&'a Cell<Option<&'static [&'static str]>>);

    impl<'de> serde::Deserializer<'de> for VariantNames<'_> {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: serde::de::Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("not an enum"))
        }

        fn deserialize_enum<V: serde::de::Visitor<'de>>(
            self,
            _name: &'static str,
            variants: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Self::Error> {
            self.0.set(Some(variants));
            Err(serde::de::Error::custom("only the names were wanted"))
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct seq tuple tuple_struct map struct identifier
            ignored_any
        }
    }
}
