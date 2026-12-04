//! Keeps one oddly named object from breaking a listing. The S3 client
//! parses every name on a listing page and fails the whole page on one it
//! can't read (an empty, `.` or `..` segment, or a control character), and
//! anyone with the bucket keys can put such a name. So listing replies pass
//! through here first, and entries the client couldn't read are cut out.
//! Every other reply passes through untouched.

use std::{future::Future, pin::Pin};

use bytes::Bytes;
use object_store::{
    ClientOptions,
    client::{
        HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpResponseBody, HttpService,
    },
};

mod page;

use page::readable_page;

#[derive(Debug)]
pub(super) struct ReadableListings<Inner>(pub(super) Inner);

impl<Inner: HttpConnector> HttpConnector for ReadableListings<Inner> {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(ListingFilter(self.0.connect(options)?)))
    }
}

#[derive(Debug)]
struct ListingFilter(HttpClient);

impl HttpService for ListingFilter {
    fn call<'life0, 'async_trait>(
        &'life0 self,
        request: HttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let is_listing = is_listing_request(&request);
            let response = self.0.execute(request).await?;
            if !is_listing || !response.status().is_success() {
                return Ok(response);
            }
            without_unreadable_entries(response).await
        })
    }
}

fn is_listing_request(request: &HttpRequest) -> bool {
    request.method() == "GET"
        && request
            .uri()
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == "list-type=2"))
}

async fn without_unreadable_entries(response: HttpResponse) -> Result<HttpResponse, HttpError> {
    let (mut parts, body) = response.into_parts();
    let page = body.bytes().await?;
    let body = match readable_page(&page) {
        Some(kept) => {
            parts.headers.remove("content-length");
            Bytes::from(kept)
        }
        None => page,
    };
    Ok(HttpResponse::from_parts(parts, HttpResponseBody::from(body)))
}

#[cfg(test)]
mod tests {
    use futures_lite::StreamExt;
    use object_store::{ObjectStore, aws::AmazonS3Builder, client::HttpRequestBody};

    use super::{
        page::tests::{
            READ_AS_A_LINE_BREAK_IN_XML_1_1, READABLE_KEYS, UNREADABLE_KEYS, declared_xml_1_1, object, page,
        },
        *,
    };

    /// Answers every request with one fixed reply.
    #[derive(Debug, Clone)]
    struct FixedReply {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: Bytes,
    }

    impl FixedReply {
        fn ok(body: impl Into<Bytes>) -> Self {
            Self {
                status: 200,
                headers: Vec::new(),
                body: body.into(),
            }
        }
    }

    impl HttpService for FixedReply {
        fn call<'life0, 'async_trait>(
            &'life0 self,
            _request: HttpRequest,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let mut response = HttpResponse::new(HttpResponseBody::from(self.body.clone()));
            *response.status_mut() = self.status.try_into().unwrap();
            for (name, value) in &self.headers {
                response.headers_mut().insert(*name, value.parse().unwrap());
            }
            Box::pin(async move { Ok(response) })
        }
    }

    impl HttpConnector for FixedReply {
        fn connect(&self, _options: &ClientOptions) -> object_store::Result<HttpClient> {
            Ok(HttpClient::new(self.clone()))
        }
    }

    async fn reply_to(reply: FixedReply, method: &str, uri: &str) -> (u16, Bytes) {
        let client = ReadableListings(reply)
            .connect(&ClientOptions::default())
            .unwrap();
        let mut request = HttpRequest::new(HttpRequestBody::empty());
        *request.method_mut() = method.parse().unwrap();
        *request.uri_mut() = uri.parse().unwrap();
        let response = client.execute(request).await.unwrap();
        let status = response.status().as_u16();
        (status, response.into_body().bytes().await.unwrap())
    }

    fn page_with_an_unreadable_name() -> String {
        page(&[object("w/ops/a/1"), object("w/ops/a//x")].concat())
    }

    /// `page` saying no page follows, so the client stops there.
    fn last_page(page: String) -> String {
        let last = page.replace(
            "<IsTruncated>true</IsTruncated><NextContinuationToken>next-page</NextContinuationToken>",
            "<IsTruncated>false</IsTruncated>",
        );
        assert_ne!(last, page, "the page says another follows");
        last
    }

    /// What the real S3 client lists from `page`, parsed with its own copy
    /// of the XML reader.
    async fn names_the_client_lists(page: impl Into<Bytes>) -> Vec<String> {
        let s3 = AmazonS3Builder::new()
            .with_endpoint("http://bucket.test")
            .with_allow_http(true)
            .with_region("us-east-1")
            .with_bucket_name("shyspace")
            .with_access_key_id("key")
            .with_secret_access_key("secret")
            .with_http_connector(ReadableListings(FixedReply::ok(page)))
            .build()
            .unwrap();
        s3.list(None)
            .map(|listed| listed.expect("the listing doesn't fail").location.to_string())
            .collect()
            .await
    }

    #[tokio::test]
    async fn the_client_lists_every_readable_name_past_each_it_cant_read() {
        let readable: Vec<String> = READABLE_KEYS.iter().map(|(written, _)| object(written)).collect();
        let names: Vec<&str> = READABLE_KEYS.iter().map(|(_, name)| *name).collect();
        for unreadable in UNREADABLE_KEYS {
            let listed = last_page(page(&format!(
                "{}{}{}",
                readable[0],
                object(unreadable),
                readable[1..].concat()
            )));

            assert_eq!(names_the_client_lists(listed).await, names, "{unreadable:?}");
        }

        let listed = last_page(page(&readable.concat()));
        let (start, end) = listed.split_at(listed.rfind("</ListBucketResult>").unwrap());
        let mut not_utf8 = object("w/ops/a/~").into_bytes();
        let marker = not_utf8.iter().position(|byte| *byte == b'~').unwrap();
        not_utf8[marker] = 0xff;
        let listed = [start.as_bytes(), &not_utf8, end.as_bytes()].concat();
        assert_eq!(
            names_the_client_lists(listed).await,
            names,
            "a name that isn't UTF-8"
        );
    }

    #[tokio::test]
    async fn the_client_reads_names_for_the_xml_version_the_page_declares() {
        let listed = last_page(declared_xml_1_1(page(
            &[object("w/ops/a/1"), object(READ_AS_A_LINE_BREAK_IN_XML_1_1)].concat(),
        )));

        assert_eq!(names_the_client_lists(listed).await, ["w/ops/a/1"]);
    }

    #[tokio::test]
    async fn only_listing_replies_are_changed() {
        let listing = "http://bucket.test/shyspace?list-type=2&prefix=w%2Fops";
        let listed = page_with_an_unreadable_name();
        let unchanged = Bytes::from(listed.clone());

        let (_, filtered) = reply_to(FixedReply::ok(listed.clone()), "GET", listing).await;
        assert_ne!(filtered, unchanged);

        let object = "http://bucket.test/shyspace/w/ops/a/1";
        assert_eq!(
            reply_to(FixedReply::ok(listed.clone()), "GET", object).await.1,
            unchanged
        );
        let not_a_list_type = "http://bucket.test/shyspace?list-type=20&prefix=w";
        assert_eq!(
            reply_to(FixedReply::ok(listed.clone()), "GET", not_a_list_type)
                .await
                .1,
            unchanged
        );
        assert_eq!(
            reply_to(FixedReply::ok(listed.clone()), "PUT", listing).await.1,
            unchanged
        );

        let refused = FixedReply {
            status: 403,
            ..FixedReply::ok(listed.clone())
        };
        assert_eq!(reply_to(refused, "GET", listing).await, (403, unchanged.clone()));

        let labelled = FixedReply {
            headers: vec![("content-encoding", "aws-chunked")],
            ..FixedReply::ok(listed)
        };
        assert_eq!(reply_to(labelled, "GET", listing).await.1, filtered);
    }

    /// The client turns decompression off and reads what the bucket sent,
    /// so a compressed page is as unreadable to it with or without this
    /// filter, and passes through untouched.
    #[tokio::test]
    async fn a_compressed_listing_passes_through_untouched() {
        let gzipped_page_with_an_unreadable_name = Bytes::from(
            hex::decode(
                "1f8b08000000000000ffb3f1c92c2e712a4dce4e2d094a2d2ecd29b1b371cecf2b49cd2b29b6b3f14eadb42bd7cf2f28d64fd4d7afb0d107f16df411f2fa189a01b3a1453f4f000000",
            )
            .unwrap(),
        );
        let compressed = FixedReply {
            headers: vec![("content-encoding", "gzip")],
            ..FixedReply::ok(gzipped_page_with_an_unreadable_name.clone())
        };

        let listing = "http://bucket.test/shyspace?list-type=2&prefix=w%2Fops";
        assert_eq!(
            reply_to(compressed, "GET", listing).await.1,
            gzipped_page_with_an_unreadable_name
        );
    }
}
