package dev.shynewt.shyspace.features

import androidx.compose.ui.test.assert
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.LiveRegionMode
import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performTextInput
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import androidx.compose.ui.platform.PlatformTextInputMethodRequest
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.text.AnnotatedString
import dev.shynewt.shyspace.features.onboarding.withoutLearning
import dev.shynewt.shyspace.features.onboarding.LinkScreen
import dev.shynewt.shyspace.features.onboarding.LinkStep
import dev.shynewt.shyspace.features.onboarding.WelcomeScreen
import dev.shynewt.shyspace.ui.theme.ShyTheme
import androidx.compose.material3.Text
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import android.content.pm.PackageManager
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class OnboardingScreensTest {
    @get:Rule
    val compose = createComposeRule()

    /** What the screen asked for, in order. */
    private val asked = mutableListOf<String>()

    @Test
    fun withLinkingTheWelcomeOffersIt() {
        compose.setContent {
            ShyTheme(isDark = true) { WelcomeScreen(onLinkThisPhone = { asked += "link" }, developerTools = null, createError = null) }
        }

        compose.onNodeWithText("I already use shyspace").performClick()

        assertEquals(listOf("link"), asked)
        compose.onNodeWithText("For developers").assertDoesNotExist()
    }

    @Test
    fun beforeLinkingTheWelcomeSaysThereIsNothingYetAndHidesTheToolsUntilAsked() {
        compose.setContent {
            ShyTheme(isDark = true) {
                WelcomeScreen(onLinkThisPhone = null, developerTools = { Text("Create a test workspace") }, createError = null)
            }
        }

        compose.onNodeWithText("No workspaces on this phone yet.").assertExists()
        compose.onNodeWithText("I already use shyspace").assertDoesNotExist()
        compose.onNodeWithText("Create a test workspace").assertDoesNotExist()
        compose.onNodeWithText("For developers").performClick()
        compose.onNodeWithText("Create a test workspace").assertExists()
    }

    private var step by mutableStateOf<LinkStep>(LinkStep.EnterCode())

    /** Every text the code field held, in order. */
    private val changes = mutableListOf<String>()

    /** A phone with no camera opens on pasting, which these tests are about. */
    private fun showLink() {
        shadowOf(RuntimeEnvironment.getApplication().packageManager).setSystemFeature(PackageManager.FEATURE_CAMERA, false)
        compose.setContent {
            ShyTheme(isDark = false) {
                LinkScreen(
                    step = step,
                    isLinkCode = { false },
                    onCodeChange = { changes += it },
                    onCodeSubmitted = { asked += "code $it" },
                    onStartAgain = { asked += "again" },
                    onBack = {},
                )
            }
        }
    }

    @Test
    fun everyChangeToTheFieldIsPassedOnForTheCoreToRead() {
        showLink()

        compose.onNodeWithText("Or type it here").performTextInput("a")
        compose.onNodeWithText("Or type it here").performTextInput("b")
        compose.waitForIdle()

        assertEquals(listOf("a", "ab"), changes.filter { it.isNotEmpty() })
        assertEquals(emptyList<String>(), asked)
    }

    @Test
    fun aCodeTypedByHandIsHandedInOnDone() {
        showLink()

        compose.onNodeWithText("Or type it here").performTextInput("ab")
        compose.onNodeWithText("Or type it here").performImeAction()

        assertEquals(listOf("code ab"), asked)
    }

    @Test
    fun pasteHandsInTheClipboardAsItIs() {
        RuntimeEnvironment.getApplication().getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("code", "  shy-link-5678 \n"))
        showLink()

        compose.onNodeWithText("Paste the code").performClick()
        compose.waitForIdle()

        assertEquals(listOf("code   shy-link-5678 \n"), asked)
    }

    @Test
    fun aHalfTypedCodeIsNotKeptInSavedState() {
        shadowOf(RuntimeEnvironment.getApplication().packageManager).setSystemFeature(PackageManager.FEATURE_CAMERA, false)
        val restoration = StateRestorationTester(compose)
        restoration.setContent {
            ShyTheme(isDark = false) {
                LinkScreen(step = step, isLinkCode = { false }, onCodeChange = {}, onCodeSubmitted = {}, onStartAgain = {}, onBack = {})
            }
        }
        compose.onNodeWithText("Or type it here").performTextInput("shy-li")

        restoration.emulateSavedInstanceStateRestore()

        compose.onNodeWithText("Or type it here").assert(SemanticsMatcher.expectValue(SemanticsProperties.EditableText, AnnotatedString("")))
    }

    @Test
    fun theKeyboardIsAskedNotToLearnTheCodeAndKeepsTheRest() {
        val field = View(RuntimeEnvironment.getApplication())
        val attributes = EditorInfo().apply { imeOptions = EditorInfo.IME_ACTION_DONE }
        val request = PlatformTextInputMethodRequest { BaseInputConnection(field, false) }

        withoutLearning(request).createInputConnection(attributes)

        assertEquals(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING, attributes.imeOptions and EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING)
        assertEquals(EditorInfo.IME_ACTION_DONE, attributes.imeOptions and EditorInfo.IME_MASK_ACTION)
    }

    @Test
    fun aProblemWithTheCodeIsShownInTheCoresWords() {
        step = LinkStep.EnterCode(problem = "This code has run out. Show a new one on your other device.")
        showLink()

        compose.onNodeWithText("This code has run out. Show a new one on your other device.").assert(isAnnounced)
    }

    @Test
    fun whileConnectingItSaysSoAndNothingMore() {
        step = LinkStep.Connecting()
        showLink()

        compose.onNodeWithText("Connecting to your computer").assert(isAnnounced)
        compose.onNodeWithText("This takes a few seconds.").assertExists()
        compose.onNodeWithText("Taking a while", substring = true).assertDoesNotExist()
        compose.onNodeWithText("Or type it here").assertDoesNotExist()
    }

    @Test
    fun aConnectionTakingLongSaysWhatToCheckAndKeepsTrying() {
        step = LinkStep.Connecting(isTakingLong = true)
        showLink()

        compose.onNodeWithText(
            "Taking a while. Check that this phone is online and Link a device is still open on your computer. Still trying…",
        ).assert(isAnnounced)
        compose.onNodeWithText("This takes a few seconds.").assertDoesNotExist()
    }

    @Test
    fun theCheckCodeIsLargeAndReadInTwoGroups() {
        step = LinkStep.Checking("482 917")
        showLink()

        compose.onNodeWithContentDescription("482, 917").assert(isAnnounced)
        compose.onNodeWithText("On your computer, tap this number").assert(isAnnounced)
        compose.onNodeWithText("Waiting for your computer…").assertExists()
        compose.onNodeWithText("Or type it here").assertDoesNotExist()
    }

    @Test
    fun anEndedLinkSaysWhyAndCanStartAgain() {
        step = LinkStep.Ended("Your other device stopped the link. Nothing was shared.")
        showLink()

        compose.onNodeWithText("Your other device stopped the link. Nothing was shared.").assert(isAnnounced)
        compose.onNodeWithText("Start again").performClick()

        assertEquals(listOf("again"), asked)
    }

    private val isAnnounced = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)
}
