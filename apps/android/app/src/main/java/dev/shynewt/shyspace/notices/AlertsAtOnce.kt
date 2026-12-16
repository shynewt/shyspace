package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.coreCall
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.shy_core.Change
import uniffi.shy_ffi.ChangeListener
import uniffi.shy_ffi.ShyWorkspace

/**
 * Shows a workspace's saved alerts as soon as the core raises one, rather than at the next
 * background check: while the app runs, workspaces are online and messages arrive within seconds.
 * Alerts that come during a check make one more. It holds no workspace open, so removing one
 * still works.
 */
class AlertsAtOnce(
    private val core: ShyCore,
    private val showSavedAlerts: suspend (workspaceId: String) -> Unit,
    private val scope: CoroutineScope,
    private val onFailure: (String) -> Unit,
    private val subscribe: (ShyWorkspace, (Change) -> Unit) -> AutoCloseable = ::subscribeTo,
) {
    private val turn = Mutex()
    private var following = emptyList<Job>()

    /** Follows each workspace open now, in place of those followed before. */
    suspend fun follow() = turn.withLock {
        val before = following
        following = core.app.workspaces().mapNotNull { item -> core.app.workspace(item.workspaceId)?.let { followed(it) } }
        before.forEach { it.cancel() }
    }

    private fun followed(workspace: ShyWorkspace): Job {
        val workspaceId = workspace.workspaceId()
        val alerts = Channel<Unit>(Channel.CONFLATED)
        val subscription = workspace.use { opened ->
            subscribe(opened) { change ->
                when (change) {
                    is Change.Alert, is Change.PageAlert -> alerts.trySend(Unit)
                    // The joined workspace is already in place, under the same id.
                    Change.ReadingClosed -> scope.launch { coreCall(onFailure) { follow() } }
                    else -> Unit
                }
            }
        }
        return scope.launch {
            try {
                for (alert in alerts) check(workspaceId)
            } finally {
                subscription.close()
            }
        }
    }

    /** Reports a check's failure, from the core or not: one escaping here would end the app. */
    private suspend fun check(workspaceId: String) {
        try {
            coreCall(onFailure) { showSavedAlerts(workspaceId) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            onFailure(error.message ?: error.toString())
        }
    }
}

private fun subscribeTo(workspace: ShyWorkspace, listener: (Change) -> Unit): AutoCloseable = workspace.subscribe(
    object : ChangeListener {
        override fun onChange(change: Change) = listener(change)
    },
)
