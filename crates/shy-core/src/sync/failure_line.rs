//! A failed sync pass reported: in one line a person can read, for the
//! sync status, and in full in the log where one is kept (the desktop app
//! and the CLI; the phone app keeps none).

use std::error::Error;

use object_store::client::HttpError;
use tracing::warn;

use crate::{
    ops::now_ms,
    transport::{
        read_failures::status_of,
        server_text::{printable, xml_tag},
    },
    workspace::Workspace,
};

/// The most of one error the log keeps: a few causes with their addresses
/// fit, a server's error document can't flood it.
const MAX_LOGGED_CHARS: usize = 4000;
/// The longest S3 error code shown, like "RequestTimeTooSkewed".
const MAX_CODE_CHARS: usize = 64;
/// How object_store says a success reply carried an S3 error document.
const ERROR_IN_A_SUCCESS: &str = "Server returned error response: ";

impl Workspace {
    /// Says a failed pass in the status by its first error, dating it in
    /// the run of failures, and when that line changes, logs every error of
    /// the pass in full.
    pub(super) fn report_failure(&self, errors: &[anyhow::Error]) {
        let Some(first) = errors.first() else {
            return;
        };
        let line = failure_line(first);
        let is_new = {
            let mut status = self.status_lock();
            let is_new = status.error.as_ref() != Some(&line);
            status.error = Some(line);
            if let Ok(now) = now_ms() {
                status.failing_since_ms = status.failing_since_ms.or(Some(now));
                status.last_failed_ms = Some(now);
            }
            is_new
        };
        if !is_new {
            return;
        }
        for error in errors {
            warn!(
                "a sync pass failed: {}",
                printable(&format!("{error:#}"), MAX_LOGGED_CHARS)
            );
        }
    }

    /// Starts a new run of failed passes, keeping the line until a pass
    /// says otherwise: one failure before a sleep and one after it aren't
    /// one lasting problem.
    pub(super) fn start_new_failure_run(&self) {
        let mut status = self.status_lock();
        status.failing_since_ms = None;
        status.last_failed_ms = None;
    }
}

/// The error's causes joined as `{error:#}` joins them, minus each cause
/// whose text ends its parent's (object_store's errors and many others end
/// their own text with their source's), with a failed bucket request put
/// in plain words.
fn failure_line(error: &anyhow::Error) -> String {
    let mut parts = Vec::new();
    let mut parent = String::new();
    for cause in error.chain() {
        if let Some(plain) = bucket_failure(cause) {
            parts.push(plain);
            break;
        }
        let text = cause.to_string();
        if !parent.ends_with(&text) {
            parts.push(text.clone());
        }
        parent = text;
    }
    parts.join(": ")
}

/// A failed bucket request in plain words: no answer came, or what the
/// bucket answered. Anything else reads as its root cause, which names no
/// address or timing, so the line stays the same from one pass to the next.
fn bucket_failure(cause: &(dyn Error + 'static)) -> Option<String> {
    cause.downcast_ref::<object_store::Error>()?;
    let causes: Vec<_> = std::iter::successors(Some(cause), |&cause| cause.source()).collect();
    let root = causes
        .last()
        .expect("the chain starts with the cause itself")
        .to_string();
    if causes.iter().any(|cause| cause.is::<HttpError>()) {
        return Some(format!(
            "can't reach the workspace's storage: {}",
            without_error_number(&root)
        ));
    }
    if let Some(answer) = causes.iter().find_map(|cause| answer(*cause)) {
        return Some(format!("the workspace's storage answered {answer}"));
    }
    Some(format!("a request to the workspace's storage failed: {root}"))
}

/// What the bucket answered, from object_store's request error: its status,
/// or that a success carried an error, with S3's error code when it has one.
fn answer(cause: &(dyn Error + 'static)) -> Option<String> {
    let text = cause.to_string();
    let answer = match status_of(cause) {
        Some(status) => reqwest::StatusCode::from_u16(status).ok()?.to_string(),
        None if text.starts_with(ERROR_IN_A_SUCCESS) => "with an error".to_owned(),
        None => return None,
    };
    Some(match s3_code(&text) {
        Some(code) => format!("{answer} ({code})"),
        None => answer,
    })
}

/// S3's error code, like "RequestTimeTooSkewed", when it is a short name of
/// letters. The rest of the document is the server's own words, never shown.
fn s3_code(text: &str) -> Option<&str> {
    xml_tag(text, "Code")
        .filter(|code| code.len() <= MAX_CODE_CHARS && code.bytes().all(|byte| byte.is_ascii_alphabetic()))
}

/// The system's words for a failed connection, like "Connection refused",
/// without the "(os error 111)" after them.
fn without_error_number(text: &str) -> &str {
    match text.rsplit_once(" (os error ") {
        Some((words, number)) if number.ends_with(')') => words,
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::read_failures::tests::{Reply, copy_failure, read_failure};

    #[derive(Debug)]
    struct Inner;

    impl std::fmt::Display for Inner {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("the disk is full")
        }
    }

    impl std::error::Error for Inner {}

    /// Says its source in its own words, as many libraries' errors do.
    #[derive(Debug)]
    struct Outer(Inner);

    impl std::fmt::Display for Outer {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "writing failed: {}", self.0)
        }
    }

    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[tokio::test]
    async fn a_bucket_that_gives_no_answer_cant_be_reached() {
        assert_eq!(
            failure_line(&read_failure(Reply::DroppedConnection).await),
            "reading a commit slot: can't reach the workspace's storage: connection reset"
        );
    }

    #[tokio::test]
    async fn a_bucket_that_answers_with_an_error_is_quoted_by_its_status_and_code() {
        for (status, code, answer) in [
            (
                403,
                "RequestTimeTooSkewed",
                "403 Forbidden (RequestTimeTooSkewed)",
            ),
            (404, "NoSuchBucket", "404 Not Found (NoSuchBucket)"),
            (403, "InvalidAccessKeyId", "403 Forbidden (InvalidAccessKeyId)"),
            (
                403,
                "SignatureDoesNotMatch",
                "403 Forbidden (SignatureDoesNotMatch)",
            ),
            (503, "SlowDown", "503 Service Unavailable (SlowDown)"),
        ] {
            assert_eq!(
                failure_line(&read_failure(Reply::S3Error(status, code)).await),
                format!("reading a commit slot: the workspace's storage answered {answer}")
            );
        }
    }

    #[tokio::test]
    async fn only_a_short_name_of_letters_is_shown_from_the_answer() {
        for code in [
            "",
            "Access denied",
            "SlowDown2",
            "<b>SlowDown</b>",
            "ThisCodeRunsFarLongerThanAnyNameAStorageProviderGivesToAnErrorOfItsOwn",
        ] {
            assert_eq!(
                failure_line(&read_failure(Reply::S3Error(403, code)).await),
                "reading a commit slot: the workspace's storage answered 403 Forbidden",
                "{code}"
            );
        }
    }

    #[tokio::test]
    async fn an_error_inside_a_success_is_quoted_by_its_code() {
        assert_eq!(
            failure_line(&copy_failure(Reply::S3Error(200, "InternalError")).await),
            "copying a file: the workspace's storage answered with an error (InternalError)"
        );
    }

    #[tokio::test]
    async fn another_bucket_failure_reads_as_its_root_cause() {
        assert_eq!(
            failure_line(&read_failure(Reply::BareRedirect).await),
            "reading a commit slot: a request to the workspace's storage failed: Received redirect \
             without LOCATION, this normally indicates an incorrectly configured region"
        );
    }

    #[test]
    fn a_cause_that_repeats_its_source_says_it_once() {
        let error = anyhow::Error::new(Outer(Inner)).context("saving a draft");

        assert_eq!(
            failure_line(&error),
            "saving a draft: writing failed: the disk is full"
        );
    }

    #[test]
    fn a_cause_its_parent_only_mentions_still_shows() {
        let error = anyhow::anyhow!("timed out").context("the request timed out once and went again");

        assert_eq!(
            failure_line(&error),
            "the request timed out once and went again: timed out"
        );
    }

    #[test]
    fn a_plain_chain_reads_as_written() {
        let error = anyhow::anyhow!("the bucket key was refused").context("pulling");

        assert_eq!(failure_line(&error), "pulling: the bucket key was refused");
    }
}
