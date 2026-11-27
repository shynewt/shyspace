package dev.shynewt.shyspace.core

import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.shy_core.Change
import uniffi.shy_ffi.ShyWorkspace

/**
 * One workspace a screen follows, by id: opened when first needed, and released by [close]. When a
 * linked phone's reading workspace gives way to the joined one (Change.ReadingClosed), the handle
 * is swapped for the joined workspace's and its changes carry on; if nothing joined (the link
 * ended), [onClosed] says so. [changesOf] is the core's change stream for a handle.
 */
class WorkspaceHandle(
    private val core: ShyCore,
    private val workspaceId: String,
    private val onFailure: (String) -> Unit,
    private val onClosed: () -> Unit = { onFailure("This workspace closed. Open it again from Home.") },
    private val changesOf: (ShyWorkspace) -> Flow<Change> = core::changes,
) : AutoCloseable {
    private val lock = Mutex()
    private var handle: ShyWorkspace? = null
    private var hasOpened = false

    /**
     * Runs [work] on the workspace as it is now, opened on first use. A swap waits until [work] is
     * done, so the workspace can't close under it; [work] mustn't use this handle again. Null,
     * without running [work], after telling onFailure why the workspace can't be opened.
     */
    suspend fun <T> withWorkspace(work: suspend (ShyWorkspace) -> T): T? = lock.withLock {
        current()?.let { workspace -> work(workspace) }
    }

    /** Its changes, each run starting with Change.Sync, including a new run after the swap. */
    fun changes(): Flow<Change> = flow {
        while (true) {
            val workspace = lock.withLock { current() } ?: return@flow
            var isReadingClosed = false
            changesOf(workspace)
                .takeWhile { change -> (change != Change.ReadingClosed).also { goesOn -> isReadingClosed = !goesOn } }
                .collect { change -> emit(change) }
            if (!isReadingClosed) return@flow
            if (!swapForTheJoinedOne()) {
                onClosed()
                return@flow
            }
        }
    }

    private suspend fun current(): ShyWorkspace? = handle ?: if (hasOpened) {
        null
    } else {
        hasOpened = true
        core.openWorkspace(workspaceId, onFailure).also { handle = it }
    }

    /** Whether the joined workspace took the reading one's place. */
    private suspend fun swapForTheJoinedOne(): Boolean = lock.withLock {
        handle?.close()
        // The core puts the joined workspace in place before it says the reading one closed.
        handle = core.app.workspace(workspaceId)
        handle != null
    }

    override fun close() {
        handle?.close()
        handle = null
    }
}
