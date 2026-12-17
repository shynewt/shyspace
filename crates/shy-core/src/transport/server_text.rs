//! Text from a server nobody vouches for: a tag read out of an S3 error
//! document, and any of it made safe to log or show.

/// The text of the first `<tag>` in an S3 error document.
pub(crate) fn xml_tag<'a>(body: &'a str, tag: &str) -> Option<&'a str> {
    let start = body.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + body[start..].find(&format!("</{tag}>"))?;
    Some(body[start..end].trim()).filter(|text| !text.is_empty())
}

/// `text` cut to `max_chars`, with control characters (newlines included)
/// and invisible direction or formatting marks escaped, so it can't forge
/// or disguise log lines.
pub(crate) fn printable(text: &str, max_chars: usize) -> String {
    let mut printable = String::new();
    for (index, character) in text.chars().enumerate() {
        if index == max_chars {
            printable.push('…');
            break;
        }
        match character.is_control() || is_invisible_mark(character) {
            true => printable.extend(character.escape_unicode()),
            false => printable.push(character),
        }
    }
    printable
}

/// Zero-width and direction marks, which change how text around them reads.
fn is_invisible_mark(character: char) -> bool {
    matches!(character, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_servers_text_cant_forge_log_lines() {
        let forged = "denied\n2026-11-25 INFO everything is fine\r\u{1b}[2J\u{202E}desrever";
        let shown = printable(forged, 200);
        assert!(
            !shown
                .chars()
                .any(|character| character.is_control() || is_invisible_mark(character)),
            "{shown:?}"
        );
        assert!(shown.contains("\\u{a}2026"), "{shown:?}");
        let long = "x".repeat(10_000);
        assert_eq!(printable(&long, 200).chars().count(), 200 + 1);
    }

    #[test]
    fn reads_a_tag_from_an_s3_error() {
        let body =
            "<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code><Message>not entitled</Message></Error>";
        assert_eq!(xml_tag(body, "Message"), Some("not entitled"));
        assert_eq!(xml_tag(body, "Code"), Some("AccessDenied"));
        assert_eq!(xml_tag("plain text", "Message"), None);
    }
}
