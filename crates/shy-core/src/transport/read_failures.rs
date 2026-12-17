//! Telling a bucket read that failed because of what is stored from one
//! that failed on the way.

/// Whether a read failed because of what is stored, so trying again won't
/// help: the bucket refused it (401 or 403) or answered with another client
/// error, like the 400 for an object put with a customer key. A failed
/// connection, a timeout, a server error (5xx), "too many requests" (429)
/// or anything this can't place counts as passing.
pub(crate) fn is_unreadable_object(error: &anyhow::Error) -> bool {
    error.chain().any(says_unreadable)
}

fn says_unreadable(cause: &(dyn std::error::Error + 'static)) -> bool {
    match cause.downcast_ref::<object_store::Error>() {
        Some(object_store::Error::PermissionDenied { .. } | object_store::Error::Unauthenticated { .. }) => {
            true
        }
        _ => status_of(cause).is_some_and(is_client_error_worth_no_retry),
    }
}

/// The status in object_store's request error, which it doesn't expose
/// otherwise: "Server returned non-2xx status code: 400 Bad Request: …".
pub(crate) fn status_of(cause: &(dyn std::error::Error + 'static)) -> Option<u16> {
    let text = cause.to_string();
    let rest = text.strip_prefix("Server returned non-2xx status code: ")?;
    rest.get(..3)?.parse().ok()
}

fn is_client_error_worth_no_retry(status: u16) -> bool {
    (400..500).contains(&status) && status != 408 && status != 429
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{pin::Pin, time::Duration};

    use bytes::Bytes;
    use object_store::{
        ClientOptions, ObjectStoreExt, RetryConfig,
        aws::{AmazonS3, AmazonS3Builder},
        client::{
            HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpResponseBody,
            HttpService,
        },
        path::Path,
    };

    use super::*;

    /// Answers every request with one status, or fails it on the way.
    #[derive(Debug, Clone, Copy)]
    pub(crate) enum Reply {
        Status(u16),
        /// A status with S3's error document for this code.
        S3Error(u16, &'static str),
        /// A redirect with nowhere to go, as for a bucket in another region.
        BareRedirect,
        DroppedConnection,
    }

    impl HttpService for Reply {
        fn call<'life0, 'async_trait>(
            &'life0 self,
            _request: HttpRequest,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let reply = *self;
            Box::pin(async move {
                match reply {
                    Reply::Status(status) => {
                        let body =
                            Bytes::from_static(b"<?xml version=\"1.0\"?><Error><Code>X</Code></Error>");
                        let mut response = HttpResponse::new(HttpResponseBody::from(body));
                        *response.status_mut() = status.try_into().unwrap();
                        Ok(response)
                    }
                    Reply::S3Error(status, code) => {
                        let body = format!(
                            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code>\
                             <Message>Something went wrong.</Message><RequestId>4442587FB7D0A2F9</RequestId></Error>"
                        );
                        let mut response = HttpResponse::new(HttpResponseBody::from(Bytes::from(body)));
                        *response.status_mut() = status.try_into().unwrap();
                        Ok(response)
                    }
                    Reply::BareRedirect => {
                        let mut response = HttpResponse::new(HttpResponseBody::from(Bytes::new()));
                        *response.status_mut() = 301.try_into().unwrap();
                        Ok(response)
                    }
                    Reply::DroppedConnection => Err(HttpError::new(
                        HttpErrorKind::Connect,
                        std::io::Error::from(std::io::ErrorKind::ConnectionReset),
                    )),
                }
            })
        }
    }

    impl HttpConnector for Reply {
        fn connect(&self, _options: &ClientOptions) -> object_store::Result<HttpClient> {
            Ok(HttpClient::new(*self))
        }
    }

    /// What the real S3 client returns for a read answered with `reply`.
    pub(crate) async fn read_failure(reply: Reply) -> anyhow::Error {
        let failed = answering(reply)
            .get(&Path::from("mls/commit/1"))
            .await
            .err()
            .unwrap();
        anyhow::Error::from(failed).context("reading a commit slot")
    }

    /// What the real S3 client returns for a copy answered with `reply`.
    pub(crate) async fn copy_failure(reply: Reply) -> anyhow::Error {
        let failed = answering(reply)
            .copy(&Path::from("files/a"), &Path::from("files/b"))
            .await
            .err()
            .unwrap();
        anyhow::Error::from(failed).context("copying a file")
    }

    fn answering(reply: Reply) -> AmazonS3 {
        AmazonS3Builder::new()
            .with_endpoint("http://bucket.test")
            .with_allow_http(true)
            .with_region("us-east-1")
            .with_bucket_name("shyspace")
            .with_access_key_id("key")
            .with_secret_access_key("secret")
            .with_retry(RetryConfig {
                max_retries: 0,
                retry_timeout: Duration::ZERO,
                ..RetryConfig::default()
            })
            .with_http_connector(reply)
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn a_refusal_or_another_client_error_means_what_is_stored_cant_be_read() {
        for status in [400, 401, 403] {
            assert!(
                is_unreadable_object(&read_failure(Reply::Status(status)).await),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn a_failure_on_the_way_is_passing() {
        for status in [408, 429, 500, 503] {
            assert!(
                !is_unreadable_object(&read_failure(Reply::Status(status)).await),
                "{status}"
            );
        }
        assert!(!is_unreadable_object(
            &read_failure(Reply::DroppedConnection).await
        ));
        assert!(!is_unreadable_object(&anyhow::anyhow!("anything else")));
    }
}
