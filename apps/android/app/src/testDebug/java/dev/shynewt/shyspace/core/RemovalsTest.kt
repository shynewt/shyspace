package dev.shynewt.shyspace.core

import dev.shynewt.shyspace.MemoryKeyStore
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import dev.shynewt.shyspace.unusedBucket
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.onSubscription
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_core.RemovalNote
import uniffi.shy_ffi.MemoryBucket

class RemovalsTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val effects = FakeRemovalEffects()

    @Test
    fun aRemovalDeletesTheWorkspaceAndLeavesANoteUntilItsDismissed() = runBlocking {
        val keys = MemoryKeyStore()
        val core = testCore(folder.root, keys)
        val acme = core.removedFromAcme()
        val removals = testRemovals(core, effects)

        removals.update()

        assertEquals(emptyList<String>(), core.app.workspaces().map { it.workspaceId })
        assertTrue("its device key is gone", keys.secrets.isEmpty())
        val note = RemovalNote(acme, "Acme", isOnlyThisDevice = true)
        assertEquals(listOf(note), removals.notes.value)
        assertEquals(setOf(acme), removals.hidden.value)

        // Still there for an app started again, until dismissed.
        val restarted = testRemovals(core)
        restarted.update()
        assertEquals(listOf(note), restarted.notes.value)
        restarted.dismiss(acme)
        assertEquals(emptyList<RemovalNote>(), restarted.notes.value)
        assertEquals(emptyList<RemovalNote>(), core.app.removalNotes())
    }

    @Test
    fun aWorkspaceIsHiddenAndItsNotificationsClearedBeforeItsDeleted() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.removedFromAcme()
        val held = checkNotNull(core.app.workspace(acme))
        val removals = testRemovals(core, effects)

        val updating = async(Dispatchers.Default) { removals.update() }
        withTimeout(5_000) { removals.hidden.first { acme in it } }
        assertEquals("nothing says it's gone while a screen still holds it", emptyList<RemovalNote>(), removals.notes.value)
        held.close()
        withTimeout(10_000) { updating.await() }

        assertEquals(listOf("clear $acme", "notify $acme", "forget erased"), effects.asked)
    }

    @Test
    fun aRemovalIsNotifiedOnceAndOnlyWhenNoScreenShowsTheNotes() = runBlocking {
        val core = testCore(folder.root)
        val removals = testRemovals(core, effects)
        val isScreenThere = CompletableDeferred<Unit>()
        val screen = launch(Dispatchers.Default) { removals.notes.onSubscription { isScreenThere.complete(Unit) }.collect {} }
        withTimeout(5_000) { isScreenThere.await() }
        val acme = core.removedFromAcme()
        removals.update()
        screen.cancelAndJoin()
        assertEquals(listOf("clear $acme", "forget erased"), effects.asked)

        val beta = core.app.createWorkspace("Beta", "Ada", unusedBucket()).use { workspace ->
            workspace.rehearseRemoval()
            workspace.workspaceId()
        }
        removals.update()
        removals.update()

        assertEquals(listOf("clear $beta", "notify $beta", "forget erased"), effects.asked.drop(2))
        removals.dismiss(beta)
        assertEquals("stop notifying $beta", effects.asked.last())
    }

    @Test
    fun aWorkspaceItMayHaveBeenRemovedFromIsHiddenAndKeptUntilASyncWorks() = runBlocking {
        val bucket = MemoryBucket()
        val core = testCore(folder.root, bucket = bucket)
        val acme = core.createAcme().use { workspace ->
            workspace.rehearseLikelyRemoval()
            workspace.workspaceId()
        }
        val removals = testRemovals(core, effects)

        removals.update()
        removals.update()

        assertEquals(setOf(acme), removals.hidden.value)
        assertEquals(listOf(acme), core.app.workspaces().map { it.workspaceId })
        assertEquals(emptyList<RemovalNote>(), removals.notes.value)
        assertEquals(listOf("clear $acme"), effects.asked)

        core.app.reopen(acme)
        core.app.workspace(acme)?.use { it.syncOnce(20_000uL) }
        removals.update()

        assertEquals(emptySet<String>(), removals.hidden.value)
    }

    private suspend fun ShyCore.removedFromAcme(): String = createAcme().use { workspace ->
        workspace.rehearseRemoval()
        workspace.workspaceId()
    }
}
