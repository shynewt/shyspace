package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.MainThreadRule
import dev.shynewt.shyspace.MemoryKeyStore
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.features.activity.ActivityViewModel
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.home.HomeViewModel
import dev.shynewt.shyspace.features.home.Removable
import dev.shynewt.shyspace.features.home.workspaceToShow
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.testCore
import dev.shynewt.shyspace.unusedBucket
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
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
        val home = mainThread.viewModel { HomeViewModel(testCore(folder.root)) }
        val state = withTimeout(5_000) { home.state.first { it !is HomeState.Loading } }
        assertEquals(HomeState.NoWorkspace(), state)
    }

    @Test
    fun aCreateThatFailsKeepsTheFormAndSaysWhy() = runBlocking {
        val home = mainThread.viewModel { HomeViewModel(testCore(folder.root)) }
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
        val home = mainThread.viewModel { HomeViewModel(testCore(folder.root, keys)) }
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
        val home = mainThread.viewModel { HomeViewModel(core) }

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
        val home = mainThread.viewModel { HomeViewModel(core) }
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
        val home = mainThread.viewModel { HomeViewModel(core) }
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
        val home = mainThread.viewModel { HomeViewModel(core) }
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
    fun homeOpensOnTheWorkspaceALinkJustOpened() {
        fun listed(id: String, isReading: Boolean) =
            WorkspaceItem(workspaceId = id, name = id, icon = null, isLive = true, isMuted = false, isReading = isReading)
        val acme = listed("acme", isReading = false)
        val linking = listed("linking", isReading = true)

        assertEquals("linking", workspaceToShow(listOf(acme, linking), failures = emptyList()))
        assertEquals("acme", workspaceToShow(listOf(acme), failures = emptyList()))
        assertEquals(null, workspaceToShow(listOf(acme), failures = listOf(OpenFailure("acme", "The bucket can't be reached."))))
        assertEquals(null, workspaceToShow(emptyList(), failures = emptyList()))
    }
}
