//! The version in an invite, link code or recovery kit's prefix (`shy5_`,
//! `shyl3_`, `shyrec3_`). A code from a version this one doesn't accept is
//! refused before it is read, saying which way that version lies. An invite
//! or link code to a workspace with write passes has a newer version than
//! one to a workspace without, though both read the same: an app from
//! before passes couldn't write there. A recovery kit is kept for years, so
//! every kit since 0.1.8 stays accepted.

use anyhow::{Result, bail};

/// A code made by another version of shyspace.
#[derive(Debug)]
pub struct OtherVersion(String);

impl std::fmt::Display for OtherVersion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for OtherVersion {}

pub(crate) struct CodeKind {
    /// The prefix up to its version number.
    pub tag: &'static str,
    /// The newest version this app writes and reads.
    pub version: u32,
    /// The oldest version this app still reads.
    pub oldest_accepted: u32,
    /// What the code is called in "This … was made by".
    pub name: &'static str,
    /// What to do about a code from an older version.
    pub if_older: &'static str,
    /// The refusal for text with no such prefix.
    pub unrecognised: &'static str,
}

impl CodeKind {
    pub fn prefix(&self) -> String {
        self.prefix_of(self.version)
    }

    /// The prefix of a code any app since `version` can use.
    pub fn prefix_of(&self, version: u32) -> String {
        format!("{}{version}_", self.tag)
    }

    /// The version in `code`'s prefix and what follows it. A code from a
    /// version outside what this app accepts is an [`OtherVersion`].
    pub fn payload<'a>(&self, code: &'a str) -> Result<(u32, &'a str)> {
        let Some((version, payload)) = self.versioned(code) else {
            bail!(self.unrecognised);
        };
        match version {
            Some(version) if (self.oldest_accepted..=self.version).contains(&version) => {
                Ok((version, payload))
            }
            Some(version) if version < self.oldest_accepted => bail!(OtherVersion(format!(
                "This {} was made by an older version of shyspace. {}",
                self.name, self.if_older
            ))),
            _ => bail!(OtherVersion(format!(
                "This {} was made by a newer version of shyspace. Update shyspace.",
                self.name
            ))),
        }
    }

    /// The version in `code`'s prefix, `None` if too large for a `u32` (so
    /// far newer), and what follows the prefix.
    fn versioned<'a>(&self, code: &'a str) -> Option<(Option<u32>, &'a str)> {
        let rest = code.strip_prefix(self.tag)?;
        let digits_end = rest
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(rest.len());
        let (digits, after) = rest.split_at(digits_end);
        let payload = after.strip_prefix('_')?;
        if digits.is_empty() {
            return None;
        }
        Some((digits.parse::<u32>().ok(), payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: CodeKind = CodeKind {
        tag: "shy",
        version: 4,
        oldest_accepted: 4,
        name: "invite",
        if_older: "Ask for a new one.",
        unrecognised: "not a shyspace invite code",
    };

    fn refusal(code: &str) -> String {
        KIND.payload(code).unwrap_err().to_string()
    }

    #[test]
    fn this_versions_code_gives_what_follows_its_prefix() {
        assert_eq!(KIND.prefix(), "shy4_");
        assert_eq!(KIND.payload("shy4_abc").unwrap(), (4, "abc"));
    }

    #[test]
    fn a_code_from_an_older_version_still_accepted_gives_its_version() {
        let kept = CodeKind {
            oldest_accepted: 2,
            ..KIND
        };

        assert_eq!(kept.payload("shy2_abc").unwrap(), (2, "abc"));
        assert_eq!(kept.payload("shy3_abc").unwrap(), (3, "abc"));
        assert!(kept.payload("shy1_abc").unwrap_err().is::<OtherVersion>());
        assert!(kept.payload("shy5_abc").unwrap_err().is::<OtherVersion>());
    }

    #[test]
    fn a_code_from_an_older_version_says_so() {
        for code in ["shy3_abc", "shy2_abc", "shy0_"] {
            let error = KIND.payload(code).unwrap_err();

            assert!(error.is::<OtherVersion>(), "{code}");
            assert_eq!(
                error.to_string(),
                "This invite was made by an older version of shyspace. Ask for a new one.",
                "{code}"
            );
        }
    }

    #[test]
    fn a_code_from_a_newer_version_asks_for_an_update() {
        for code in ["shy5_abc", "shy40_abc", "shy99999999999999999999999_abc"] {
            let error = KIND.payload(code).unwrap_err();

            assert!(error.is::<OtherVersion>(), "{code}");
            assert_eq!(
                error.to_string(),
                "This invite was made by a newer version of shyspace. Update shyspace.",
                "{code}"
            );
        }
    }

    #[test]
    fn text_without_a_versioned_prefix_isnt_a_code() {
        for text in [
            "",
            "hello",
            "shy_abc",
            "shy4abc",
            "shyl3_abc",
            "shyrec3_abc",
            " shy4_abc",
            "shy-4_abc",
        ] {
            assert_eq!(refusal(text), "not a shyspace invite code", "{text:?}");
        }
    }
}
