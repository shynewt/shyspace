//! How the bucket connection rides out a bucket that briefly can't answer,
//! checked through the real S3 client against scripted replies.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use object_store::{
    ClientOptions,
    client::{
        HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpResponseBody, HttpService,
    },
};

use super::{Bucket, BucketConfig, Login};

const WORKSPACE: &str = "w";
const OUTGROWN_KEY: &str = "w/recovery/outgrown";

#[derive(Debug, Clone, Copy)]
struct Failure {
    status: u16,
    code: &'static str,
    message: &'static str,
}

const UNAVAILABLE: Failure = Failure {
    status: 503,
    code: "ServiceUnavailable",
    message: "The service is unavailable. Please retry.",
};

const REFUSED: Failure = Failure {
    status: 403,
    code: "AccessDenied",
    message: "Access Denied.",
};

/// A bucket that fails its first `failures` delete requests, then deletes.
/// It answers each the way S3 does: a bulk delete (`POST ?delete`)
/// succeeds as a request and names the key it couldn't delete in its reply,
/// a single `DELETE` fails with the status itself.
#[derive(Debug, Clone)]
struct ScriptedBucket {
    failures: usize,
    failure: Failure,
    requests: Arc<Mutex<usize>>,
}

impl ScriptedBucket {
    fn failing(failures: usize, failure: Failure) -> Self {
        Self {
            failures,
            failure,
            requests: Arc::new(Mutex::new(0)),
        }
    }

    fn requests(&self) -> usize {
        *self.requests.lock().unwrap()
    }

    fn reply(&self, request: &HttpRequest) -> (u16, String) {
        let attempt = {
            let mut requests = self.requests.lock().unwrap();
            *requests += 1;
            *requests
        };
        let is_bulk = request.uri().query() == Some("delete");
        let Failure {
            status,
            code,
            message,
        } = self.failure;
        match (is_bulk, attempt <= self.failures) {
            (false, false) => (204, String::new()),
            (false, true) => (
                status,
                format!("<Error><Code>{code}</Code><Message>{message}</Message></Error>"),
            ),
            (true, false) => (
                200,
                format!("<DeleteResult><Deleted><Key>{OUTGROWN_KEY}</Key></Deleted></DeleteResult>"),
            ),
            (true, true) => (
                200,
                format!(
                    "<DeleteResult><Error><Key>{OUTGROWN_KEY}</Key><Code>{code}</Code><Message>{message}</Message></Error></DeleteResult>"
                ),
            ),
        }
    }
}

impl HttpService for ScriptedBucket {
    fn call<'life0, 'async_trait>(
        &'life0 self,
        request: HttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let (status, body) = self.reply(&request);
        let mut response = HttpResponse::new(HttpResponseBody::from(body));
        *response.status_mut() = status.try_into().unwrap();
        Box::pin(async move { Ok(response) })
    }
}

impl HttpConnector for ScriptedBucket {
    fn connect(&self, _options: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(self.clone()))
    }
}

fn settings() -> BucketConfig {
    BucketConfig {
        endpoint: "http://127.0.0.1:9000".into(),
        region: "us-east-1".into(),
        bucket: "shyspace".into(),
        access_key_id: "key".into(),
        secret_access_key: "secret".into(),
    }
}

fn connected_through(http: impl HttpConnector + Clone) -> Bucket {
    let settings = settings();
    Login::shared(settings.clone())
        .connect_with(|credentials| settings.sign_in_through(WORKSPACE, credentials, http.clone()))
        .unwrap()
}

#[tokio::test]
async fn a_delete_the_bucket_is_briefly_unavailable_for_is_tried_again() {
    let scripted = ScriptedBucket::failing(1, UNAVAILABLE);
    let bucket = connected_through(scripted.clone());

    bucket.delete_recovery_outgrown().await.unwrap();

    assert_eq!(scripted.requests(), 2);
}

#[tokio::test]
async fn a_delete_the_bucket_refuses_fails_without_trying_again() {
    let scripted = ScriptedBucket::failing(1, REFUSED);
    let bucket = connected_through(scripted.clone());

    let error = bucket.delete_recovery_outgrown().await.unwrap_err();

    assert!(format!("{error:#}").contains("Access Denied"), "{error:#}");
    assert_eq!(scripted.requests(), 1);
}
