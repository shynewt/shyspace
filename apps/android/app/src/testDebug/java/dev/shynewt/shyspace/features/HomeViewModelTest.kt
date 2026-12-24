package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.MainThreadRule
import dev.shynewt.shyspace.MemoryKeyStore
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.testRemovals
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.features.activity.ActivityViewModel
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.home.HomeViewModel
import dev.shynewt.shyspace.features.home.LockCheck
import dev.shynewt.shyspace.features.home.Removable
import dev.shynewt.shyspace.features.home.workspaceToShow
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.testCore
import dev.shynewt.shyspace.unusedBucket
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_core.WorkspaceItem
import uniffi.shy_ffi.MemoryBucket
import uniffi.shy_ffi.OpenFailure
import uniffi.shy_core.PrivateAccess

class HomeViewModelTest {
    @get:Rule
    val folder = TemporaryFolder()

    @get:Rule
    val mainThread = MainThreadRule()

    @Test
    fun aPhoneWithoutWorkspacesSaysSo() = runBlocking {
        val home = mainThread.viewModel { homeOn(testCore(folder.root)) }
        val state = withTimeout(5_000) { home.state.first { it !is HomeState.Loading } }
        assertEquals(HomeState.NoWorkspace(), state)
    }

    @Test
    fun aCreateThatFailsKeepsTheFormAndSaysWhy() = runBlocking {
        val home = mainThread.viewModel { homeOn(testCore(folder.root)) }
        withTimeout(5_000) { home.state.first { it is HomeState.NoWorkspace } }

        // The core refuses a name with an invisible character in it.
        home.createWorkspace("Acme", memberName = "A\u200Bda", unusedBucket())

        val state = withTimeout(5_000) {
            home.state.first { it is HomeState.NoWorkspace && it.createError != null }
        } as HomeState.NoWorkspace
        assertEquals(false, state.isCreating)
    }

    @Test
    fun aWorkspaceThatWontOpenCanBeRemovedFromThisPhone() = runBlocking {
        val keys = MemoryKeyStore()
        val before = testCore(folder.root, keys)
        val acme = before.createAcme()
        val workspaceId = acme.workspaceId()
        before.app.closeAll()
        acme.close()
        before.app.close()
        // Without its device key, the workspace can't open.
        keys.secrets.clear()
        val home = mainThread.viewModel { homeOn(testCore(folder.root, keys)) }
        val failed = withTimeout(5_000) { home.state.first { it is HomeState.Failed } } as HomeState.Failed
        assertEquals(listOf(Removable(workspaceId, "Acme")), failed.removable)

        val removed = CompletableDeferred<Unit>()
        home.removeFromDevice(workspaceId, onRemoved = { removed.complete(Unit) })

        assertEquals(HomeState.NoWorkspace(), withTimeout(5_000) { home.state.first { it is HomeState.NoWorkspace } })
        withTimeout(5_000) { removed.await() }
    }

    @Test
    fun aWorkspaceShowsItsChannels() = runBlocking {
        val core = testCore(folder.root)
        core.createAcme()
        val home = mainThread.viewModel { homeOn(core) }

        val ready = withTimeout(5_000) { home.state.first { it is HomeState.Ready } } as HomeState.Ready
        assertEquals("Acme", ready.workspaceName)
        assertEquals(listOf("Ada"), ready.members.map { it.name })
        assertEquals(listOf("general"), ready.channels.map { it.name })
        assertEquals(PrivateAccess.READY, ready.privateAccess)
        assertEquals(null, ready.removal)
        assertEquals(null, ready.syncLine)
    }

    @Test
    fun theWorkspaceShownCanBeRemovedFromThisPhoneOnceActivityLetsGoOfIt() = runBlocking {
        val core = testCore(folder.root)
        val workspaceId = core.createAcme().use { it.workspaceId() }
        val home = mainThread.viewModel { homeOn(core) }
        val activity = mainThread.viewModel { ActivityViewModel(core) }
        withTimeout(5_000) { home.state.first { it is HomeState.Ready } }
        activity.follow(workspaceId)
        withTimeout(5_000) { activity.state.first { !it.isLoading } }

        activity.stopFollowing()
        home.removeFromDevice(workspaceId, onRemoved = {})

        assertEquals(HomeState.NoWorkspace(), withTimeout(5_000) { home.state.first { it is HomeState.NoWorkspace } })
        assertEquals(emptyList<String>(), core.app.workspaces().map { it.workspaceId })
    }

    @Test
    fun aReplacedWorkspaceNoLongerSteersHome() = runBlocking {
        val core = testCore(folder.root)
        val home = mainThread.viewModel { homeOn(core) }
        withTimeout(5_000) { home.state.first { it is HomeState.NoWorkspace } }
        home.createWorkspace("Acme", "Ada", unusedBucket())
        val acme = withTimeout(5_000) { home.state.first { it is HomeState.Ready } as HomeState.Ready }

        home.createWorkspace("Beta", "Ada", unusedBucket())
        withTimeout(5_000) { home.state.first { it is HomeState.Ready && it.workspaceName == "Beta" } }
        core.app.workspace(acme.workspaceId)?.use { it.sendMessage(acme.channels.first().id, "still there?", null) }
        delay(500)

        assertEquals("Beta", (home.state.value as HomeState.Ready).workspaceName)
    }

    @Test
    fun tryAgainShowsTryingUntilAPassEnds() = runBlocking {
        val bucket = MemoryBucket()
        val core = testCore(folder.root, bucket = bucket)
        val acme = core.createAcme()
        bucket.takeDown()
        core.app.goOnline()
        val home = mainThread.viewModel { homeOn(core) }
        withTimeout(30_000) { home.state.first { it.syncProblem() != null } }
        // From the pass this asks for on, checks come five minutes apart, so
        // only Try again brings a pass within the wait below.
        acme.syncInTheBackground()
        val failedBefore = acme.syncProblems().lastFailedMs
        assertTrue(acme.checkNow())
        withTimeout(30_000) { while (acme.syncProblems().lastFailedMs == failedBefore) delay(50) }

        home.tryAgain()

        withTimeout(5_000) { home.state.first { it.syncProblem()?.isTryingAgain == true } }
        withTimeout(30_000) { home.state.first { it.syncProblem()?.isTryingAgain == false } }
        bucket.bringBack()
        core.app.closeAll()
    }

    private fun HomeState.syncProblem() = (this as? HomeState.Ready)?.syncLine as? SyncLine.Problem

    @Test
    fun aWorkspaceThisPhoneWasRemovedFromGivesWayToTheNextOneThenToTheWelcomeScreen() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val beta = core.app.createWorkspace("Beta", "Ada", unusedBucket())
        val removals = testRemovals(core)
        val home = mainThread.viewModel { HomeViewModel(core, removals) }
        withTimeout(5_000) { home.state.first { it is HomeState.Ready && it.workspaceName == "Acme" } }

        acme.use { it.rehearseRemoval() }

        withTimeout(10_000) { home.state.first { it is HomeState.Ready && it.workspaceName == "Beta" } }
        assertEquals(listOf("Acme"), removals.notes.value.map { it.name })
        home.dismissRemoval(removals.notes.value.single().workspaceId)
        withTimeout(5_000) { removals.notes.first { it.isEmpty() } }

        beta.use { it.rehearseRemoval() }

        withTimeout(10_000) { home.state.first { it is HomeState.NoWorkspace } }
        assertEquals(listOf("Beta"), removals.notes.value.map { it.name })
    }

    @Test
    fun aWorkspaceAboutToBeDeletedNeverAsksWhetherToKeepReadingIt() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val home = mainThread.viewModel { homeOn(core) }
        withTimeout(5_000) { home.state.first { it is HomeState.Ready } }
        val seen = CopyOnWriteArrayList<HomeState>()
        val watching = launch(Dispatchers.Unconfined) { home.state.collect { seen += it } }
        val isMainBusy = CompletableDeferred<Unit>()
        val mainMayGoOn = CompletableDeferred<Unit>()
        launch(Dispatchers.Main) {
            isMainBusy.complete(Unit)
            runBlocking { mainMayGoOn.await() }
        }
        isMainBusy.await()

        // A message Home handles only once the phone is already removed.
        acme.sendMessage(acme.channels().single().id, "bye", null)
        acme.rehearseRemoval()
        acme.close()
        delay(300)
        mainMayGoOn.complete(Unit)

        withTimeout(10_000) { home.state.first { it is HomeState.NoWorkspace } }
        watching.cancel()
        assertEquals(emptyList<HomeState>(), seen.filter { it is HomeState.Ready && it.removal != null })
    }

    @Test
    fun aLockedWorkspaceShowsNothingOfItselfUntilCheckingAgainWorks() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val beta = core.app.createWorkspace("Beta", "Ada", unusedBucket()).use { it.workspaceId() }
        val home = mainThread.viewModel { homeOn(core) }
        withTimeout(5_000) { home.state.first { it is HomeState.Ready } }

        acme.use { it.rehearseLikelyRemoval() }

        val locked = withTimeout(5_000) { home.state.first { it is HomeState.Locked } } as HomeState.Locked
        assertEquals("Acme", locked.workspaceName)
        assertEquals(LockCheck.NotAsked, locked.check)
        assertEquals(listOf(beta), locked.others.map { it.workspaceId })

        val reopened = CompletableDeferred<Unit>()
        home.checkAgain(onReopened = { reopened.complete(Unit) })

        assertEquals("Acme", (withTimeout(30_000) { home.state.first { it is HomeState.Ready } } as HomeState.Ready).workspaceName)
        withTimeout(5_000) { reopened.await() }
    }

    @Test
    fun aCheckWithNoAnswerSaysWhyAndCanBeAskedAgain() = runBlocking {
        val bucket = MemoryBucket()
        val core = testCore(folder.root, bucket = bucket)
        core.createAcme().use { it.rehearseLikelyRemoval() }
        val home = mainThread.viewModel { homeOn(core) }
        withTimeout(5_000) { home.state.first { it is HomeState.Locked } }
        bucket.takeDown()

        home.checkAgain(onReopened = {})

        val failed = withTimeout(40_000) { home.state.first { it is HomeState.Locked && it.check is LockCheck.Failed } } as HomeState.Locked
        assertTrue("it says why", (failed.check as LockCheck.Failed).reason.isNotBlank())
        bucket.bringBack()
        home.checkAgain(onReopened = {})
        withTimeout(30_000) { home.state.first { it is HomeState.Ready } }
        core.app.closeAll()
    }

    @Test
    fun anotherWorkspaceCanBeOpenedInsteadOfALockedOne() = runBlocking {
        val core = testCore(folder.root)
        core.createAcme().use { it.rehearseLikelyRemoval() }
        val beta = core.app.createWorkspace("Beta", "Ada", unusedBucket()).use { it.workspaceId() }
        val home = mainThread.viewModel { homeOn(core) }
        withTimeout(5_000) { home.state.first { it is HomeState.Locked } }

        home.openWorkspace(beta)

        withTimeout(5_000) { home.state.first { it is HomeState.Ready && it.workspaceId == beta } }
        Unit
    }

    @Test
    fun aLockedWorkspaceCanBeDeletedFromThisPhone() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme().use { workspace ->
            workspace.rehearseLikelyRemoval()
            workspace.workspaceId()
        }
        val removals = testRemovals(core)
        val home = mainThread.viewModel { HomeViewModel(core, removals) }
        withTimeout(5_000) { home.state.first { it is HomeState.Locked } }

        home.removeFromDevice(acme, onRemoved = {})

        withTimeout(10_000) { home.state.first { it is HomeState.NoWorkspace } }
        assertEquals("the person deleted it themselves", emptyList<String>(), removals.notes.value.map { it.name })
    }

    private fun homeOn(core: ShyCore) = HomeViewModel(core, testRemovals(core))

    @Test
    fun homeOpensOnTheWorkspaceALinkJustOpened() {
        fun listed(id: String, isReading: Boolean) =
            WorkspaceItem(workspaceId = id, name = id, icon = null, isLive = true, isMuted = false, isReading = isReading)
        val acme = listed("acme", isReading = false)
        val linking = listed("linking", isReading = true)

        assertEquals("linking", workspaceToShow(listOf(acme, linking), failures = emptyList(), chosen = null))
        assertEquals("linking", workspaceToShow(listOf(acme, linking), failures = emptyList(), chosen = "acme"))
        assertEquals("acme", workspaceToShow(listOf(acme), failures = emptyList(), chosen = null))
        assertEquals(null, workspaceToShow(listOf(acme), failures = listOf(OpenFailure("acme", "The bucket can't be reached.")), chosen = null))
        assertEquals(null, workspaceToShow(emptyList(), failures = emptyList(), chosen = null))
    }
}
