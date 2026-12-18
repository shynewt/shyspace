package dev.shynewt.shyspace.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTouchHeightIsEqualTo
import androidx.compose.ui.test.assertTouchWidthIsEqualTo
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import dev.shynewt.shyspace.ui.theme.ShyMotion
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

private const val MESSAGE = "New messages may not arrive until this is fixed."
private const val DETAIL = "can't reach the workspace's storage: Connection refused"
private const val LONG_DETAIL = "$DETAIL (os error 111), after asking at http://localhost:9000/shyspace/0123456789abcdef/heads/ " +
    "for the third time in a row, with nothing heard back from the bucket"

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class NoticeCardTest {
    @get:Rule
    val compose = createComposeRule()

    private fun show(
        tone: NoticeTone = NoticeTone.WARNING,
        detail: String? = DETAIL,
        iconAction: (@Composable () -> Unit)? = null,
        actions: (@Composable RowScope.() -> Unit)? = null,
    ) = compose.setContent {
        ShyTheme(isDark = false) {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale)) {
                Box(Modifier.width(320.dp).background(LocalShyColors.current.palette.bg)) {
                    NoticeCard(MESSAGE, tone, Modifier.testTag("card"), detail = detail, iconAction = iconAction, actions = actions)
                }
            }
        }
    }

    private var fontScale by mutableStateOf(1f)

    private var tryAgainTaps = 0

    private val tryAgain: @Composable () -> Unit = {
        NoticeIconAction("Try again", painterResource(R.drawable.ic_refresh), onClick = { tryAgainTaps++ })
    }

    private val announcedPolitely = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)

    @Test
    fun talkBackReadsTheMessageAndItsDetailAsOneItemPolitely() {
        show(actions = { NoticeAction("Try again", onClick = {}) })

        compose.onNodeWithText(MESSAGE)
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.Text, listOf(AnnotatedString(MESSAGE), AnnotatedString(DETAIL))))
            .assert(announcedPolitely)
    }

    @Test
    fun eachActionIsAButtonOfItsOwnThatTakesATap() {
        val tapped = mutableListOf<String>()
        show(
            actions = {
                NoticeAction("Not now", onClick = { tapped += "not now" })
                NoticeAction("Get ntfy", onClick = { tapped += "get" })
            },
        )

        for (label in listOf("Not now", "Get ntfy")) {
            compose.onNode(hasText(label) and hasClickAction())
                .assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))
                .assertHeightIsAtLeast(48.dp)
                .performClick()
        }

        assertEquals(listOf("not now", "get"), tapped)
        compose.onNodeWithText(MESSAGE).assert(SemanticsMatcher.expectValue(SemanticsProperties.Text, listOf(AnnotatedString(MESSAGE), AnnotatedString(DETAIL))))
    }

    @Test
    fun aDisabledActionTakesNoTap() {
        var tapped = 0
        show(actions = { NoticeAction("Trying…", onClick = { tapped++ }, enabled = false) })

        compose.onNodeWithText("Trying…").assertIsNotEnabled().performClick()

        assertEquals(0, tapped)
    }

    @Test
    fun aDestructiveActionIsInTheDangerColourAndAPlainOneIsNot() {
        show(
            tone = NoticeTone.INFO,
            actions = {
                NoticeAction("Keep reading", onClick = {})
                NoticeAction("Delete from this phone", onClick = {}, isDestructive = true)
            },
        )

        assertTrue(hasRedPixels("Delete from this phone"))
        assertFalse(hasRedPixels("Keep reading"))
    }

    private fun hasRedPixels(label: String): Boolean {
        val image = compose.onNode(hasText(label) and hasClickAction()).captureToImage().toPixelMap()
        return (0 until image.width).any { x ->
            (0 until image.height).any { y ->
                val pixel = image[x, y]
                pixel.red - maxOf(pixel.green, pixel.blue) > 0.25f
            }
        }
    }

    @Test
    fun anIconActionIsARoundButtonNamedByItsLabelAtTheEndCentredOnTheText() {
        show(iconAction = tryAgain)

        val button = compose.onNode(hasContentDescription("Try again") and hasClickAction())
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))
            .assertTouchHeightIsEqualTo(48.dp)
            .assertTouchWidthIsEqualTo(48.dp)
            .assertIsEnabled()
        val buttonBounds = button.getBoundsInRoot()
        val textBounds = compose.onNodeWithText(MESSAGE).getBoundsInRoot()
        val cardBounds = compose.onNodeWithTag("card").getBoundsInRoot()
        assertEquals((textBounds.top + textBounds.bottom).value / 2, (buttonBounds.top + buttonBounds.bottom).value / 2, 0.5f)
        assertTrue("$textBounds then $buttonBounds", buttonBounds.left >= textBounds.right)
        val touchRight = with(compose.density) { button.fetchSemanticsNode().touchBoundsInRoot.right.toDp() }
        assertEquals(cardBounds.right.value - 4f, touchRight.value, 0.5f)

        button.performClick()

        assertEquals(1, tryAgainTaps)
    }

    @Test
    fun anIconActionAddsNothingToTheCardsHeight() {
        var hasIconAction by mutableStateOf(false)
        compose.setContent {
            ShyTheme(isDark = false) {
                Box(Modifier.width(320.dp)) {
                    // One line each, so the text is shorter than the button and stays on its lines beside it.
                    NoticeCard("Sync stopped.", NoticeTone.WARNING, Modifier.testTag("card"), detail = "Connection refused", iconAction = tryAgain.takeIf { hasIconAction })
                }
            }
        }
        val withoutIt = compose.onNodeWithTag("card").getBoundsInRoot()

        hasIconAction = true
        compose.onNode(hasContentDescription("Try again")).assertExists()

        val withIt = compose.onNodeWithTag("card").getBoundsInRoot()
        assertEquals((withoutIt.bottom - withoutIt.top).value, (withIt.bottom - withIt.top).value, 0.5f)
    }

    @Test
    fun aLongPressOnAnIconActionShowsItsLabelAndDoesntTapIt() {
        show(iconAction = tryAgain)
        compose.onNode(hasText("Try again")).assertDoesNotExist()

        compose.onNode(hasContentDescription("Try again") and hasClickAction()).performTouchInput { longClick() }

        compose.onNode(hasText("Try again")).assertExists()
        assertEquals(0, tryAgainTaps)
    }

    @Test
    fun aWorkingIconActionShowsASpinnerInsteadOfItsIconAndWaits() {
        show(iconAction = { NoticeIconAction("Trying…", painterResource(R.drawable.ic_refresh), onClick = { tryAgainTaps++ }, isWorking = true) })

        compose.onNode(hasContentDescription("Trying…") and hasClickAction()).assertIsNotEnabled().performClick()

        compose.onNode(SemanticsMatcher.expectValue(SemanticsProperties.ProgressBarRangeInfo, ProgressBarRangeInfo.Indeterminate), useUnmergedTree = true)
            .assertExists()
        assertEquals(0, tryAgainTaps)
    }

    @Test
    fun talkBackReadsTheTextAsOnePoliteItemThenTheIconActionByName() {
        show(iconAction = tryAgain)

        val read = compose.onAllNodes(SemanticsMatcher("is read") { node ->
            SemanticsProperties.Text in node.config || SemanticsProperties.ContentDescription in node.config
        }).fetchSemanticsNodes()

        assertEquals(2, read.size)
        assertEquals(listOf(AnnotatedString(MESSAGE), AnnotatedString(DETAIL)), read[0].config[SemanticsProperties.Text])
        assertEquals(LiveRegionMode.Polite, read[0].config[SemanticsProperties.LiveRegion])
        assertEquals(listOf("Try again"), read[1].config[SemanticsProperties.ContentDescription])
        assertEquals(Role.Button, read[1].config[SemanticsProperties.Role])
    }

    @Test
    fun theGapUnderATextActionsLabelMatchesTheTopPaddingAtAnyFontSize() {
        show(tone = NoticeTone.INFO, detail = null, actions = { NoticeAction("Get them sooner", onClick = {}) })
        for (scale in listOf(1f, 2f)) {
            fontScale = scale
            val card = compose.onNodeWithTag("card").getBoundsInRoot()
            val message = compose.onNodeWithText(MESSAGE, useUnmergedTree = true).getBoundsInRoot()
            val label = compose.onNodeWithText("Get them sooner", useUnmergedTree = true).getBoundsInRoot()

            assertEquals("font scale $scale", (message.top - card.top).value, (card.bottom - label.bottom).value, 0.5f)
        }
    }

    @Test
    fun aLongDetailIsCutUntilShownInFull() {
        show(detail = LONG_DETAIL)
        val offers = { label: String -> SemanticsMatcher("offers $label") { it.config.getOrNull(SemanticsActions.OnClick)?.label == label } }

        compose.onNodeWithText(MESSAGE).assert(offers("Show more")).performClick()

        compose.onNodeWithText(MESSAGE).assert(offers("Show less"))
    }

    @Test
    fun aShortDetailOffersNothingToShow() {
        show()

        compose.onNodeWithText(MESSAGE).assert(SemanticsMatcher.keyNotDefined(SemanticsActions.OnClick))
    }

    @Test
    fun itFadesInWhereItAppearsAndNotAgainWhenItsActionChanges() {
        compose.mainClock.autoAdvance = false
        var label by mutableStateOf("Try again")
        compose.setContent {
            ShyTheme(isDark = false) {
                Box(Modifier.width(320.dp).background(LocalShyColors.current.palette.bg)) {
                    NoticeCard(MESSAGE, NoticeTone.WARNING, Modifier.testTag("card"), actions = { NoticeAction(label, onClick = {}) })
                }
            }
        }
        val amber = {
            val image = compose.onNodeWithTag("card").captureToImage().toPixelMap()
            val fill = image[image.width / 2, 2]
            fill.green - fill.blue
        }

        compose.mainClock.advanceTimeByFrame()
        val appearing = amber()
        compose.mainClock.advanceTimeBy(ShyMotion.baseMillis.toLong())
        val shown = amber()
        label = "Trying…"
        compose.mainClock.advanceTimeByFrame()

        assertTrue("appearing $appearing, shown $shown", appearing < shown / 2)
        assertEquals(shown, amber(), 0.01f)
    }

    @Test
    fun aWarningIsTintedWarmAndNeverRedAndInfoStaysNeutralInEitherTheme() {
        var tone by mutableStateOf(NoticeTone.WARNING)
        var isDark by mutableStateOf(false)
        compose.setContent {
            ShyTheme(isDark = isDark) {
                Box(Modifier.width(320.dp).background(LocalShyColors.current.palette.bg)) {
                    NoticeCard(MESSAGE, tone, Modifier.testTag("card"))
                }
            }
        }

        for (dark in listOf(false, true)) {
            for (shown in NoticeTone.entries) {
                tone = shown
                isDark = dark
                val image = compose.onNodeWithTag("card").captureToImage().toPixelMap()
                val fill = image[image.width / 2, 2]
                val warmth = fill.red - fill.blue
                // Amber leans to yellow, green well above blue; a red tint keeps them level.
                val yellowness = fill.green - fill.blue
                when (shown) {
                    NoticeTone.WARNING -> assertTrue("$shown, isDark = $dark: $fill", warmth > 0.04f && yellowness > 0.03f)
                    NoticeTone.INFO -> assertTrue("$shown, isDark = $dark: $fill", warmth < 0.04f)
                }
            }
        }
    }
}
