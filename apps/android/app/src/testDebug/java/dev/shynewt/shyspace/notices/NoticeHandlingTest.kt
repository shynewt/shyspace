package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.MemoryKeyStore
import dev.shynewt.shyspace.core.coreCall
import dev.shynewt.shyspace.core.testRemovals
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import dev.shynewt.shyspace.unusedBucket
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_core.AlertSubject
import uniffi.shy_core.MessageReceipt
import uniffi.shy_core.NotificationsAfterSync
import uniffi.shy_core.ShownCheck
import uniffi.shy_core.ShownFrom
import uniffi.shy_core.Shown
import uniffi.shy_core.ShownNotice

/** What work notices asked for. */
class FakeQueue : NoticeQueue {
    val judged = mutableListOf<String>()
    val synced = mutableListOf<String>()

    override fun judgeArrived(workspaceId: String) {
        judged += workspaceId
    }

    override fun syncAndCheck(workspaceId: String) {
        synced += workspaceId
    }
}

/**
 * Notifications that show [shown], and what the work after a push did with them. [onApply] runs as
 * each check applies; each says it now shows [shownAsStored].
 */
class FakeNotifications(
    private val shown: List<ShownNotification> = emptyList(),
    private val shownAsStored: List<MessageReceipt> = emptyList(),
    private val onApply: () -> Unit = {},
) : NoticeNotifications {
    val notices = mutableListOf<ShownNotice>()
    val applied = mutableListOf<Pair<List<ShownNotification>, NotificationsAfterSync>>()
    val appliedIn = mutableListOf<String>()
    val withChannels = mutableSetOf<String>()
    val cleared = mutableListOf<String>()

    override suspend fun showNotice(workspace: NoticeWorkspace, notice: ShownNotice) {
        notices += notice
    }

    override fun shownIn(workspaceId: String) = shown

    override suspend fun apply(workspace: NoticeWorkspace, shown: List<ShownNotification>, after: NotificationsAfterSync): List<MessageReceipt> {
        onApply()
        applied += shown to after
        appliedIn += workspace.id
        return shownAsStored
    }

    override fun workspaces() = withChannels.toSet()

    override fun clearWorkspace(workspaceId: String) {
        cleared += workspaceId
        withChannels -= workspaceId
    }
}

/** The size of every notice, so junk gets past the size check to the seal. */
const val NOTICE_BYTES = 2_673

class NoticeHandlingTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val settings by lazy { NoticeSettings(folder.root.resolve("notices.preferences_pb"), scope) }
    private val inbox by lazy { NoticeInbox(folder.root.resolve("notices")) }
    private val queue = FakeQueue()

    @After
    fun closeSettings() = scope.cancel()

    @Test
    fun onlyPushesTheDistributorOpenedOfANoticesSizeForARegistrationMadeHereAreKept() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val instance = settings.instanceOf(acme.workspaceId())
        val intake = NoticeIntake(settings, inbox, queue)

        intake.arrived(instance, ByteArray(NOTICE_BYTES), isDecrypted = false)
        intake.arrived("someone-elses", ByteArray(NOTICE_BYTES), isDecrypted = true)
        intake.arrived(instance, ByteArray(NOTICE_BYTES - 1), isDecrypted = true)
        intake.arrived(instance, ByteArray(NOTICE_BYTES + 1), isDecrypted = true)
        assertTrue(inbox.arrived(acme.workspaceId()).isEmpty())
        assertTrue(queue.judged.isEmpty())

        intake.arrived(instance, ByteArray(NOTICE_BYTES), isDecrypted = true)

        assertEquals(1, inbox.arrived(acme.workspaceId()).size)
        assertEquals(listOf(acme.workspaceId()), queue.judged)
    }

    @Test
    fun aPushThatIsntANoticeForThisPhoneShowsNothingAndIsLetGo() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        acme.beginNoticeRegistration()
        inbox.addArrived(acme.workspaceId(), ByteArray(NOTICE_BYTES) { 1 })
        val notifications = FakeNotifications()

        NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {}).judgeArrived(acme.workspaceId())

        assertTrue(notifications.notices.isEmpty())
        assertTrue(inbox.arrived(acme.workspaceId()).isEmpty())
        assertTrue(queue.synced.isEmpty())
    }

    @Test
    fun savedAlertsCanShowWithoutASync() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val notifications = FakeNotifications()

        NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {}).showSavedAlerts(acme.workspaceId())

        assertEquals(listOf(acme.workspaceId()), notifications.appliedIn)
    }

    @Test
    fun afterASyncEachNotificationIsCheckedInTheOrderItShowsAndTheWaitingNoticesAreDone() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val general = acme.channels().single()
        val stored = acme.sendMessage(general.id, "what was written", null)
        val shown = listOf(
            ShownNotification("${acme.workspaceId()}/message:$stored", Shown.Message(stored, ShownFrom.NOTICE)),
            ShownNotification("${acme.workspaceId()}/message:never-stored", Shown.Message("never-stored", ShownFrom.NOTICE)),
        )
        val notifications = FakeNotifications(shown)
        acme.beginNoticeRegistration()
        inbox.addWaiting(acme.workspaceId(), ByteArray(NOTICE_BYTES) { 1 })

        NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {}).syncAndCheck(acme.workspaceId(), 5_000)

        val (checked, after) = notifications.applied.single()
        assertEquals(shown, checked)
        val update = after.shown.first() as ShownCheck.Update
        assertEquals("what was written", (update.subject as AlertSubject.Message).preview)
        assertEquals(ShownCheck.Remove, after.shown.last())
        assertTrue(inbox.waiting(acme.workspaceId()).isEmpty())
    }

    @Test
    fun aSwipeIsConfirmedInItsWorkspaceAndOneForAWorkspaceGoneIsLetGo() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val general = acme.channels().single()
        val stored = acme.sendMessage(general.id, "lunch?", null)
        val handling = NoticeHandling(core, inbox, FakeNotifications(), queue, ConversationOnScreen(), updateRemovals = {}, log = {})
        inbox.addArrived("ffff000011112222", ByteArray(NOTICE_BYTES))

        handling.swiped(SwipedMessage(acme.workspaceId(), MessageReceipt(general.id, stored)))
        handling.swiped(SwipedMessage("ffff000011112222", MessageReceipt(general.id, stored)))

        assertTrue(inbox.arrived("ffff000011112222").isEmpty())
    }

    @Test
    fun aSwipeInAWorkspaceThatWontOpenFailsAsTheCoreDoes() = runBlocking {
        val phone = folder.newFolder()
        val keys = MemoryKeyStore()
        val before = testCore(phone, keys)
        val acme = before.createAcme()
        val workspaceId = acme.workspaceId()
        val general = acme.channels().single()
        val stored = acme.sendMessage(general.id, "lunch?", null)
        before.app.closeAll()
        acme.close()
        before.app.close()
        // Without its device key, the workspace can't open.
        keys.secrets.clear()
        val handling = NoticeHandling(testCore(phone, keys), inbox, FakeNotifications(), queue, ConversationOnScreen(), updateRemovals = {}, log = {})
        val failures = mutableListOf<String>()

        coreCall({ failures += it }) { handling.swiped(SwipedMessage(workspaceId, MessageReceipt(general.id, stored))) }

        assertEquals(listOf("workspace $workspaceId didn't open: This workspace couldn't open. Home shows why."), failures)
    }

    @Test
    fun noticesWaitWhileACheckRuns() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        acme.beginNoticeRegistration()
        val applying = CompletableDeferred<Unit>()
        val finishApplying = CompletableDeferred<Unit>()
        val notifications = FakeNotifications(onApply = {
            applying.complete(Unit)
            runBlocking { finishApplying.await() }
        })
        val handling = NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {})
        val checking = launch(Dispatchers.IO) { handling.syncAndCheck(acme.workspaceId(), 5_000) }
        withTimeout(10_000) { applying.await() }

        inbox.addArrived(acme.workspaceId(), ByteArray(NOTICE_BYTES) { 1 })
        val judging = launch(Dispatchers.IO) { handling.judgeArrived(acme.workspaceId()) }
        try {
            delay(500)
            assertEquals("not judged while the check runs", 1, inbox.arrived(acme.workspaceId()).size)
        } finally {
            finishApplying.complete(Unit)
        }
        withTimeout(10_000) { joinAll(checking, judging) }
        assertTrue(inbox.arrived(acme.workspaceId()).isEmpty())
    }

    @Test
    fun aPushForAWorkspaceNoLongerOnThePhoneIsLetGoQuietly() = runBlocking {
        val core = testCore(folder.newFolder())
        val gone = "0f1e2d3c4b5a6978"
        inbox.addArrived(gone, ByteArray(NOTICE_BYTES))
        val handling = NoticeHandling(core, inbox, FakeNotifications(), queue, ConversationOnScreen(), updateRemovals = {}, log = {})

        handling.judgeArrived(gone)
        inbox.addWaiting(gone, ByteArray(NOTICE_BYTES))
        handling.syncAndCheck(gone, 5_000)

        assertTrue(inbox.workspaces().isEmpty())
        assertTrue(queue.synced.isEmpty())
    }

    @Test
    fun aWorkspaceWhoseCheckFailsDoesntStopTheOthers() = runBlocking {
        val core = testCore(folder.newFolder())
        core.createAcme()
        core.app.createWorkspace("Beta", "Bo", unusedBucket())
        val (first, second) = core.app.workspaces().map { it.workspaceId }
        // With no registration, the core can't judge a notice: it fails rather than guess.
        inbox.addWaiting(first, ByteArray(NOTICE_BYTES) { 1 })
        val notifications = FakeNotifications()
        val failures = mutableListOf<String>()

        NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {}).checkAll(5_000) { failures += it }

        assertEquals(1, failures.size)
        assertEquals(listOf(second), notifications.appliedIn)
    }

    @Test
    fun aRemovalASyncBroughtDeletesTheWorkspaceInsteadOfShowingItsAlerts() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { workspace ->
            workspace.rehearseRemoval()
            workspace.workspaceId()
        }
        val notifications = FakeNotifications()
        val removals = testRemovals(core)
        val handling = NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = removals::update, log = {})

        handling.syncAndCheck(acme, 5_000)

        assertEquals(emptyList<String>(), core.app.workspaces().map { it.workspaceId })
        assertEquals(listOf("Acme"), removals.notes.value.map { it.name })
        assertEquals(emptyList<String>(), notifications.appliedIn)
    }

    @Test
    fun aRemovedWorkspaceStillToBeDeletedShowsNoAlertAndWhatItShowedGoes() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        acme.rehearseRemoval()
        val notifications = FakeNotifications()

        NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {}).showSavedAlerts(acme.workspaceId())

        assertEquals(emptyList<String>(), notifications.appliedIn)
        assertEquals(listOf(acme.workspaceId()), notifications.cleared)
    }

    @Test
    fun aLockedWorkspaceShowsNoNoticeOrAlertAndWhatItShowedGoes() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        acme.beginNoticeRegistration()
        acme.rehearseLikelyRemoval()
        val notifications = FakeNotifications()
        val handling = NoticeHandling(core, inbox, notifications, queue, ConversationOnScreen(), updateRemovals = {}, log = {})
        inbox.addArrived(acme.workspaceId(), ByteArray(NOTICE_BYTES) { 1 })

        handling.judgeArrived(acme.workspaceId())
        assertEquals("a sync may show it's still in", listOf(acme.workspaceId()), queue.synced)
        handling.syncAndCheck(acme.workspaceId(), 5_000)

        assertTrue(notifications.notices.isEmpty())
        assertEquals(emptyList<String>(), notifications.appliedIn)
        assertEquals(listOf(acme.workspaceId()), notifications.cleared)
        assertTrue(inbox.workspaces().isEmpty())
    }
}
