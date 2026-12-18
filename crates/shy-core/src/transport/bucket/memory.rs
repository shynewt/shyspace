//! The bucket kept in memory for tests and demos. A test can take it down,
//! and then it refuses every request as a bucket that can't be reached
//! does, so syncing fails as it would with no connection.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use object_store::{ObjectStore, memory::InMemory, path::Path};

use super::{Bucket, BucketConfig, Connector};

/// One bucket for every workspace connected through it, whatever the
/// settings. It's gone when the process ends.
#[derive(Clone, Debug, Default)]
pub struct MemoryBucket {
    objects: Arc<InMemory>,
    is_down: Arc<AtomicBool>,
}

impl MemoryBucket {
    pub fn connector(&self) -> Connector {
        let bucket = Bucket::without_signing(Arc::new(self.clone()));
        Arc::new(move |_: &str, _: &BucketConfig| Ok(bucket.clone()))
    }

    pub fn take_down(&self) {
        self.is_down.store(true, Ordering::SeqCst);
    }

    /// Brings the bucket back with what it held.
    pub fn bring_back(&self) {
        self.is_down.store(false, Ordering::SeqCst);
    }

    fn is_down(&self) -> bool {
        self.is_down.load(Ordering::SeqCst)
    }
}

impl std::fmt::Display for MemoryBucket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("in-memory bucket")
    }
}

fn down() -> object_store::Error {
    object_store::Error::Generic {
        store: "in-memory bucket",
        source: "the bucket is down".into(),
    }
}

/// What an `async fn` in the trait comes to: `object_store` declares it with
/// `async_trait`, which this crate doesn't depend on outside tests.
type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = object_store::Result<T>> + Send + 'a>>;

fn refused<'a, T: 'a>() -> Boxed<'a, T> {
    Box::pin(async { Err(down()) })
}

impl ObjectStore for MemoryBucket {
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
        if self.is_down() {
            return refused();
        }
        self.objects.put_opts(location, payload, opts)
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
        if self.is_down() {
            return refused();
        }
        self.objects.put_multipart_opts(location, opts)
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
        if self.is_down() {
            return refused();
        }
        self.objects.get_opts(location, options)
    }

    fn delete_stream(
        &self,
        locations: futures_lite::stream::Boxed<object_store::Result<Path>>,
    ) -> futures_lite::stream::Boxed<object_store::Result<Path>> {
        if self.is_down() {
            return Box::pin(futures_lite::StreamExt::map(locations, |_| Err(down())));
        }
        self.objects.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&Path>,
    ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
        if self.is_down() {
            return Box::pin(futures_lite::stream::once(Err(down())));
        }
        self.objects.list(prefix)
    }

    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
        if self.is_down() {
            return Box::pin(futures_lite::stream::once(Err(down())));
        }
        self.objects.list_with_offset(prefix, offset)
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
        if self.is_down() {
            return refused();
        }
        self.objects.list_with_delimiter(prefix)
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
        if self.is_down() {
            return refused();
        }
        self.objects.copy_opts(from, to, options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_bucket_taken_down_refuses_everything_and_brought_back_still_holds_it() {
        let memory = MemoryBucket::default();
        let bucket = Bucket::without_signing(Arc::new(memory.clone()));
        let token = [1; 16];
        bucket
            .put_link_slot(&token, "answer", b"kept".to_vec())
            .await
            .unwrap();

        memory.take_down();

        assert!(bucket.link_slot(&token, "answer").await.is_err());
        assert!(
            bucket
                .put_link_slot(&token, "request", b"x".to_vec())
                .await
                .is_err()
        );
        assert!(bucket.delete_link_slot(&token, "answer").await.is_err());
        assert!(bucket.listed_commits().await.is_err());

        memory.bring_back();

        assert_eq!(
            bucket
                .link_slot(&token, "answer")
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            b"kept"
        );
    }
}
