package dev.shynewt.shyspace.features

import android.content.pm.PackageManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.requestFocus
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import dev.shynewt.shyspace.features.onboarding.LinkScreen
import dev.shynewt.shyspace.features.onboarding.LinkStep
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

/** The link screen on a phone with a hardware keyboard. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class LinkKeyboardTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private var screen: ActivityScenario<ComponentActivity>? = null

    @After
    fun closeTheScreen() {
        screen?.close()
        InstrumentationRegistry.getInstrumentation().setInTouchMode(true)
    }

    private var step by mutableStateOf<LinkStep>(LinkStep.EnterCode())

    /** What the screen asked for, in order. */
    private val asked = mutableListOf<String>()

    /** A phone with no camera opens on typing the code. */
    private fun showLink() {
        shadowOf(RuntimeEnvironment.getApplication().packageManager).setSystemFeature(PackageManager.FEATURE_CAMERA, false)
        // Keys take a phone out of touch mode, where Android gives focus back to the first thing on
        // screen when the focused one goes. A window keeps the mode it opened in, so this comes first.
        InstrumentationRegistry.getInstrumentation().setInTouchMode(false)
        screen = ActivityScenario.launch(ComponentActivity::class.java).onActivity { activity ->
            activity.setContent {
                ShyTheme(isDark = false) {
                    LinkScreen(
                        step = step,
                        isLinkCode = { false },
                        onCodeChange = {},
                        onCodeSubmitted = { asked += "code $it" },
                        onStartAgain = { asked += "again" },
                        onBack = { asked += "back" },
                    )
                }
            }
        }
        compose.waitForIdle()
    }

    /** Types a whole code into the field, which the screen then gives up for the wait, as when the code is taken. */
    private fun typeAWholeCode() {
        compose.onNodeWithText("Or type it here").requestFocus()
        compose.onNodeWithText("Or type it here").performTextInput("shy-link-1234")
        step = LinkStep.Connecting()
        compose.waitForIdle()
    }

    private fun press(key: Key) {
        compose.onRoot().performKeyInput { pressKey(key) }
        compose.waitForIdle()
    }

    @Test
    fun theEnterAfterATypedCodeDoesNotCancelTheLink() {
        showLink()
        typeAWholeCode()

        press(Key.Enter)

        assertEquals(emptyList<String>(), asked)
    }

    @Test
    fun cancellingFromTheKeyboardStaysADeliberateStepToBack() {
        showLink()
        typeAWholeCode()

        press(Key.Tab)
        press(Key.Enter)

        assertEquals(listOf("back"), asked)
    }

    @Test
    fun backStillCancelsOnATap() {
        showLink()
        typeAWholeCode()

        compose.onNodeWithContentDescription("Back").performClick()

        assertEquals(listOf("back"), asked)
    }
}
