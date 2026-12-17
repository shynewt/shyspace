package dev.shynewt.shyspace.features

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.InputModeManager
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertHasNoClickAction
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.requestFocus
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.features.sync.SyncStatusLine
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

private const val LONG_REASON =
    "Generic S3 error: Error performing GET http://localhost:9000/shyspace/0123456789abcdef/heads/ in 2.1s, " +
        "after 10 retries, max_retries: 10, retry_timeout: 180s - HTTP error: error sending request: " +
        "client error (Connect): tcp connect error: Connection refused (os error 111)"

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class SyncStatusLineTest {
    @get:Rule
    val compose = createComposeRule()

    private lateinit var inputMode: InputModeManager

    private fun show(line: SyncLine) = compose.setContent {
        inputMode = LocalInputModeManager.current
        ShyTheme { Box(Modifier.width(320.dp)) { SyncStatusLine(line) } }
    }

    private fun line() = compose.onNodeWithText("Sync problem")

    private fun reasonLayout(reason: String = LONG_REASON): TextLayoutResult {
        val layouts = mutableListOf<TextLayoutResult>()
        compose.onNodeWithText(reason, useUnmergedTree = true)
            .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        return layouts.single()
    }

    @Test
    fun aLongReasonShowsTwoLinesAndATapShowsAllOfIt() {
        show(SyncLine.Problem(LONG_REASON))
        assertEquals(2, reasonLayout().lineCount)
        assertTrue(reasonLayout().hasVisualOverflow)

        line().performClick()
        assertTrue(reasonLayout().lineCount > 2)
        assertFalse(reasonLayout().hasVisualOverflow)

        line().performClick()
        assertEquals(2, reasonLayout().lineCount)
    }

    @Test
    fun talkBackReadsTheWholeReasonAndOffersToShowIt() {
        show(SyncLine.Problem(LONG_REASON))

        line()
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.Text, listOf(AnnotatedString("Sync problem"), AnnotatedString(LONG_REASON))))
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))
            .assert(SemanticsMatcher("offers to show more") { it.config.getOrNull(SemanticsActions.OnClick)?.label == "Show more" })
        line().performClick()
        line().assert(SemanticsMatcher("offers to show less") { it.config.getOrNull(SemanticsActions.OnClick)?.label == "Show less" })
    }

    @OptIn(ExperimentalComposeUiApi::class, ExperimentalTestApi::class)
    @Test
    fun withAKeyboardTheLineTakesFocusAndEnterShowsAllOfIt() {
        show(SyncLine.Problem(LONG_REASON))
        compose.runOnIdle { inputMode.requestInputMode(InputMode.Keyboard) }

        line().requestFocus().assertIsFocused().performKeyInput { pressKey(Key.Enter) }

        assertFalse(reasonLayout().hasVisualOverflow)
    }

    @Test
    fun aNewReasonStartsShortAgain() {
        var shown by mutableStateOf<SyncLine>(SyncLine.Problem(LONG_REASON))
        compose.setContent {
            ShyTheme { Box(Modifier.width(320.dp)) { SyncStatusLine(shown) } }
        }
        line().performClick()

        shown = SyncLine.Problem("$LONG_REASON, again")

        assertTrue(reasonLayout("$LONG_REASON, again").hasVisualOverflow)
    }

    @Test
    fun theWarningThatSomeoneSignedAsThisDeviceShowsInFull() {
        val detail = "Someone signed a change as this device that it never made. Messages you sent may not have arrived: " +
            "check, and send again any that are missing. Membership and key changes are still safe."
        show(SyncLine.SignedAsThisDevice)

        assertTrue(reasonLayout(detail).lineCount > 2)
        assertFalse(reasonLayout(detail).hasVisualOverflow)
        compose.onNodeWithText("Someone signed as this device").assertHasNoClickAction()
    }

    @Test
    fun aShortReasonHasNothingMoreToShow() {
        show(SyncLine.Problem("can't reach the workspace's storage: Connection refused"))

        line().assertHasNoClickAction()
    }
}
