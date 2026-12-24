package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.coreCall
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.SendChannel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.shy_core.Change
import uniffi.shy_ffi.ChangeListener
import uniffi.shy_ffi.ShyWorkspace

/**
 * Shows a workspace's saved alerts as soon as the core raises one, rather than at the next
 * background check: while the app runs, workspaces are online and messages arrive within seconds.
 * A removal, or a sync that may have hidden the workspace or shown it again, is acted on the same
 * way ([updateRemovals]), whether or not a screen shows the workspace.
 * Following a workspace starts with one check, for the alerts saved before; alerts that come
 * during a check make one more. It holds no workspace open, so removing one still works; one that
 * closes and opens again is followed anew.
 */
class AlertsAtOnce(
    private val core: ShyCore,
    private val showSavedAlerts: suspend (workspaceId: String) -> Unit,
    private val updateRemovals: suspend () -> Unit,
    private val scope: CoroutineScope,
    private val onFailure: (String) -> Unit,
    private val subscribe: (ShyWorkspace, ChangeListener) -> AutoCloseable = ShyWorkspace::subscribe,
) {
    private val turn = Mutex()

    /** Each followed workspace's alerts, by id. Closing them stops following it once its check ends. */
    private val followers = mutableMapOf<String, SendChannel<Unit>>()

    /**
     * Follows each workspace open now that isn't followed yet, and stops following the others: one
     * that opens again is a new instance, and the old one's changes have ended.
     */
    suspend fun follow() = turn.withLock {
        val open = core.app.workspaces().map { it.workspaceId }
            .filter { workspaceId -> core.app.workspace(workspaceId)?.use { true } ?: false }
            .toSet()
        (followers.keys - open).forEach { workspaceId -> followers.remove(workspaceId)?.close() }
        (open - followers.keys).forEach(::startFollowing)
    }

    /** Follows the joined workspace that took the reading one's place, under the same id. */
    private suspend fun followAgain(workspaceId: String) = turn.withLock {
        followers.remove(workspaceId)?.close()
        startFollowing(workspaceId)
    }

    /**
     * Lets go of the follower whose workspace closed, and follows the instance opened since, if any.
     * One already let go or replaced stays as it is.
     */
    private suspend fun followAfterClosing(workspaceId: String, closed: SendChannel<Unit>) = turn.withLock {
        if (followers[workspaceId] !== closed) return@withLock
        followers.remove(workspaceId)
        closed.close()
        startFollowing(workspaceId)
    }

    private fun startFollowing(workspaceId: String) {
        val workspace = core.app.workspace(workspaceId) ?: return
        val alerts = Channel<Unit>(Channel.CONFLATED)
        val subscription = workspace.use { opened -> subscribe(opened, InstanceListener(workspaceId, alerts)) }
        alerts.trySend(Unit)
        scope.launch { for (alert in alerts) reportingFailures { showSavedAlerts(workspaceId) } }.invokeOnCompletion { subscription.close() }
        followers[workspaceId] = alerts
    }

    /** Hears one instance of a workspace: an alert asks for a check, and its end for following anew. */
    private inner class InstanceListener(private val workspaceId: String, private val alerts: SendChannel<Unit>) : ChangeListener {
        override fun onChange(change: Change) {
            when (change) {
                is Change.Alert, is Change.PageAlert -> alerts.trySend(Unit)
                Change.ReadingClosed -> scope.launch { coreCall(onFailure) { followAgain(workspaceId) } }
                Change.Removed, Change.Sync -> scope.launch { reportingFailures { updateRemovals() } }
                else -> Unit
            }
        }

        override fun onClosed() {
            scope.launch { coreCall(onFailure) { followAfterClosing(workspaceId, alerts) } }
        }
    }

    /** Reports a failure of [work], from the core or not: one escaping here would end the app. */
    private suspend fun reportingFailures(work: suspend () -> Unit) {
        try {
            coreCall(onFailure, work)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            onFailure(error.message ?: error.toString())
        }
    }
}
