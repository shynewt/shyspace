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
 * ended), [onClosed] says so. It does too once the phone was removed, letting go of the workspace
 * so it can be deleted. One that [mayShow] refuses, as it does a hidden one, isn't opened.
 * [changesOf] is the core's change stream for a handle.
 */
class WorkspaceHandle(
    private val core: ShyCore,
    private val workspaceId: String,
    private val onFailure: (String) -> Unit,
    private val onClosed: () -> Unit = { onFailure("This workspace closed. Open it again from Home.") },
    private val mayShow: suspend (ShyWorkspace) -> Boolean = { !it.isHidden() },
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
            var ending: Change? = null
            changesOf(workspace)
                .takeWhile { change ->
                    val isEnding = change == Change.ReadingClosed || change == Change.Removed
                    if (isEnding) ending = change
                    !isEnding
                }
                .collect { change -> emit(change) }
            if (ending == null) return@flow
            if (ending == Change.Removed) letGo()
            if (ending == Change.Removed || !swapForTheJoinedOne()) {
                onClosed()
                return@flow
            }
        }
    }

    private suspend fun current(): ShyWorkspace? = handle ?: if (hasOpened) {
        null
    } else {
        hasOpened = true
        openToShow().also { handle = it }
    }

    private suspend fun openToShow(): ShyWorkspace? {
        val opened = core.openWorkspace(workspaceId, onFailure) ?: return null
        val isShown = coreCall(onFailure) { mayShow(opened) }
        if (isShown == true) return opened
        opened.close()
        if (isShown == false) onFailure("This workspace is hidden on this phone. Home shows why.")
        return null
    }

    private suspend fun letGo() = lock.withLock { close() }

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
