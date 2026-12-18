package dev.shynewt.shyspace.ui

import android.view.MotionEvent
import androidx.activity.ComponentDialog
import androidx.compose.ui.test.junit4.ComposeTestRule
import org.robolectric.shadows.ShadowDialog

/** Presses Back on the dialog on top, as the system's Back does. */
fun ComposeTestRule.pressBackOnDialog() = runOnIdle {
    (ShadowDialog.getLatestDialog() as ComponentDialog).onBackPressedDispatcher.onBackPressed()
}

/** Taps the window of the dialog on top at its left edge, halfway down: beside a panel kept from the sides. */
fun ComposeTestRule.tapBesideDialog() = runOnIdle {
    val dialog = ShadowDialog.getLatestDialog()
    val y = dialog.window!!.decorView.height / 2f
    for (action in listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
        val event = MotionEvent.obtain(0L, 0L, action, 2f, y, 0)
        dialog.dispatchTouchEvent(event)
        event.recycle()
    }
}
