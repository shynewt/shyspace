//! The version in an invite, link code or recovery kit's prefix (`shy4_`,
//! `shyl2_`, `shyrec2_`). Every device in a workspace runs the same version,
//! so a code from any other is refused before it is read, saying which way
//! the other version lies.

use std::cmp::Ordering;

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
    pub version: u32,
    /// What the code is called in "This … was made by".
    pub name: &'static str,
    /// What to do about a code from an older version.
    pub if_older: &'static str,
    /// The refusal for text with no such prefix.
    pub unrecognised: &'static str,
}

impl CodeKind {
    pub fn prefix(&self) -> String {
        format!("{}{}_", self.tag, self.version)
    }

    /// What follows this version's prefix in `code`. A code with another
    /// version in its prefix is an [`OtherVersion`].
    pub fn payload<'a>(&self, code: &'a str) -> Result<&'a str> {
        let Some((ordering, payload)) = self.compared(code) else {
            bail!(self.unrecognised);
        };
        match ordering {
            Ordering::Equal => Ok(payload),
            Ordering::Less => bail!(OtherVersion(format!(
                "This {} was made by an older version of shyspace. {}",
                self.name, self.if_older
            ))),
            Ordering::Greater => bail!(OtherVersion(format!(
                "This {} was made by a newer version of shyspace. Update shyspace.",
                self.name
            ))),
        }
    }

    /// How the version in `code`'s prefix compares with ours, and what
    /// follows the prefix.
    fn compared<'a>(&self, code: &'a str) -> Option<(Ordering, &'a str)> {
        let rest = code.strip_prefix(self.tag)?;
        let digits_end = rest
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(rest.len());
        let (digits, after) = rest.split_at(digits_end);
        let payload = after.strip_prefix('_')?;
        if digits.is_empty() {
            return None;
        }
        // Digits that don't fit a u64 can only be a far newer version.
        let ordering = digits
            .parse::<u64>()
            .map_or(Ordering::Greater, |version| version.cmp(&u64::from(self.version)));
        Some((ordering, payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: CodeKind = CodeKind {
        tag: "shy",
        version: 4,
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
        assert_eq!(KIND.payload("shy4_abc").unwrap(), "abc");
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
            "shyl2_abc",
            "shyrec2_abc",
            " shy4_abc",
            "shy-4_abc",
        ] {
            assert_eq!(refusal(text), "not a shyspace invite code", "{text:?}");
        }
    }
}
