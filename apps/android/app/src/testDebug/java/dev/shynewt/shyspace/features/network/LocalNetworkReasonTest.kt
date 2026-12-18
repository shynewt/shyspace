package dev.shynewt.shyspace.features.network

import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isFocused
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.shynewt.shyspace.ui.pressBackOnDialog
import dev.shynewt.shyspace.ui.tapBesideDialog
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class LocalNetworkReasonTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun theReasonNamesWhatAndroidWillAskForAndLetsYouDecline() {
        val answers = mutableListOf<String>()
        compose.setContent {
            ShyTheme(isDark = false) {
                LocalNetworkReason(onContinue = { answers += "continue" }, onDismiss = { answers += "not now" })
            }
        }

        compose.onNodeWithText("Nearby devices", substring = true).assertExists()
        compose.onNodeWithText("Not now").performClick()
        compose.onNodeWithText("Continue").performClick()

        assertEquals(listOf("not now", "continue"), answers)
    }

    @Test
    fun theReasonIsADialogThatBackAndATapBesideItDecline() {
        val answers = mutableListOf<String>()
        compose.setContent {
            ShyTheme(isDark = false) {
                LocalNetworkReason(onContinue = { answers += "continue" }, onDismiss = { answers += "not now" })
            }
        }

        compose.onNode(hasText("Reach your network?") and hasAnyAncestor(isDialog())).assert(isHeading())
        compose.onAllNodes(isFocused()).assertCountEquals(0)
        compose.pressBackOnDialog()
        compose.tapBesideDialog()

        compose.runOnIdle { assertEquals(listOf("not now", "not now"), answers) }
    }

    @Test
    fun theRefusalOpensSettingsOrClosesOnBackAndATapBesideIt() {
        val answers = mutableListOf<String>()
        compose.setContent {
            ShyTheme(isDark = false) {
                LocalNetworkRefused(onOpenSettings = { answers += "settings" }, onDismiss = { answers += "close" })
            }
        }

        compose.onNode(hasText("Can't reach your network") and hasAnyAncestor(isDialog())).assert(isHeading())
        compose.onNodeWithText("Nearby devices", substring = true).assertExists()
        compose.onAllNodes(isFocused()).assertCountEquals(0)
        compose.pressBackOnDialog()
        compose.tapBesideDialog()
        compose.onNodeWithText("Close").performClick()
        compose.onNodeWithText("Open settings").performClick()

        assertEquals(listOf("close", "close", "close", "settings"), answers)
    }
}
