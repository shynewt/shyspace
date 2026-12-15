//! Counts of the work applying updates does on the pieces of a document, so tests can check that
//! an update costs work in proportion to its size without timing it. The counts exist only with
//! the `cost-counters` feature; without it, counting does nothing and compiles away.

#[cfg(feature = "cost-counters")]
mod counting {
    use std::cell::Cell;

    thread_local! {
        static PIECES_MOVED: Cell<u64> = const { Cell::new(0) };
        static CONTENT_COPIED: Cell<u64> = const { Cell::new(0) };
    }

    /// Work done on this thread since the last [take].
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Costs {
        /// Pieces moved to another place in a client's piece list.
        pub pieces_moved: u64,
        /// Content copied when pieces are split or joined: bytes of text, values of other content.
        pub content_copied: u64,
    }

    /// Returns the work done on this thread since the last call, and starts counting again.
    pub fn take() -> Costs {
        Costs {
            pieces_moved: PIECES_MOVED.with(|count| count.replace(0)),
            content_copied: CONTENT_COPIED.with(|count| count.replace(0)),
        }
    }

    pub(crate) fn note_pieces_moved(pieces: usize) {
        PIECES_MOVED.with(|count| count.set(count.get() + pieces as u64));
    }

    pub(crate) fn note_content_copied(units: usize) {
        CONTENT_COPIED.with(|count| count.set(count.get() + units as u64));
    }
}

#[cfg(not(feature = "cost-counters"))]
mod counting {
    #[inline(always)]
    pub(crate) fn note_pieces_moved(_pieces: usize) {}

    #[inline(always)]
    pub(crate) fn note_content_copied(_units: usize) {}
}

pub use counting::*;
