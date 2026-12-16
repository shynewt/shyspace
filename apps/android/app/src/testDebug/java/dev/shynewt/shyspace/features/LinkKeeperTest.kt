package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.features.onboarding.LinkCheck
import dev.shynewt.shyspace.features.onboarding.LinkKeeper
import dev.shynewt.shyspace.features.onboarding.PhoneLinking
import dev.shynewt.shyspace.features.onboarding.PickedUpLink
import dev.shynewt.shyspace.features.onboarding.RestartCheck
import dev.shynewt.shyspace.features.onboarding.StopOutcome
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test
import uniffi.shy_ffi.ShyException

class LinkKeeperTest {
    /** The core's linking after the hand-over, scripted. */
    private class ScriptedLinking(private val resumed: PickedUpLink?) : PhoneLinking {
        val added = CompletableDeferred<Unit>()
        @Volatile var waits = 0

        override fun readLinkCode(text: String): Unit = error("not part of waiting")

        override suspend fun beginLink(code: String): LinkCheck = error("not part of waiting")

        override suspend fun waitForLinkHandover(): String = error("not part of waiting")

        override suspend fun waitUntilLinked() {
            waits++
            added.await()
        }

        override suspend fun cancelLink(): StopOutcome = error("not part of waiting")

        @Volatile var resumes = 0

        /** Holds the core's answer back while set. */
        @Volatile var heldResume: CompletableDeferred<Unit>? = null

        override suspend fun resumeLink(): PickedUpLink? {
            resumes++
            heldResume?.await()
            return resumed
        }

        override suspend fun recheckLink(): RestartCheck = error("not part of waiting")
    }

    private val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    @After
    fun endTheApp() = appScope.cancel()

    @Test
    fun theWaitToBeAddedRunsOnceHoweverOftenItIsAskedFor() = runBlocking {
        val linking = ScriptedLinking(resumed = null)
        val keeper = LinkKeeper(linking, appScope)

        keeper.waitUntilAdded()
        keeper.waitUntilAdded()
        withTimeout(5_000) { while (linking.waits == 0) delay(10) }
        linking.added.complete(Unit)

        assertEquals(1, linking.waits)
    }

    @Test
    fun beingAddedIsToldOnce() = runBlocking {
        val linking = ScriptedLinking(resumed = null)
        val added = CompletableDeferred<Unit>()
        var adds = 0
        val keeper = LinkKeeper(linking, appScope, onAdded = { adds++; added.complete(Unit) })

        keeper.waitUntilAdded()
        linking.added.complete(Unit)

        withTimeout(5_000) { added.await() }
        assertEquals(1, adds)
    }

    @Test
    fun aWaitThatEndsWithoutBeingAddedSaysWhy() = runBlocking {
        val linking = ScriptedLinking(resumed = null)
        var isAdded = false
        val keeper = LinkKeeper(linking, appScope, onAdded = { isAdded = true })
        linking.added.completeExceptionally(ShyException.Failed("This device wasn't added within a week, so nothing was kept. Link again from your other device."))

        keeper.waitUntilAdded()

        val why = withTimeout(5_000) { keeper.problem.first { it != null } }
        assertEquals("This device wasn't added within a week, so nothing was kept. Link again from your other device.", why)
        assertFalse(isAdded)
    }

    @Test
    fun aResumedLinkThatReadsGoesOnWaitingToBeAdded() = runBlocking {
        val linking = ScriptedLinking(resumed = PickedUpLink.Reading("w1"))
        val keeper = LinkKeeper(linking, appScope)

        assertEquals(PickedUpLink.Reading("w1"), keeper.takeInterruptedLink())

        withTimeout(5_000) { while (linking.waits == 0) delay(10) }
        assertEquals(1, linking.waits)
    }

    @Test
    fun aResumedLinkStillWaitingForItsHandoverIsForTheLinkScreen() = runBlocking {
        val linking = ScriptedLinking(resumed = PickedUpLink.Waiting)
        val keeper = LinkKeeper(linking, appScope)

        assertEquals(PickedUpLink.Waiting, keeper.takeInterruptedLink())
        delay(100)

        assertEquals(0, linking.waits)
    }

    @Test
    fun aLinkIsPickedUpOnceInTheAppsLifeHandedOutOnceAndStaysKnown() = runBlocking {
        val linking = ScriptedLinking(resumed = PickedUpLink.Waiting)
        val keeper = LinkKeeper(linking, appScope)

        assertEquals(PickedUpLink.Waiting, keeper.takeInterruptedLink())
        assertEquals(null, keeper.takeInterruptedLink())

        assertEquals(1, linking.resumes)
        assertEquals(PickedUpLink.Waiting, keeper.interruptedLink())
    }

    @Test
    fun aScreenGoingAwayMidPickUpLeavesTheLinkForTheNextOne() = runBlocking {
        val linking = ScriptedLinking(resumed = PickedUpLink.Waiting)
        val held = CompletableDeferred<Unit>()
        linking.heldResume = held
        val keeper = LinkKeeper(linking, appScope)

        // A turned phone rebuilds its screens while the core is still answering.
        val firstScreen = launch(Dispatchers.Default) { keeper.takeInterruptedLink() }
        withTimeout(5_000) { while (linking.resumes == 0) delay(10) }
        firstScreen.cancelAndJoin()
        held.complete(Unit)

        assertEquals(PickedUpLink.Waiting, withTimeout(5_000) { keeper.takeInterruptedLink() })
        assertEquals(1, linking.resumes)
    }

    @Test
    fun aCallerAlreadyCancelledWhenThePickUpIsDoneDoesNotTakeIt() = runBlocking {
        val linking = ScriptedLinking(resumed = PickedUpLink.Waiting)
        val held = CompletableDeferred<Unit>()
        linking.heldResume = held
        val keeper = LinkKeeper(linking, appScope)
        val firstScreen = launch(Dispatchers.Default) { keeper.takeInterruptedLink() }
        withTimeout(5_000) { while (linking.resumes == 0) delay(10) }
        firstScreen.cancelAndJoin()
        held.complete(Unit)
        withTimeout(5_000) { keeper.interruptedLink() }

        // Off the main thread, a screen can be cancelled just as the finished pick-up comes back.
        launch(Dispatchers.Default) {
            cancel()
            keeper.takeInterruptedLink()
        }.join()

        assertEquals(PickedUpLink.Waiting, withTimeout(5_000) { keeper.takeInterruptedLink() })
    }
}
