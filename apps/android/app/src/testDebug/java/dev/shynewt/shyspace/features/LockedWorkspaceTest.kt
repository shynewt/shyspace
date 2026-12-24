package dev.shynewt.shyspace.features

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTopPositionInRootIsEqualTo
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import dev.shynewt.shyspace.MainTab
import dev.shynewt.shyspace.MainTabBar
import dev.shynewt.shyspace.features.home.HomeScreen
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.home.LockCheck
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.shy_core.WorkspaceItem

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class LockedWorkspaceTest {
    @get:Rule
    val compose = createComposeRule()

    private val asked = mutableListOf<String>()
    private var shown by mutableStateOf(HomeState.Locked("w1", "Acme"))

    private fun show() = compose.setContent {
        ShyTheme(isDark = false) {
            HomeScreen(
                state = shown,
                onOpenChannel = { _, _ -> },
                onRetry = {},
                onTryAgain = {},
                onRemoveFromDevice = { asked += "delete $it" },
                bottomBar = { MainTabBar(MainTab.HOME, activityCount = 0, onSelect = { asked += "tab $it" }) },
                noWorkspaceContent = {},
                onCheckAgain = { asked += "check" },
                onOpenWorkspace = { asked += "open $it" },
            )
        }
    }

    private fun inDialog(text: String) = hasText(text) and hasAnyAncestor(isDialog())

    @Test
    fun itSaysWhyNothingShowsAndTheTabsStay() {
        show()

        compose.onNodeWithText("This phone may have been removed from Acme").assertIsDisplayed().assert(isHeading())
        compose.onNodeWithText(
            "Its messages, pages and files stay hidden here until that's clear. If it's a mistake, or the storage key just changed, " +
                "ask the workspace's admin.",
        ).assertIsDisplayed()
        compose.onNodeWithText("Channels").assertDoesNotExist()
        compose.onNodeWithText("You").performClick()

        assertEquals(listOf("tab YOU"), asked)
    }

    @Test
    fun howACheckWentIsScrolledToOnAShortScreen() {
        show()

        shown = shown.copy(check = LockCheck.StillRefused)

        compose.onNodeWithText("Checked just now: the workspace still doesn't accept this phone.").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w412dp-h892dp-xxhdpi")
    fun checkingAgainKeepsTheButtonsBusyAndInPlaceThenSaysHowItWent() {
        show()
        val buttonTop = compose.onNodeWithText("Check again").getUnclippedBoundsInRoot().top

        compose.onNodeWithText("Check again").performClick()
        assertEquals(listOf("check"), asked)

        shown = shown.copy(check = LockCheck.Running)
        compose.onNodeWithText("Checking…").assertIsNotEnabled()
        compose.onNodeWithText("Delete from this phone").assertIsNotEnabled()

        val announcedPolitely = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)
        shown = shown.copy(check = LockCheck.StillRefused)
        compose.onNodeWithText("Checked just now: the workspace still doesn't accept this phone.").assertIsDisplayed().assert(announcedPolitely)
        compose.onNodeWithText("Check again").assertIsEnabled().assertTopPositionInRootIsEqualTo(buttonTop)

        shown = shown.copy(check = LockCheck.Failed("the bucket can't be reached"))
        compose.onNodeWithText("Couldn't check yet: the bucket can't be reached").assertIsDisplayed().assert(announcedPolitely)
    }

    @Test
    fun itIsDeletedFromThePhoneOnlyAfterAConfirm() {
        show()

        compose.onNodeWithText("Delete from this phone").performClick()
        compose.onNode(inDialog("Delete Acme from this phone?")).assertIsDisplayed()
        compose.onNode(inDialog("Cancel")).performClick()
        assertEquals(emptyList<String>(), asked)

        compose.onNodeWithText("Delete from this phone").performClick()
        compose.onNode(inDialog("Delete from this phone")).performClick()
        assertEquals(listOf("delete w1"), asked)
    }

    @Test
    fun theOtherWorkspacesAreOneTapAway() {
        shown = shown.copy(
            others = listOf(WorkspaceItem("w2", "Beta", icon = null, isLive = true, isMuted = false, isReading = false)),
        )
        show()

        compose.onNodeWithText("Open Beta").performScrollTo().performClick()

        assertEquals(listOf("open w2"), asked)
    }
}
