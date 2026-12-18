package dev.shynewt.shyspace.ui

import android.view.MotionEvent
import androidx.activity.ComponentDialog
import androidx.compose.material3.Text
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isFocused
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog

private const val TITLE = "Delete Acme from this phone?"
private const val BODY = "Only this phone's copy is deleted."
private const val CONFIRM = "Delete from this phone"
private const val OTHER = "Also remove the devices it linked"
private const val CANCEL = "Cancel"

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ConfirmDialogTest {
    @get:Rule
    val compose = createComposeRule()

    private val chosen = mutableListOf<String>()

    private fun show(tone: ConfirmTone = ConfirmTone.DANGER, other: OtherChoice? = null) = compose.setContent {
        ShyTheme(isDark = false) {
            ConfirmDialog(
                title = TITLE,
                confirmLabel = CONFIRM,
                onConfirm = { chosen += "confirm" },
                cancelLabel = CANCEL,
                onCancel = { chosen += "cancel" },
                tone = tone,
                other = other,
            ) { Text(BODY) }
        }
    }

    private fun inDialog(text: String) = hasText(text) and hasAnyAncestor(isDialog())

    private fun button(label: String) = compose.onNode(inDialog(label) and hasClickAction())

    @Test
    fun itSaysItsTitleAsAHeadingThenItsBody() {
        show()

        compose.onNode(inDialog(TITLE)).assert(isHeading())
        compose.onNode(inDialog(BODY)).assertExists()
    }

    @Test
    fun eachChoiceIsAFullButtonStackedWithTheConfirmOneFirstAndTheWayOutLast() {
        show(other = OtherChoice(OTHER) { chosen += "other" })

        val tops = listOf(CONFIRM, OTHER, CANCEL).map { label ->
            button(label)
                .assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))
                .assertHeightIsAtLeast(48.dp)
                .getUnclippedBoundsInRoot().top
        }
        assertEquals(tops.sorted(), tops)
        listOf(CONFIRM, OTHER, CANCEL).forEach { button(it).performClick() }

        assertEquals(listOf("confirm", "other", "cancel"), chosen)
    }

    @Test
    fun backChoosesTheWayOut() {
        show()

        compose.runOnIdle { (ShadowDialog.getLatestDialog() as ComponentDialog).onBackPressedDispatcher.onBackPressed() }

        compose.runOnIdle { assertEquals(listOf("cancel"), chosen) }
    }

    @Test
    fun aTapBesideThePanelChoosesTheWayOut() {
        show()

        compose.runOnIdle {
            val dialog = ShadowDialog.getLatestDialog()
            val besideThePanel = 2f to dialog.window!!.decorView.height / 2f
            for (action in listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
                val event = MotionEvent.obtain(0L, 0L, action, besideThePanel.first, besideThePanel.second, 0)
                dialog.dispatchTouchEvent(event)
                event.recycle()
            }
        }

        compose.runOnIdle { assertEquals(listOf("cancel"), chosen) }
    }

    @Test
    fun nothingHoldsFocusWhenItOpensSoNoKeyConfirmsByAccident() {
        show()

        compose.onAllNodes(isFocused()).assertCountEquals(0)
    }

    @Test
    fun dangerFillsTheConfirmButtonRed() {
        show(ConfirmTone.DANGER)

        val fill = fillOf(CONFIRM)
        assertTrue("$fill", fill.red - maxOf(fill.green, fill.blue) > 0.3f)
    }

    @Test
    fun plainFillsTheConfirmButtonWithTheAccentNotRed() {
        show(ConfirmTone.PLAIN)

        val fill = fillOf(CONFIRM)
        assertTrue("$fill", fill.blue > fill.red && fill.red - fill.green < 0.3f)
    }

    private fun fillOf(label: String) = button(label).captureToImage().toPixelMap().let { image -> image[4, image.height / 2] }
}
