//! Cuts the entries a listing page names in a way the S3 client can't read.
//! Names are read as the client reads them (`quick_xml::de`): the text,
//! CDATA and references inside the name tag, for the XML version the page
//! declares, untrimmed.

use std::{borrow::Cow, ops::Range};

use object_store::path::Path;
use quick_xml::{
    Reader, XmlVersion,
    escape::resolve_predefined_entity,
    events::{BytesRef, Event},
};
use tracing::debug;

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// `page` with its unreadable entries cut out, or `None` to keep it as it
/// is: when every entry is readable, or when the page isn't XML this can
/// read, which the client then refuses as it would without this filter.
pub(super) fn readable_page(page: &[u8]) -> Option<Vec<u8>> {
    let cuts = unreadable_entries(page)?;
    if cuts.is_empty() {
        return None;
    }
    debug!(
        "skipping {} listed names the bucket client can't read",
        cuts.len()
    );
    let mut kept = Vec::with_capacity(page.len());
    let mut from = 0;
    for cut in cuts {
        kept.extend_from_slice(&page[from..cut.start]);
        from = cut.end;
    }
    kept.extend_from_slice(&page[from..]);
    Some(kept)
}

/// A listed object (`<Contents>`, named by `<Key>`) or folder
/// (`<CommonPrefixes>`, named by `<Prefix>`) being read.
struct Entry {
    starts_at: usize,
    name_tag: &'static [u8],
    name: String,
    has_undecodable_name: bool,
    is_in_name: bool,
}

impl Entry {
    fn starting(tag: &[u8], starts_at: usize) -> Option<Self> {
        let name_tag: &'static [u8] = match tag {
            b"Contents" => b"Key",
            b"CommonPrefixes" => b"Prefix",
            _ => return None,
        };
        Some(Self {
            starts_at,
            name_tag,
            name: String::new(),
            has_undecodable_name: false,
            is_in_name: false,
        })
    }

    /// `None` is a part the client fails to decode, which fails its page.
    fn add_to_name(&mut self, part: Option<Cow<'_, str>>) {
        match part {
            Some(part) => self.name.push_str(&part),
            None => self.has_undecodable_name = true,
        }
    }

    fn is_readable(&self) -> bool {
        !self.has_undecodable_name && Path::parse(&self.name).is_ok()
    }
}

/// The byte ranges of the entries in `page` whose names the client can't
/// read, or `None` if the page isn't XML this can read.
fn unreadable_entries(page: &[u8]) -> Option<Vec<Range<usize>>> {
    // The reader drops a leading byte order mark without counting it in its
    // positions, so it starts past the mark and its positions are moved on.
    let skipped = if page.starts_with(UTF8_BOM) {
        UTF8_BOM.len()
    } else {
        0
    };
    let mut reader = Reader::from_reader(&page[skipped..]);
    let position = |reader: &Reader<&[u8]>| Some(skipped + usize::try_from(reader.buffer_position()).ok()?);
    let mut version = XmlVersion::Implicit1_0;
    let mut depth = 0_usize;
    let mut entry: Option<Entry> = None;
    let mut cuts = Vec::new();
    loop {
        let event_starts_at = position(&reader)?;
        let event = reader.read_event().ok()?;
        let name = entry.as_mut().filter(|entry| entry.is_in_name);
        match event {
            Event::Decl(declaration) => version = declaration.xml_version().ok()?,
            Event::Start(tag) => {
                depth += 1;
                if depth == 2 {
                    entry = Entry::starting(tag.local_name().as_ref(), event_starts_at);
                } else if depth == 3
                    && let Some(entry) = entry.as_mut()
                {
                    entry.is_in_name = tag.local_name().as_ref() == entry.name_tag;
                }
            }
            Event::End(_) => {
                if depth == 3
                    && let Some(entry) = entry.as_mut()
                {
                    entry.is_in_name = false;
                }
                if depth == 2
                    && let Some(finished) = entry.take()
                    && !finished.is_readable()
                {
                    cuts.push(finished.starts_at..position(&reader)?);
                }
                depth = depth.checked_sub(1)?;
            }
            Event::Text(text) => {
                if let Some(name) = name {
                    name.add_to_name(text.xml_content(version).ok());
                }
            }
            Event::CData(data) => {
                if let Some(name) = name {
                    name.add_to_name(data.xml_content(version).ok());
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(name) = name {
                    name.add_to_name(resolved(&reference).map(Cow::Owned));
                }
            }
            Event::Eof => return Some(cuts),
            _ => {}
        }
    }
}

/// What `reference` stands for, resolved as the client resolves it: a
/// character number, or one of XML's predefined entities.
fn resolved(reference: &BytesRef<'_>) -> Option<String> {
    if let Some(character) = reference.resolve_char_ref().ok()? {
        return Some(character.to_string());
    }
    resolve_predefined_entity(&reference.decode().ok()?).map(str::to_owned)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const PAGE_START: &str = r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>shyspace</Name><KeyCount>3</KeyCount><IsTruncated>true</IsTruncated><NextContinuationToken>next-page</NextContinuationToken>"#;
    const PAGE_END: &str = "</ListBucketResult>";

    pub(in crate::transport::bucket) fn page(entries: &str) -> String {
        format!("{PAGE_START}{entries}{PAGE_END}")
    }

    pub(in crate::transport::bucket) fn object(key: &str) -> String {
        format!(
            "<Contents><Key>{key}</Key><LastModified>2026-12-04T10:00:00.000Z</LastModified><ETag>&quot;abc&quot;</ETag><Size>4</Size><StorageClass>STANDARD</StorageClass></Contents>"
        )
    }

    /// Names as a listing page writes them, each refused by the client.
    pub(in crate::transport::bucket) const UNREADABLE_KEYS: &[&str] = &[
        "w/ops/a//x",
        "w/ops/a/x\ty",
        "w/ops/a/x&#9;y",
        "w/ops/./x",
        "w/ops/../x",
        "w/ops/a/x&#x1;",
        "w/ops/a/<![CDATA[x\ty]]>",
        "w/ops/a/x&#0;y",
        "w/ops/a/x&#x0;",
        "w/ops/a/x&#xD800;",
        "w/ops/a/&nope;",
    ];

    /// Names as a listing page writes them, and as the client reads them.
    pub(in crate::transport::bucket) const READABLE_KEYS: &[(&str, &str)] = &[
        ("w/ops/a/1", "w/ops/a/1"),
        ("w/files/a/b&amp;c &lt;d&gt;", "w/files/a/b&c <d>"),
        ("w/ops/a/x y", "w/ops/a/x y"),
        (" w/ops/a/. ", " w/ops/a/. "),
        (READ_AS_A_LINE_BREAK_IN_XML_1_1, READ_AS_A_LINE_BREAK_IN_XML_1_1),
    ];

    pub(in crate::transport::bucket) const READ_AS_A_LINE_BREAK_IN_XML_1_1: &str = "w/ops/a/x\u{85}y";

    pub(in crate::transport::bucket) fn declared_xml_1_1(page: String) -> String {
        page.replacen(r#"version="1.0""#, r#"version="1.1""#, 1)
    }

    fn kept(listed: impl AsRef<[u8]>) -> String {
        let kept = readable_page(listed.as_ref()).expect("an entry is cut");
        String::from_utf8(kept).unwrap()
    }

    #[test]
    fn a_name_the_client_cant_read_is_cut_and_the_rest_kept_byte_for_byte() {
        let good = [object("w/ops/a/1"), object("w/ops/a/2")];
        for bad_key in UNREADABLE_KEYS {
            let listed = page(&format!("{}{}{}", good[0], object(bad_key), good[1]));

            assert_eq!(kept(listed), page(&good.concat()), "{bad_key:?}");
        }
    }

    #[test]
    fn a_name_that_isnt_utf8_is_cut() {
        let good = object("w/ops/a/1");
        let listed = [
            PAGE_START.as_bytes(),
            good.as_bytes(),
            b"<Contents><Key>w/ops/a/\xff</Key></Contents>",
            PAGE_END.as_bytes(),
        ]
        .concat();

        assert_eq!(kept(listed), page(&good));
    }

    #[test]
    fn a_page_of_readable_names_is_left_as_it_is() {
        let listed = page(
            &READABLE_KEYS
                .iter()
                .map(|(written, _)| object(written))
                .collect::<String>(),
        );

        assert_eq!(readable_page(listed.as_bytes()), None);
    }

    #[test]
    fn names_are_read_for_the_xml_version_the_page_declares() {
        let listed = declared_xml_1_1(page(
            &[object("w/ops/a/1"), object(READ_AS_A_LINE_BREAK_IN_XML_1_1)].concat(),
        ));

        assert_eq!(kept(listed), declared_xml_1_1(page(&object("w/ops/a/1"))));
    }

    #[test]
    fn a_folder_the_client_cant_read_is_cut() {
        let listed = page(
            "<CommonPrefixes><Prefix>w/ops//</Prefix></CommonPrefixes><CommonPrefixes><Prefix>w/heads/</Prefix></CommonPrefixes>",
        );

        assert_eq!(
            kept(listed),
            page("<CommonPrefixes><Prefix>w/heads/</Prefix></CommonPrefixes>")
        );
    }

    #[test]
    fn several_entries_are_cut_from_a_page_laid_out_on_lines() {
        let object_on_lines =
            |key: &str| format!("<Contents>\r\n    <Key>{key}</Key>\r\n    <Size>4</Size>\r\n  </Contents>");
        let folder_on_lines = |prefix: &str| {
            format!("<CommonPrefixes>\r\n    <Prefix>{prefix}</Prefix>\r\n  </CommonPrefixes>")
        };
        let unreadable = [
            object_on_lines("w/a//1"),
            folder_on_lines("w/b//"),
            object_on_lines("w/a/3\t"),
        ];
        let readable = [object_on_lines("w/a/2"), folder_on_lines("w/c/")];
        let entries = [
            &unreadable[0],
            &readable[0],
            &unreadable[1],
            &unreadable[2],
            &readable[1],
        ];
        let listed = page(&entries.map(|entry| format!("\r\n  {entry}")).concat());

        let expected = unreadable
            .iter()
            .fold(listed.clone(), |page, entry| page.replace(entry.as_str(), ""));
        assert_eq!(kept(listed), expected);
    }

    #[test]
    fn a_page_with_a_byte_order_mark_is_cut_in_the_right_place() {
        let listed = format!(
            "\u{feff}{}",
            page(&[object("w/ops/a//x"), object("w/ops/a/1")].concat())
        );

        assert_eq!(kept(listed), format!("\u{feff}{}", page(&object("w/ops/a/1"))));
    }

    /// A page from a hostile or broken bucket always comes back, cut or
    /// not, and never hangs or panics: every page cut short, and every page
    /// with one byte turned into markup.
    #[test]
    fn any_page_is_read_to_the_end() {
        let listed = page(
            &[
                object("w/ops/a/1"),
                object("w/ops/a//x"),
                "<CommonPrefixes><Prefix>w/x/</Prefix></CommonPrefixes>".to_owned(),
            ]
            .concat(),
        )
        .into_bytes();
        let (finished, has_finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for end in 0..=listed.len() {
                readable_page(&listed[..end]);
            }
            for index in 0..listed.len() {
                for markup in *b"<>/&;#]\0" {
                    let mut changed = listed.clone();
                    changed[index] = markup;
                    readable_page(&changed);
                }
            }
            finished.send(()).unwrap();
        });

        has_finished
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("every page is read to the end without a panic");
    }

    #[test]
    fn a_page_that_isnt_xml_is_left_for_the_client_to_refuse() {
        for broken in [
            "not xml at all </Contents>",
            "<ListBucketResult><Contents><Key>a//b</Key></Contents></Oops>",
            r#"<?xml version="9.9"?><ListBucketResult><Contents><Key>a//b</Key></Contents></ListBucketResult>"#,
        ] {
            assert_eq!(readable_page(broken.as_bytes()), None, "{broken}");
        }
    }
}
