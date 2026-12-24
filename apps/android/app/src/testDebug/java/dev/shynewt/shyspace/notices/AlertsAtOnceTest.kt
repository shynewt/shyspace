package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineExceptionHandler
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_core.Change
import uniffi.shy_ffi.ChangeListener
import uniffi.shy_ffi.ShyException
import uniffi.shy_ffi.ShyWorkspace
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors

/** Subscriptions handed out instead of the core's, so a test can raise any change. */
private class FakeSubscriptions {
    private val listeners = mutableListOf<Pair<String, ChangeListener>>()
    var closed = 0
        private set

    val count get() = synchronized(this) { listeners.size }

    fun subscribe(workspace: ShyWorkspace, listener: ChangeListener): AutoCloseable {
        synchronized(this) { listeners += workspace.workspaceId() to listener }
        return AutoCloseable { synchronized(this) { closed++ } }
    }

    /** Raises [change] in [workspaceId], as its latest subscription hears it. */
    fun raise(workspaceId: String, change: Change) {
        val listener = synchronized(this) { listeners.last { it.first == workspaceId }.second }
        listener.onChange(change)
    }

    /** Tells the [index]th subscription to [workspaceId] that its instance closed, as the core does once it's gone. */
    fun sayClosed(workspaceId: String, index: Int) {
        val listener = synchronized(this) { listeners.filter { it.first == workspaceId }[index].second }
        listener.onClosed()
    }
}

class AlertsAtOnceTest {
    @get:Rule
    val folder = TemporaryFolder()

    /** What escaped a check: in the app, each would end it. */
    private val uncaught = mutableListOf<Throwable>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO + CoroutineExceptionHandler { _, error -> synchronized(uncaught) { uncaught += error } })
    private val subscriptions = FakeSubscriptions()
    private val checked = Channel<String>(Channel.UNLIMITED)
    private val removalUpdates = Channel<Unit>(Channel.UNLIMITED)
    private val failures = mutableListOf<String>()

    private val alert = Change.Alert("general", "general", "m1", "grace", "Grace", "lunch?")

    private fun alertsAtOnce(core: ShyCore, showSavedAlerts: suspend (String) -> Unit = { checked.send(it) }) =
        AlertsAtOnce(core, showSavedAlerts, { removalUpdates.send(Unit) }, scope, onFailure = { synchronized(failures) { failures += it } }, subscribe = subscriptions::subscribe)

    private suspend fun nextCheck() = withTimeout(5_000) { checked.receive() }

    /** Follows the workspaces and lets the check that following starts with pass. */
    private suspend fun following(core: ShyCore, workspaceId: String) = alertsAtOnce(core).also {
        it.follow()
        assertEquals(workspaceId, nextCheck())
    }

    /** Long enough for a check nobody should have asked for to have started. */
    private suspend fun noCheckFollows() {
        delay(300)
        assertTrue(checked.tryReceive().isFailure)
    }

    @After
    fun stop() = scope.cancel()

    @Test
    fun anAlertOrAPageMentionShowsItsWorkspacesSavedAlertsAtOnce() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        following(core, acme)

        subscriptions.raise(acme, alert)
        assertEquals(acme, nextCheck())
        subscriptions.raise(acme, Change.PageAlert("page", "Plans", "grace", "Grace", "@Ada look", ByteArray(0)))
        assertEquals(acme, nextCheck())
    }

    @Test
    fun otherChangesWaitForTheNextCheck() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        following(core, acme)

        subscriptions.raise(acme, Change.Sync)
        subscriptions.raise(acme, Change.Channels)

        noCheckFollows()
    }

    @Test
    fun aRemovalAndASyncThatMayHaveHiddenAWorkspaceAreActedOnWithNoScreenShowingIt() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        following(core, acme)

        for (change in listOf(Change.Removed, Change.Sync)) {
            subscriptions.raise(acme, change)
            withTimeout(5_000) { removalUpdates.receive() }
        }
        subscriptions.raise(acme, Change.Channels)

        noCheckFollows()
        assertTrue(removalUpdates.tryReceive().isFailure)
    }

    @Test
    fun alertsDuringACheckMakeOnlyOneMore() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val started = CompletableDeferred<Unit>()
        val release = CompletableDeferred<Unit>()
        var checks = 0
        alertsAtOnce(core) { workspaceId ->
            checks++
            started.complete(Unit)
            release.await()
            checked.send(workspaceId)
        }.follow()
        subscriptions.raise(acme, alert)
        withTimeout(5_000) { started.await() }

        repeat(5) { subscriptions.raise(acme, alert) }
        release.complete(Unit)

        nextCheck()
        nextCheck()
        noCheckFollows()
        assertEquals(2, checks)
    }

    @Test
    fun followingAWorkspaceChecksTheAlertsSavedBeforeOnce() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }

        alertsAtOnce(core).follow()

        assertEquals(acme, nextCheck())
        noCheckFollows()
    }

    @Test
    fun followingAgainKeepsAFollowedWorkspaceAndLetsItsCheckFinish() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val started = CompletableDeferred<Unit>()
        val release = CompletableDeferred<Unit>()
        val alertsAtOnce = alertsAtOnce(core) { workspaceId ->
            started.complete(Unit)
            release.await()
            checked.send(workspaceId)
        }
        alertsAtOnce.follow()
        subscriptions.raise(acme, alert)
        withTimeout(5_000) { started.await() }

        alertsAtOnce.follow()
        release.complete(Unit)

        assertEquals(acme, nextCheck())
        assertEquals(1, subscriptions.count)
        assertEquals(0, subscriptions.closed)
    }

    @Test
    fun aWorkspaceGoneWhenFollowingAgainIsLetGo() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val alertsAtOnce = following(core, acme)
        withTimeout(10_000) { core.app.leave(acme) }

        alertsAtOnce.follow()

        withTimeout(5_000) { while (subscriptions.closed < 1) delay(10) }
        assertEquals(1, subscriptions.count)
    }

    @Test
    fun aWorkspaceListedButClosedIsLetGoAndFollowedAfreshOnceItOpensAgain() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val alertsAtOnce = following(core, acme)
        core.app.closeAll()

        alertsAtOnce.follow()
        withTimeout(5_000) { while (subscriptions.closed < 1) delay(10) }
        core.app.openAll()
        alertsAtOnce.follow()

        assertEquals(acme, nextCheck())
        assertEquals(2, subscriptions.count)
    }

    @Test
    fun aWorkspaceOpenedAgainBeforeFollowingAgainIsFollowedAfreshOnceTheOldOneCloses() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val alertsAtOnce = following(core, acme)
        core.app.closeAll()
        core.app.openAll()
        alertsAtOnce.follow()

        subscriptions.sayClosed(acme, 0)

        assertEquals(acme, nextCheck())
        withTimeout(5_000) { while (subscriptions.closed < 1) delay(10) }
        assertEquals(2, subscriptions.count)
        subscriptions.raise(acme, alert)
        assertEquals(acme, nextCheck())
    }

    @Test
    fun anOldInstanceSayingLateThatItClosedLeavesTheNewOnesFollowerAlone() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val alertsAtOnce = following(core, acme)
        core.app.closeAll()
        alertsAtOnce.follow()
        core.app.openAll()
        alertsAtOnce.follow()
        assertEquals(acme, nextCheck())

        subscriptions.sayClosed(acme, 0)

        noCheckFollows()
        assertEquals(2, subscriptions.count)
    }

    @Test
    fun theCoreSayingAWorkspaceClosedLetsItBeFollowedAgainOnceOpen() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val alertsAtOnce = AlertsAtOnce(core, { checked.send(it) }, {}, scope, onFailure = { synchronized(failures) { failures += it } })
        alertsAtOnce.follow()
        assertEquals(acme, nextCheck())

        core.app.closeAll()
        core.app.openAll()
        alertsAtOnce.follow()

        assertEquals(acme, nextCheck())
        noCheckFollows()
        assertEquals(emptyList<String>(), synchronized(failures) { failures.toList() })
    }

    @Test
    fun aFollowerStoppedBeforeItStartsStillLetsGoOfItsSubscription() = runBlocking {
        val core = testCore(folder.newFolder())
        core.createAcme().close()
        val busy = Executors.newSingleThreadExecutor()
        val release = CountDownLatch(1)
        busy.execute { release.await() }
        try {
            val stopping = CoroutineScope(SupervisorJob() + busy.asCoroutineDispatcher())
            AlertsAtOnce(core, { checked.send(it) }, {}, stopping, onFailure = {}, subscribe = subscriptions::subscribe).follow()

            stopping.cancel()
            release.countDown()

            withTimeout(5_000) { while (subscriptions.closed < 1) delay(10) }
        } finally {
            release.countDown()
            busy.shutdown()
        }
    }

    @Test
    fun aJoinedWorkspaceTakingItsReadingOnesPlaceIsFollowedAgain() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        following(core, acme)

        subscriptions.raise(acme, Change.ReadingClosed)

        withTimeout(5_000) { while (subscriptions.count < 2 || subscriptions.closed < 1) delay(10) }
        assertEquals(acme, nextCheck())
        subscriptions.raise(acme, alert)
        assertEquals(acme, nextCheck())
    }

    @Test
    fun aCheckThatFailsIsReportedAndTheNextAlertChecksAgain() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        var isFirst = true
        alertsAtOnce(core) { workspaceId ->
            if (isFirst) {
                isFirst = false
                throw ShyException.Failed("the store is locked")
            }
            checked.send(workspaceId)
        }.follow()

        withTimeout(5_000) { while (synchronized(failures) { failures.isEmpty() }) delay(10) }
        subscriptions.raise(acme, alert)

        assertEquals(acme, nextCheck())
        assertEquals(listOf("the store is locked"), synchronized(failures) { failures.toList() })
    }

    @Test
    fun aCheckThatThrowsAnyErrorIsReportedAndTheNextAlertChecksAgain() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        var isFirst = true
        alertsAtOnce(core) { workspaceId ->
            if (isFirst) {
                isFirst = false
                error("a bug")
            }
            checked.send(workspaceId)
        }.follow()

        withTimeout(5_000) { while (synchronized(failures) { failures.isEmpty() } && synchronized(uncaught) { uncaught.isEmpty() }) delay(10) }
        subscriptions.raise(acme, alert)

        assertEquals(acme, nextCheck())
        assertEquals(listOf("a bug"), synchronized(failures) { failures.toList() })
        assertEquals(emptyList<Throwable>(), synchronized(uncaught) { uncaught.toList() })
    }

    @Test
    fun aWorkspaceRemovedWhileItsAlertWaitsIsSkippedAndNoted() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val notes = mutableListOf<String>()
        val opens = Channel<Unit>(Channel.UNLIMITED)
        val handling = NoticeHandling(
            core, NoticeInbox(folder.newFolder()), FakeNotifications(), FakeQueue(), ConversationOnScreen(),
            updateRemovals = {},
            log = { synchronized(notes) { notes += it } },
            openWorkspace = { workspaceId, onFailure ->
                opens.send(Unit)
                core.openWorkspace(workspaceId, onFailure)
            },
        )
        alertsAtOnce(core) { workspaceId ->
            handling.showSavedAlerts(workspaceId)
            checked.send(workspaceId)
        }.follow()
        assertEquals(acme, nextCheck())
        opens.receive()
        // Removing waits for every handle to close, after it took the workspace out of those open.
        val held = checkNotNull(core.app.workspace(acme))
        val leaving = scope.async { core.app.leave(acme) }
        withTimeout(5_000) { while (core.app.workspace(acme)?.use { true } == true) delay(10) }

        subscriptions.raise(acme, alert)
        withTimeout(5_000) { opens.receive() }
        held.close()
        withTimeout(10_000) { leaving.await() }
        withTimeout(5_000) {
            while (listOf(notes, failures, uncaught).all { synchronized(it) { it.isEmpty() } }) delay(10)
        }

        assertEquals(emptyList<Throwable>(), synchronized(uncaught) { uncaught.toList() })
        assertEquals(emptyList<String>(), synchronized(failures) { failures.toList() })
        assertEquals(1, synchronized(notes) { notes.size })
    }

    @Test
    fun aFollowedWorkspaceCanStillBeRemoved() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        AlertsAtOnce(core, { checked.send(it) }, {}, scope, onFailure = {}).follow()

        withTimeout(10_000) { core.app.leave(acme) }

        assertTrue(core.app.workspaces().isEmpty())
    }
}
