//! The kept workspace's bucket: in memory, and able to refuse what a real
//! provider can (a download, a delete, a put), so the stores keep what a
//! refused request leaves to try again.

use std::{
    fmt,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use futures_lite::{StreamExt, stream};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

#[derive(Debug, Default)]
pub struct RefusingStore {
    pub objects: Arc<InMemory>,
    refused: Mutex<Refused>,
}

#[derive(Debug, Default)]
struct Refused {
    downloads_of: Vec<String>,
    deletes_under: Vec<String>,
    puts_ending_with: Vec<String>,
}

impl RefusingStore {
    /// Downloads of `path` are refused from now on, as for an object someone
    /// with the bucket keys archived.
    pub fn refuse_downloads_of(&self, path: &str) {
        self.refused().downloads_of.push(path.to_owned());
    }

    pub fn refuse_deletes_under(&self, prefix: &str) {
        self.refused().deletes_under.push(prefix.to_owned());
    }

    pub fn refuse_puts_ending_with(&self, suffix: &str) {
        self.refused().puts_ending_with.push(suffix.to_owned());
    }

    fn refused(&self) -> std::sync::MutexGuard<'_, Refused> {
        self.refused
            .lock()
            .expect("the refusals lock poisoned by an earlier panic")
    }

    fn refusal(path: &Path) -> object_store::Error {
        object_store::Error::PermissionDenied {
            path: path.to_string(),
            source: "the provider refused the request".into(),
        }
    }
}

impl fmt::Display for RefusingStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("refusing store")
    }
}

#[async_trait]
impl ObjectStore for RefusingStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        let is_refused = self
            .refused()
            .puts_ending_with
            .iter()
            .any(|suffix| location.as_ref().ends_with(suffix.as_str()));
        if is_refused {
            return Err(Self::refusal(location));
        }
        self.objects.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.objects.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        let is_refused = self
            .refused()
            .downloads_of
            .iter()
            .any(|path| path.as_str() == location.as_ref());
        if is_refused {
            return Err(Self::refusal(location));
        }
        self.objects.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: stream::Boxed<object_store::Result<Path>>,
    ) -> stream::Boxed<object_store::Result<Path>> {
        let refused = self.refused().deletes_under.clone();
        let checked = locations.map(move |location| match location {
            Ok(path)
                if refused
                    .iter()
                    .any(|prefix| path.as_ref().starts_with(prefix.as_str())) =>
            {
                Err(Self::refusal(&path))
            }
            other => other,
        });
        self.objects.delete_stream(checked.boxed())
    }

    fn list(&self, prefix: Option<&Path>) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        self.objects.list(prefix)
    }

    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        self.objects.list_with_offset(prefix, offset)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.objects.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.objects.copy_opts(from, to, options).await
    }
}
