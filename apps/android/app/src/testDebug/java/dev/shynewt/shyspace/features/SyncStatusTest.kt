package dev.shynewt.shyspace.features

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.features.sync.SyncStatus
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

private const val REASON = "can't reach the workspace's storage: Connection refused"
private const val LASTING = "New messages may not arrive until this is fixed."

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class SyncStatusTest {
    @get:Rule
    val compose = createComposeRule()

    private var triesAgain = 0

    private val lasting = SyncLine.Problem(REASON, isLasting = true)

    private fun show(line: SyncLine) = compose.setContent {
        ShyTheme { Box(Modifier.width(320.dp)) { SyncStatus(line, onTryAgain = { triesAgain++ }) } }
    }

    private fun tryAgain() = compose.onNode(hasContentDescription("Try again") and hasClickAction())

    @Test
    fun aBlipIsTheQuietLineAndALastingProblemACard() {
        var line by mutableStateOf(SyncLine.Problem(REASON))
        compose.setContent { ShyTheme { Box(Modifier.width(320.dp)) { SyncStatus(line, onTryAgain = {}) } } }
        compose.onNodeWithText("Sync problem").assertExists()
        compose.onNodeWithText(LASTING).assertDoesNotExist()

        line = lasting

        compose.onNodeWithText(LASTING).assertExists()
        compose.onNodeWithText(REASON, substring = true).assertExists()
        compose.onNodeWithText("Sync problem").assertDoesNotExist()
    }

    @Test
    fun aBlipStaysTheLineHoweverLongItShows() {
        compose.mainClock.autoAdvance = false
        show(SyncLine.Problem(REASON))

        compose.mainClock.advanceTimeBy(60 * 60_000)

        compose.onNodeWithText("Sync problem").assertExists()
        compose.onNodeWithText(LASTING).assertDoesNotExist()
    }

    @Test
    fun theCardGoesOnceSyncingWorksAgain() {
        var line by mutableStateOf<SyncLine?>(lasting)
        compose.setContent { ShyTheme { Box(Modifier.width(320.dp)) { line?.let { SyncStatus(it, onTryAgain = {}) } } } }
        compose.onNodeWithText(LASTING).assertExists()

        line = null

        compose.onNodeWithText(LASTING).assertDoesNotExist()
        tryAgain().assertDoesNotExist()
    }

    @Test
    fun tryAgainIsAnIconBesideTheTextThatAsksForAPass() {
        show(lasting)

        tryAgain().assertIsEnabled().performClick()

        assertEquals(1, triesAgain)
        compose.onNode(hasText("Try again")).assertDoesNotExist()
    }

    @Test
    fun whileTryingAgainASpinnerTakesTheIconsPlaceAndTheButtonWaits() {
        show(lasting.copy(isTryingAgain = true))

        compose.onNode(hasContentDescription("Trying…") and hasClickAction()).assertIsNotEnabled().performClick()

        compose.onNode(SemanticsMatcher.expectValue(SemanticsProperties.ProgressBarRangeInfo, ProgressBarRangeInfo.Indeterminate), useUnmergedTree = true)
            .assertExists()
        tryAgain().assertDoesNotExist()
        assertEquals(0, triesAgain)
    }

    @Test
    fun talkBackReadsTheCardAsOneItemPolitelyAndItsButtonByName() {
        show(lasting)

        compose.onNodeWithText(LASTING)
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.Text, listOf(AnnotatedString(LASTING), AnnotatedString(REASON))))
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite))
        tryAgain().assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))
    }

    @Test
    fun theCardCutsALongReasonAsTheLineDoes() {
        val long = "$REASON (os error 111), after asking at http://localhost:9000/shyspace/0123456789abcdef/heads/ " +
            "for the third time in a row, with nothing heard back from the bucket"
        show(SyncLine.Problem(long, isLasting = true))

        compose.onNodeWithText(LASTING)
            .assert(SemanticsMatcher("offers to show more") { it.config.getOrNull(SemanticsActions.OnClick)?.label == "Show more" })
    }
}
