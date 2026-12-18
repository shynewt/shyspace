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

class SyncRetryTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val problem = SyncLine.Problem("can't reach the workspace's storage: Connection refused", isLasting = true)

    @Test
    fun aProblemShowsAsTriedAgainUntilAPassEnds() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        core.app.goOnline()
        val retry = SyncRetry()
        assertEquals(problem, retry.shown(problem))

        retry.start(acme::checkNow)
        assertEquals(problem.copy(isTryingAgain = true), retry.shown(problem))
        retry.follow(Change.Channels)
        assertEquals("only a pass ending ends it", problem.copy(isTryingAgain = true), retry.shown(problem))

        retry.follow(Change.Sync)
        assertEquals(problem, retry.shown(problem))
        core.app.closeAll()
    }

    @Test
    fun withNothingToRunThePassNothingIsTriedAgain() = runBlocking {
        // Offline: as when going online failed.
        val core = testCore(folder.root)
        val retry = SyncRetry()

        retry.start(core.createAcme()::checkNow)

        assertEquals(problem, retry.shown(problem))
        core.app.closeAll()
    }

    @Test
    fun onlyAProblemIsTriedAgain() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        core.app.goOnline()
        val retry = SyncRetry()

        retry.start(acme::checkNow)

        assertEquals(SyncLine.SignedAsThisDevice, retry.shown(SyncLine.SignedAsThisDevice))
        assertEquals(null, retry.shown(null))
        core.app.closeAll()
    }

    @Test
    fun aPassEndingBeforeTheCoreAnswersEndsTheTrying() {
        val retry = SyncRetry()

        retry.start {
            retry.follow(Change.Sync)
            true
        }

        assertEquals(problem, retry.shown(problem))
    }
}
