package dev.shynewt.shyspace.features

import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.performClick
import dev.shynewt.shyspace.features.home.RemovalNotice
import dev.shynewt.shyspace.ui.pressBackOnDialog
import dev.shynewt.shyspace.ui.tapBesideDialog
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.shy_core.RemovalNote

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class RemovalNoticeTest {
    @get:Rule
    val compose = createComposeRule()

    private var dismissals = 0

    private fun show(isOnlyThisDevice: Boolean) = compose.setContent {
        ShyTheme(isDark = false) {
            RemovalNotice(RemovalNote("w1", "Acme", isOnlyThisDevice), onDismiss = { dismissals++ })
        }
    }

    private fun inDialog(text: String) = compose.onNode(hasText(text) and hasAnyAncestor(isDialog()))

    @Test
    fun aRemovedPersonIsToldTheWorkspaceIsGoneFromThisPhone() {
        show(isOnlyThisDevice = false)

        inDialog("You were removed from Acme").assertIsDisplayed().assert(isHeading())
        inDialog("shyspace deleted the workspace from this phone.").assertIsDisplayed()
        inDialog("OK").performClick()

        assertEquals(1, dismissals)
    }

    @Test
    fun aRemovedPhonesPersonIsToldTheirOtherDevicesStillHaveIt() {
        show(isOnlyThisDevice = true)

        inDialog("This phone was removed from Acme").assertIsDisplayed()
        inDialog("shyspace deleted the workspace from this phone. Your other devices still have it.").assertIsDisplayed()
    }

    @Test
    fun backDismissesItButATapBesideItDoesnt() {
        show(isOnlyThisDevice = false)

        compose.tapBesideDialog()
        compose.runOnIdle { assertEquals(0, dismissals) }
        compose.pressBackOnDialog()

        compose.runOnIdle { assertEquals(1, dismissals) }
    }
}
