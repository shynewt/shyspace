package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.features.sync.SyncRetry
import dev.shynewt.shyspace.testCore
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_core.Change
import uniffi.shy_ffi.ShyException

class SyncRetryTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val problem = SyncLine.Problem("can't reach the workspace's storage: Connection refused", isLasting = true)

    /** What the screen showed each time it was told to look. */
    private val shown = mutableListOf<SyncLine?>()

    private suspend fun SyncRetry.start(tryAgain: suspend () -> Unit) = start(tryAgain) { shown += shown(problem) }

    @Test
    fun aProblemShowsAsTriedAgainUntilAPassEnds() = runBlocking {
        val retry = SyncRetry()
        assertEquals(problem, retry.shown(problem))

        retry.start {}
        assertEquals("from the tap on", problem.copy(isTryingAgain = true), shown.first())
        retry.follow(Change.Channels)
        assertEquals("only a pass ending ends it", problem.copy(isTryingAgain = true), retry.shown(problem))

        retry.follow(Change.Sync)
        assertEquals(problem, retry.shown(problem))
    }

    @Test
    fun offlineItGoesOnlineAndAPassComes() = runBlocking {
        // As when going online failed.
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val retry = SyncRetry()

        retry.start(acme::tryAgain)

        assertEquals(problem.copy(isTryingAgain = true), retry.shown(problem))
        core.app.closeAll()
    }

    @Test
    fun whenNoPassWillComeTheProblemSaysWhyUntilTheNextOneEnds() = runBlocking {
        val retry = SyncRetry()

        retry.start { throw ShyException.Failed("couldn't go online: no network") }

        val refused = problem.copy(reason = "couldn't go online: no network")
        assertEquals(listOf(problem.copy(isTryingAgain = true), refused), shown)
        assertEquals("a shown line that was trying stops", refused, retry.shown(problem.copy(isTryingAgain = true)))
        retry.follow(Change.Sync)
        assertEquals(problem, retry.shown(problem))
    }

    @Test
    fun onlyAProblemIsTriedAgain() = runBlocking {
        val retry = SyncRetry()

        retry.start {}

        assertEquals(SyncLine.SignedAsThisDevice, retry.shown(SyncLine.SignedAsThisDevice))
        assertEquals(null, retry.shown(null))
    }

    @Test
    fun aPassEndingBeforeTheCoreAnswersEndsTheTrying() = runBlocking {
        val retry = SyncRetry()

        retry.start { retry.follow(Change.Sync) }

        assertEquals(problem, retry.shown(problem))
    }
}
