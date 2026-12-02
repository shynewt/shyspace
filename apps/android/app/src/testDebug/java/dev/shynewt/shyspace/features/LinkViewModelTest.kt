package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.MainThreadRule
import dev.shynewt.shyspace.features.onboarding.LinkCheck
import dev.shynewt.shyspace.features.onboarding.LinkStep
import dev.shynewt.shyspace.features.onboarding.LinkViewModel
import dev.shynewt.shyspace.features.onboarding.PhoneLinking
import dev.shynewt.shyspace.features.onboarding.PickedUpLink
import dev.shynewt.shyspace.features.onboarding.RestartCheck
import dev.shynewt.shyspace.features.onboarding.StopOutcome
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import uniffi.shy_ffi.ShyException

class LinkViewModelTest {
    @get:Rule
    val mainThread = MainThreadRule()

    /** The core's linking, scripted: whole codes are listed, and each step answers when the test completes it. */
    private class ScriptedLinking(private val wholeCodes: Set<String>) : PhoneLinking {
        val calls = mutableListOf<String>()
        val check = CompletableDeferred<LinkCheck>()
        val handover = CompletableDeferred<String>()

        override fun readLinkCode(text: String): String {
            if (text !in wholeCodes) throw ShyException.Failed("This isn't a link code. Copy it again from your other device.")
            return "Acme"
        }

        override suspend fun beginLink(code: String): LinkCheck {
            synchronized(calls) { calls += "begin $code" }
            return check.await()
        }

        override suspend fun waitForLinkHandover(): String = handover.await()

        override suspend fun waitUntilLinked() = error("the link screen doesn't wait to be added")

        /** What a stop finds. */
        var stopOutcome: StopOutcome = StopOutcome.Stopped

        /** Where a resumed link stands, one answer per ask. */
        val rechecks = ArrayDeque<RestartCheck>()

        override suspend fun cancelLink(): StopOutcome {
            synchronized(calls) { calls += "cancel" }
            return stopOutcome
        }

        override suspend fun resumeLink(): PickedUpLink? = error("the link screen doesn't resume links")

        override suspend fun recheckLink(): RestartCheck = synchronized(rechecks) { rechecks.removeFirst() }

        fun callsSoFar() = synchronized(calls) { calls.toList() }
    }

    private val linking = ScriptedLinking(wholeCodes = setOf("shy-link-1234", "shy-link-5678"))
    private val link = mainThread.viewModel { LinkViewModel(linking) }

    private suspend fun stepWhere(predicate: (LinkStep) -> Boolean): LinkStep = withTimeout(5_000) { link.step.first(predicate) }

    @Test
    fun aCodeIsTakenTheMomentItIsWholeWhileAHalfTypedOneStaysQuiet() = runBlocking {
        link.codeChanged("shy-li")
        assertEquals(LinkStep.EnterCode(), link.step.value)

        link.codeChanged("shy-link-1234")

        stepWhere { it == LinkStep.Connecting() }
        withTimeout(5_000) { while (linking.callsSoFar().isEmpty()) delay(10) }
        assertEquals(listOf("begin shy-link-1234"), linking.callsSoFar())
    }

    @Test
    fun aSubmittedCodeThatIsNotOneSaysWhyInTheCoresWords() {
        link.codeSubmitted("hello there")

        assertEquals(LinkStep.EnterCode(problem = "This isn't a link code. Copy it again from your other device."), link.step.value)
        assertEquals(emptyList<String>(), linking.callsSoFar())
    }

    @Test
    fun aCodeLeadsToTheNumberThenToReading() = runBlocking {
        link.codeSubmitted("shy-link-1234")

        linking.check.complete(LinkCheck.ShowNumber("482917"))
        stepWhere { it == LinkStep.Checking("482917") }
        linking.handover.complete("w1")

        stepWhere { it == LinkStep.Reading("w1") }
        Unit
    }

    @Test
    fun aRefusedLinkEndsAndCanStartAgain() = runBlocking {
        linking.check.completeExceptionally(ShyException.Failed("Your other device stopped the link. Nothing was shared."))

        link.codeSubmitted("shy-link-1234")
        stepWhere { it == LinkStep.Ended("Your other device stopped the link. Nothing was shared.") }
        link.startAgain()

        assertEquals(LinkStep.EnterCode(), link.step.value)
    }

    @Test
    fun whenSomeoneElseUsedTheCodeTheCoresWordsSayWhatToDo() = runBlocking {
        val someoneElse = "Someone else used this code. On your other device, choose \"None of these\". Nothing was shared."
        linking.check.completeExceptionally(ShyException.Failed(someoneElse))

        link.codeSubmitted("shy-link-1234")

        stepWhere { it == LinkStep.Ended(someoneElse) }
        Unit
    }

    @Test
    fun alreadyConfirmedGoesStraightOnToReading() = runBlocking {
        linking.check.complete(LinkCheck.AlreadyConfirmed)
        linking.handover.complete("w1")

        link.codeSubmitted("shy-link-1234")

        stepWhere { it == LinkStep.Reading("w1") }
        Unit
    }

    @Test
    fun leavingPartWayStopsTheLinkThroughTheCore() = runBlocking {
        link.codeSubmitted("shy-link-1234")
        withTimeout(5_000) { while (linking.callsSoFar().isEmpty()) delay(10) }

        link.stop()

        assertEquals(listOf("begin shy-link-1234", "cancel"), linking.callsSoFar())
    }

    @Test
    fun leavingBeforeAnyCodeStopsNothing() = runBlocking {
        link.stop()

        assertEquals(emptyList<String>(), linking.callsSoFar())
    }

    @Test
    fun aSecondCodeWhileOneIsUnderWayIsIgnored() = runBlocking {
        link.codeSubmitted("shy-link-1234")
        stepWhere { it == LinkStep.Connecting() }

        link.codeChanged("shy-link-5678")
        link.codeSubmitted("shy-link-5678")
        linking.check.complete(LinkCheck.ShowNumber("482917"))
        stepWhere { it is LinkStep.Checking }

        assertEquals(listOf("begin shy-link-1234"), linking.callsSoFar())
    }

    @Test
    fun aResumedLinkShowsItsNumberOnceTheCoreHasOneThenReads() = runBlocking {
        synchronized(linking.rechecks) { linking.rechecks += listOf(RestartCheck.NotYet, RestartCheck.ShowNumber("482917")) }

        link.resume()
        assertEquals(LinkStep.Connecting(), link.step.value)

        stepWhere { it == LinkStep.Checking("482917") }
        linking.handover.complete("w1")
        stepWhere { it == LinkStep.Reading("w1") }
        Unit
    }

    @Test
    fun anAnswerThatTakesLongSaysSoWhileTheNumberCanStillCome() = runBlocking {
        val patientLink = mainThread.viewModel { LinkViewModel(linking, takingLongAfterMillis = 50) }
        patientLink.codeSubmitted("shy-link-1234")

        withTimeout(5_000) { patientLink.step.first { it == LinkStep.Connecting(isTakingLong = true) } }
        linking.check.complete(LinkCheck.ShowNumber("482917"))

        withTimeout(5_000) { patientLink.step.first { it == LinkStep.Checking("482917") } }
        Unit
    }

    @Test
    fun aResumedLinkThatCantReachItsWorkspaceSaysSoAtOnce() = runBlocking {
        synchronized(linking.rechecks) { linking.rechecks += listOf(RestartCheck.Unreachable, RestartCheck.ShowNumber("482917")) }

        link.resume()

        stepWhere { it == LinkStep.Connecting(isTakingLong = true) }
        stepWhere { it == LinkStep.Checking("482917") }
        Unit
    }

    @Test
    fun aResumedLinkAlreadyConfirmedWaitsForItsHandover() = runBlocking {
        synchronized(linking.rechecks) { linking.rechecks += RestartCheck.Confirmed }
        linking.handover.complete("w1")

        link.resume()

        stepWhere { it == LinkStep.Reading("w1") }
        Unit
    }

    @Test
    fun aStopThatFindsThePhoneAlreadyJoinedSaysSo() = runBlocking {
        linking.stopOutcome = StopOutcome.AlreadyJoined("w1")
        link.codeSubmitted("shy-link-1234")
        withTimeout(5_000) { while (linking.callsSoFar().isEmpty()) delay(10) }

        assertEquals(StopOutcome.AlreadyJoined("w1"), link.stop())
    }

    @Test
    fun aRebuiltScreenDoesNotPickUpTheLinkAgainAfterStartingAgain() = runBlocking {
        synchronized(linking.rechecks) { linking.rechecks += listOf(RestartCheck.Confirmed, RestartCheck.Confirmed) }
        linking.handover.completeExceptionally(ShyException.Failed("Your other device stopped the link. Nothing was shared."))
        link.resume()
        stepWhere { it is LinkStep.Ended }
        link.startAgain()

        // A turned phone rebuilds the screen, which asks to resume again.
        link.resume()

        assertEquals(LinkStep.EnterCode(), link.step.value)
        assertEquals(1, synchronized(linking.rechecks) { linking.rechecks.size })
    }
}
