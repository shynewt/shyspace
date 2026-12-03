import ShyCore

extension ShyWorkspace {
    /// The workspace's changes from now on, until the task reading them ends. Missed changes
    /// arrive as one `.sync`: reload everything.
    nonisolated func changes() -> AsyncStream<Change> {
        AsyncStream { continuation in
            let subscription = subscribe(listener: ChangeForwarder(continuation))
            continuation.onTermination = { _ in subscription.cancel() }
        }
    }
}

/// Hands each change, told on one of the core's threads, to the stream.
private nonisolated final class ChangeForwarder: ChangeListener {
    private let continuation: AsyncStream<Change>.Continuation

    init(_ continuation: AsyncStream<Change>.Continuation) {
        self.continuation = continuation
    }

    func onChange(change: Change) {
        continuation.yield(change)
    }

    /// The core lets go of its listener when the workspace closes: the stream ends then too.
    deinit {
        continuation.finish()
    }
}
