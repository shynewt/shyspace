package dev.shynewt.shyspace.features

import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.v2.createComposeRule
import dev.shynewt.shyspace.features.onboarding.LinkCheck
import dev.shynewt.shyspace.features.onboarding.LinkKeeper
import dev.shynewt.shyspace.features.onboarding.PhoneLinking
import dev.shynewt.shyspace.features.onboarding.PickUpInterruptedLink
import dev.shynewt.shyspace.features.onboarding.PickedUpLink
import dev.shynewt.shyspace.features.onboarding.RestartCheck
import dev.shynewt.shyspace.features.onboarding.StopOutcome
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** Picking up a link that was going on when the app last stopped, as the screens come and go. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class InterruptedLinkTest {
    @get:Rule
    val compose = createComposeRule()

    /** The core's linking with a link waiting for its hand-over; counts how often it was picked up. */
    private class LinkWaitingForHandover : PhoneLinking {
        @Volatile var resumes = 0

        override suspend fun resumeLink(): PickedUpLink {
            resumes++
            return PickedUpLink.Waiting
        }

        override fun readLinkCode(text: String): String = error("not part of resuming")

        override suspend fun beginLink(code: String): LinkCheck = error("not part of resuming")

        override suspend fun waitForLinkHandover(): String = error("not part of resuming")

        override suspend fun waitUntilLinked() = error("not part of resuming")

        override suspend fun cancelLink(): StopOutcome = error("not part of resuming")

        override suspend fun recheckLink(): RestartCheck = error("not part of resuming")
    }

    private val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val restoration = StateRestorationTester(compose)
    @Volatile private var linkScreensOpened = 0

    @After
    fun endTheApp() = appScope.cancel()

    private fun show(keeper: () -> LinkKeeper) = restoration.setContent {
        PickUpInterruptedLink(isReady = true, linkKeeper = keeper(), onWaitingForHandover = { linkScreensOpened++ }, onReading = {})
    }

    @Test
    fun aLinkIsPickedUpAgainWhenAndroidEndedTheAppAndBringsBackItsScreens() {
        val beforeTheEnd = LinkWaitingForHandover()
        var keeper = LinkKeeper(beforeTheEnd, appScope)
        show { keeper }
        compose.waitUntil(5_000) { linkScreensOpened == 1 }

        // Android ended the app in the background: it starts anew, with a new keeper, and the
        // screens come back from their saved state.
        val afterRestart = LinkWaitingForHandover()
        keeper = LinkKeeper(afterRestart, appScope)
        restoration.emulateSavedInstanceStateRestore()

        compose.waitUntil(5_000) { linkScreensOpened == 2 }
        assertEquals(1, afterRestart.resumes)
    }

    @Test
    fun screensRebuiltWhileTheAppRunsDoNotPickTheLinkUpAgain() {
        val linking = LinkWaitingForHandover()
        val keeper = LinkKeeper(linking, appScope)
        show { keeper }
        compose.waitUntil(5_000) { linkScreensOpened == 1 }

        restoration.emulateSavedInstanceStateRestore()
        compose.waitForIdle()

        assertEquals(1, linking.resumes)
        assertEquals(1, linkScreensOpened)
    }
}
