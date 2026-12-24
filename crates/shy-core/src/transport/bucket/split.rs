//! One bucket reached with two keys: one reads, the other writes and
//! deletes. So a read never depends on a write pass that may have run out.

use std::sync::Arc;

use object_store::{ObjectStore, path::Path};

#[derive(Debug)]
pub(super) struct SplitStore {
    pub reads: Arc<dyn ObjectStore>,
    pub writes: Arc<dyn ObjectStore>,
}

impl std::fmt::Display for SplitStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} written as {}", self.reads, self.writes)
    }
}

/// What an `async fn` in the trait comes to: `object_store` declares it with
/// `async_trait`, which this crate doesn't depend on outside tests.
type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = object_store::Result<T>> + Send + 'a>>;

impl ObjectStore for SplitStore {
    fn put_opts<'life0, 'life1, 'async_trait>(
        &'life0 self,
        location: &'life1 Path,
        payload: object_store::PutPayload,
        opts: object_store::PutOptions,
    ) -> Boxed<'async_trait, object_store::PutResult>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.writes.put_opts(location, payload, opts)
    }

    fn put_multipart_opts<'life0, 'life1, 'async_trait>(
        &'life0 self,
        location: &'life1 Path,
        opts: object_store::PutMultipartOptions,
    ) -> Boxed<'async_trait, Box<dyn object_store::MultipartUpload>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.writes.put_multipart_opts(location, opts)
    }

    fn get_opts<'life0, 'life1, 'async_trait>(
        &'life0 self,
        location: &'life1 Path,
        options: object_store::GetOptions,
    ) -> Boxed<'async_trait, object_store::GetResult>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.reads.get_opts(location, options)
    }

    fn delete_stream(
        &self,
        locations: futures_lite::stream::Boxed<object_store::Result<Path>>,
    ) -> futures_lite::stream::Boxed<object_store::Result<Path>> {
        self.writes.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&Path>,
    ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
        self.reads.list(prefix)
    }

    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
        self.reads.list_with_offset(prefix, offset)
    }

    fn list_with_delimiter<'life0, 'life1, 'async_trait>(
        &'life0 self,
        prefix: Option<&'life1 Path>,
    ) -> Boxed<'async_trait, object_store::ListResult>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.reads.list_with_delimiter(prefix)
    }

    fn copy_opts<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        from: &'life1 Path,
        to: &'life2 Path,
        options: object_store::CopyOptions,
    ) -> Boxed<'async_trait, ()>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.writes.copy_opts(from, to, options)
    }
}
