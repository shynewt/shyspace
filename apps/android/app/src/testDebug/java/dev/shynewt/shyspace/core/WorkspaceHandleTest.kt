package dev.shynewt.shyspace.core

import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.onEach
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_core.Change

class WorkspaceHandleTest {
    @get:Rule
    val folder = TemporaryFolder()

    @Test
    fun whenTheReadingWorkspaceClosesTheHandleSwapsForTheJoinedOneAndCarriesOn() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val general = acme.channels().single().id
        var runs = 0
        // The core's changes as a linked phone sees them: reading, then the joined workspace in its place.
        val handle = WorkspaceHandle(core, acme.workspaceId(), onFailure = { error(it) }) {
            runs++
            if (runs == 1) flowOf(Change.Sync, Change.ReadingClosed, Change.Channels) else flowOf(Change.Sync)
        }
        val reading = checkNotNull(handle.withWorkspace { it })

        val seen = withTimeout(5_000) { handle.changes().toList() }

        assertEquals(listOf<Change>(Change.Sync, Change.Sync), seen)
        assertThrows(IllegalStateException::class.java) { runBlocking { reading.channels() } }
        val joined = checkNotNull(handle.withWorkspace { it })
        assertNotSame(reading, joined)
        assertEquals(general, joined.channels().single().id)
        handle.close()
    }

    @Test
    fun workOnTheWorkspaceFinishesBeforeASwapClosesIt() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        var runs = 0
        val handle = WorkspaceHandle(core, acme.workspaceId(), onFailure = { error(it) }) {
            runs++
            if (runs == 1) flowOf(Change.ReadingClosed) else flowOf(Change.Sync)
        }
        val isWorking = CompletableDeferred<Unit>()
        val mayFinish = CompletableDeferred<Unit>()
        val work = async(Dispatchers.Default) {
            handle.withWorkspace { workspace ->
                isWorking.complete(Unit)
                mayFinish.await()
                workspace.channels().single().name
            }
        }
        isWorking.await()

        // The joined workspace takes over while the work is still going.
        val swapping = async(Dispatchers.Default) { handle.changes().toList() }
        delay(100)
        mayFinish.complete(Unit)

        assertEquals("general", withTimeout(5_000) { work.await() })
        assertEquals(listOf<Change>(Change.Sync), withTimeout(5_000) { swapping.await() })
        handle.close()
    }

    @Test
    fun aReadingWorkspaceThatClosesWithNothingJoinedSaysSo() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        var closings = 0
        // The link ended: the core takes the reading workspace away, and nothing joined in its place.
        val handle = WorkspaceHandle(core, acme.workspaceId(), onFailure = { error(it) }, onClosed = { closings++ }) {
            flow {
                emit(Change.Sync)
                core.app.closeAll()
                emit(Change.ReadingClosed)
            }
        }

        val seen = withTimeout(5_000) { handle.changes().toList() }

        assertEquals(listOf<Change>(Change.Sync), seen)
        assertEquals(1, closings)
        assertNull(handle.withWorkspace { it })
    }

    @Test
    fun oneThisPhoneWasRemovedFromIsLetGoSoItCanBeDeleted() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        var closings = 0
        val handle = WorkspaceHandle(core, acme.workspaceId(), onFailure = { error(it) }, onClosed = { closings++ })
        val held = checkNotNull(handle.withWorkspace { it })
        val isListening = CompletableDeferred<Unit>()
        val changes = async(Dispatchers.Default) { handle.changes().onEach { isListening.complete(Unit) }.toList() }
        withTimeout(5_000) { isListening.await() }

        acme.rehearseRemoval()

        withTimeout(5_000) { changes.await() }
        assertEquals(1, closings)
        assertThrows(IllegalStateException::class.java) { runBlocking { held.channels() } }
        assertNull(handle.withWorkspace { it })
    }

    @Test
    fun aLockedWorkspaceIsntOpenedForAScreenUnlessItMayShowIt() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        acme.rehearseLikelyRemoval()
        val failures = mutableListOf<String>()

        val screen = WorkspaceHandle(core, acme.workspaceId(), onFailure = { failures += it })
        assertEquals(emptyList<Change>(), withTimeout(5_000) { screen.changes().toList() })
        assertNull(screen.withWorkspace { it })
        assertEquals(listOf("This workspace is hidden on this phone. Home shows why."), failures)

        val home = WorkspaceHandle(core, acme.workspaceId(), onFailure = { error(it) }, mayShow = { true })
        assertEquals("Acme", home.withWorkspace { it.name() })
        home.close()
    }
}
