package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.coreCall
import dev.shynewt.shyspace.core.isHidden
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.shy_core.MessageReceipt
import uniffi.shy_core.NoticeOutcome
import uniffi.shy_core.NotificationsAfterSync
import uniffi.shy_core.ShownNotice
import uniffi.shy_ffi.ShyException
import uniffi.shy_ffi.ShyWorkspace
import uniffi.shy_ffi.noticeWireLen

/** Work that runs apart from the push that asked for it, one at a time per workspace. */
interface NoticeQueue {
    /** Judges the notices that arrived for [workspaceId]. */
    fun judgeArrived(workspaceId: String)

    /** Syncs [workspaceId], then checks what shows against what the sync brought. */
    fun syncAndCheck(workspaceId: String)
}

/**
 * Takes a push in: only bytes the distributor opened, of a notice's size, for a registration
 * this phone made, are kept for judging. Kept first, so Android ending the process can't lose them.
 */
class NoticeIntake(private val settings: NoticeSettings, private val inbox: NoticeInbox, private val queue: NoticeQueue) {
    suspend fun arrived(instance: String, wire: ByteArray, isDecrypted: Boolean) {
        if (!isDecrypted || wire.size.toUInt() != noticeWireLen()) return
        val workspaceId = settings.workspaceOf(instance) ?: return
        inbox.addArrived(workspaceId, wire)
        queue.judgeArrived(workspaceId)
    }
}

/** The phone's notifications, as the work after a push uses them. */
interface NoticeNotifications {
    suspend fun showNotice(workspace: NoticeWorkspace, notice: ShownNotice)

    /** The notifications of [workspaceId] that show a message or a page mention. */
    fun shownIn(workspaceId: String): List<ShownNotification>

    /**
     * Updates or removes each of [shown] as [after] says, in order, then shows what it brought.
     * Returns the messages whose notifications now show them as stored.
     */
    suspend fun apply(workspace: NoticeWorkspace, shown: List<ShownNotification>, after: NotificationsAfterSync): List<MessageReceipt>

    /** The workspaces with a notification or a channel. */
    fun workspaces(): Set<String>

    fun clearWorkspace(workspaceId: String)
}

/** What the phone does with notices and syncs: the core decides, this shows what it says. */
class NoticeHandling(
    private val core: ShyCore,
    private val inbox: NoticeInbox,
    private val notifications: NoticeNotifications,
    private val queue: NoticeQueue,
    private val onScreen: ConversationOnScreen,
    /** Acts on a removal a sync may have brought. */
    private val updateRemovals: suspend () -> Unit,
    private val log: (String) -> Unit,
    private val openWorkspace: suspend (workspaceId: String, onFailure: (String) -> Unit) -> ShyWorkspace? = core::openWorkspace,
) {
    /**
     * One at a time: judging during a check could keep a notice the check had already read past,
     * or show one between the check's look at the notifications and its updates.
     */
    private val turn = Mutex()

    /**
     * Shows each notice that arrived for [workspaceId] the core says to show at once; the others
     * wait for a sync. Any notice kept asks for one, which checks what it claimed.
     */
    suspend fun judgeArrived(workspaceId: String): Unit = turn.withLock {
        val arrived = inbox.arrived(workspaceId)
        if (arrived.isEmpty()) return@withLock
        openOnPhone(workspaceId)?.use { workspace -> judge(workspace, arrived) }
    }

    private suspend fun judge(workspace: ShyWorkspace, arrived: List<QueuedNotice>) {
        val workspaceId = workspace.workspaceId()
        var isSyncWanted = false
        for (notice in arrived) {
            // Nothing of a hidden workspace shows, but a sync may show this phone is still in it.
            val outcome = if (workspace.isHidden()) NoticeOutcome.Sync else workspace.receiveNotice(notice.wire)
            when (outcome) {
                is NoticeOutcome.Show -> notifications.showNotice(labelOf(workspace), outcome.notice)
                NoticeOutcome.Sync -> inbox.addWaiting(workspaceId, notice.wire)
                NoticeOutcome.Drop -> Unit
            }
            isSyncWanted = isSyncWanted || outcome != NoticeOutcome.Drop
            inbox.remove(listOf(notice))
        }
        if (isSyncWanted) queue.syncAndCheck(workspaceId)
    }

    /**
     * Syncs for at most [deadlineMs], then does what the core says with the notices that waited,
     * the notifications showing and the saved alerts, and confirms the alerts it showed and the
     * messages its notifications show as stored. If the sync brought this phone's removal, the
     * workspace is deleted instead.
     */
    suspend fun syncAndCheck(workspaceId: String, deadlineMs: Long) {
        openOnPhone(workspaceId)?.use { workspace -> workspace.syncOnce(deadlineMs.toULong()) }
        updateRemovals()
        showSavedAlerts(workspaceId)
    }

    /** Shows the saved alerts waiting in [workspaceId] now, without a sync: one already brought them. A hidden one shows none. */
    suspend fun showSavedAlerts(workspaceId: String) {
        openOnPhone(workspaceId)?.use { workspace -> turn.withLock { check(workspace) } }
    }

    /** Syncs and checks each workspace that opened in turn; one that fails is reported and doesn't stop the rest. */
    suspend fun checkAll(deadlineMs: Long, onFailure: (String) -> Unit) {
        val opened = core.app.workspaces().filter { item -> core.app.workspace(item.workspaceId)?.use { true } ?: false }
        for (workspace in opened) coreCall(onFailure) { syncAndCheck(workspace.workspaceId, deadlineMs) }
    }

    /**
     * Confirms a message whose notification was swiped away, so its saved alert never shows it
     * again. Not in turn with the checks: the sooner the core knows, the less likely a check shows
     * the message again.
     */
    suspend fun swiped(swiped: SwipedMessage) {
        openOnPhone(swiped.workspaceId)?.use { workspace -> workspace.confirmMessageAlerts(listOf(swiped.receipt)) }
    }

    /** The workspaces with a notice kept or a notification showing. */
    fun workspacesKept(): Set<String> = inbox.workspaces() + notifications.workspaces()

    /** Lets go of the notices kept for [workspaceId], whose registration was withdrawn: none could open now. */
    suspend fun forgetNotices(workspaceId: String) = turn.withLock { inbox.clear(workspaceId) }

    /** Lets go of everything kept and shown for [workspaceId], which left the phone or is hidden on it. */
    suspend fun forgetWorkspace(workspaceId: String) = turn.withLock { clear(workspaceId) }

    private fun clear(workspaceId: String) {
        inbox.clear(workspaceId)
        notifications.clearWorkspace(workspaceId)
    }

    private suspend fun check(workspace: ShyWorkspace) {
        val workspaceId = workspace.workspaceId()
        if (workspace.isHidden()) return clear(workspaceId)
        val waiting = inbox.waiting(workspaceId)
        val shown = notifications.shownIn(workspaceId)
        val after = workspace.notificationsAfterSync(waiting.map { it.wire }, shown.map { it.shown }, onScreen.shownIn(workspaceId))
        val shownAsStored = notifications.apply(labelOf(workspace), shown, after)
        workspace.confirmAlerts(after.alerts.alerts.map { it.receipt })
        workspace.confirmMessageAlerts(shownAsStored)
        inbox.remove(waiting)
    }

    /**
     * A handle the caller closes, since one left open keeps the workspace from being removed. Null
     * for a workspace no longer on the phone, also one removed while it opened: a push still on its
     * way for it is let go. One still on the phone that won't open fails as the core does, so a
     * caller's [coreCall] reports it.
     */
    private suspend fun openOnPhone(workspaceId: String): ShyWorkspace? {
        if (!isOnPhone(workspaceId)) return letGo(workspaceId)
        var failure = ""
        openWorkspace(workspaceId) { failure = it }?.let { return it }
        if (!isOnPhone(workspaceId)) {
            log("a workspace was removed during its check, which skipped it")
            return letGo(workspaceId)
        }
        throw ShyException.Failed("workspace $workspaceId didn't open: $failure")
    }

    private suspend fun isOnPhone(workspaceId: String) = core.app.workspaces().any { it.workspaceId == workspaceId }

    private fun letGo(workspaceId: String): ShyWorkspace? {
        inbox.clear(workspaceId)
        return null
    }

    private fun labelOf(workspace: ShyWorkspace) = NoticeWorkspace(workspace.workspaceId(), workspace.name())
}
