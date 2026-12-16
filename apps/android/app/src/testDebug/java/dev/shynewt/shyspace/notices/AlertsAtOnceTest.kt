package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineExceptionHandler
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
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
import uniffi.shy_ffi.ShyException
import uniffi.shy_ffi.ShyWorkspace

/** Subscriptions handed out instead of the core's, so a test can raise any change. */
private class FakeSubscriptions {
    private val listeners = mutableListOf<Pair<String, (Change) -> Unit>>()
    var closed = 0
        private set

    val count get() = synchronized(this) { listeners.size }

    fun subscribe(workspace: ShyWorkspace, onChange: (Change) -> Unit): AutoCloseable {
        synchronized(this) { listeners += workspace.workspaceId() to onChange }
        return AutoCloseable { synchronized(this) { closed++ } }
    }

    /** Raises [change] in [workspaceId], as its latest subscription hears it. */
    fun raise(workspaceId: String, change: Change) {
        val listener = synchronized(this) { listeners.last { it.first == workspaceId }.second }
        listener(change)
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
    private val failures = mutableListOf<String>()

    private val alert = Change.Alert("general", "general", "m1", "grace", "Grace", "lunch?")

    private fun alertsAtOnce(core: ShyCore, showSavedAlerts: suspend (String) -> Unit = { checked.send(it) }) =
        AlertsAtOnce(core, showSavedAlerts, scope, onFailure = { synchronized(failures) { failures += it } }, subscribe = subscriptions::subscribe)

    private suspend fun nextCheck() = withTimeout(5_000) { checked.receive() }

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
        alertsAtOnce(core).follow()

        subscriptions.raise(acme, alert)
        assertEquals(acme, nextCheck())
        subscriptions.raise(acme, Change.PageAlert("page", "Plans", "grace", "Grace", "@Ada look", ByteArray(0)))
        assertEquals(acme, nextCheck())
    }

    @Test
    fun otherChangesWaitForTheNextCheck() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        alertsAtOnce(core).follow()

        subscriptions.raise(acme, Change.Sync)
        subscriptions.raise(acme, Change.Channels)

        noCheckFollows()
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
    fun followingAgainLetsGoOfTheSubscriptionsBefore() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        val alertsAtOnce = alertsAtOnce(core)
        alertsAtOnce.follow()

        alertsAtOnce.follow()

        withTimeout(5_000) { while (subscriptions.closed < 1) delay(10) }
        assertEquals(2, subscriptions.count)
        subscriptions.raise(acme, alert)
        assertEquals(acme, nextCheck())
    }

    @Test
    fun aJoinedWorkspaceTakingItsReadingOnesPlaceIsFollowedAgain() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme().use { it.workspaceId() }
        alertsAtOnce(core).follow()

        subscriptions.raise(acme, Change.ReadingClosed)

        withTimeout(5_000) { while (subscriptions.count < 2) delay(10) }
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

        subscriptions.raise(acme, alert)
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

        subscriptions.raise(acme, alert)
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
        val handling = NoticeHandling(
            core, NoticeInbox(folder.newFolder()), FakeNotifications(), FakeQueue(), ConversationOnScreen(),
            log = { synchronized(notes) { notes += it } },
        )
        alertsAtOnce(core, handling::showSavedAlerts).follow()
        // Removing waits for every handle to close, after it took the workspace out of those open.
        val held = checkNotNull(core.app.workspace(acme))
        val leaving = scope.async { core.app.leave(acme) }
        withTimeout(5_000) { while (core.app.workspace(acme)?.use { true } == true) delay(10) }

        subscriptions.raise(acme, alert)
        delay(300)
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
        AlertsAtOnce(core, { checked.send(it) }, scope, onFailure = {}).follow()

        withTimeout(10_000) { core.app.leave(acme) }

        assertTrue(core.app.workspaces().isEmpty())
    }
}
