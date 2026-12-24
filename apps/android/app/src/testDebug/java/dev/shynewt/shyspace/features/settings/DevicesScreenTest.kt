package dev.shynewt.shyspace.features.settings

import androidx.activity.ComponentActivity
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isFocused
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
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
import uniffi.shy_core.Platform

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class DevicesScreenTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()

    private val thisPhone = testDevice("phone", isThisDevice = true, platform = Platform.ANDROID, mayRemove = false, whyNotRemovable = "Keep at least one of your devices.")
    private val laptop = testDevice("laptop", linkedMs = null, linkedDevices = listOf("tablet"))
    private val tablet = testDevice("tablet", platform = Platform.ANDROID)
    private val removed = mutableListOf<String>()
    private val removedWithLinks = mutableListOf<String>()

    private fun show(state: DevicesState) = compose.setContent {
        ShyTheme(isDark = false) {
            DevicesScreen(state, onRemove = { removed += it }, onRemoveWithItsLinks = { removedWithLinks += it }, onBack = {})
        }
    }

    @Test
    fun thisPhoneComesFirstAndEachDeviceSaysWhatItIs() {
        show(DevicesState(devices = listOf(thisPhone, laptop), isLoading = false))

        compose.onNodeWithText("This phone").assertExists()
        compose.onNodeWithText("Mac, your first device").assertExists()
        // This phone's own reason not to remove it is plain from the screen, so it isn't repeated.
        compose.onNodeWithText("Keep at least one of your devices.").assertDoesNotExist()
    }

    @Test
    fun removingAsksFirstThenRemovesOnlyThatDevice() {
        show(DevicesState(devices = listOf(thisPhone, tablet), isLoading = false))

        compose.onNodeWithContentDescription("Remove Android", substring = true).performClick()
        compose.onNodeWithText("Once your workspace confirms", substring = true).assertExists()
        compose.onNodeWithText("Remove").performClick()

        assertEquals(listOf("tablet"), removed)
        compose.onNodeWithText("Once your workspace confirms", substring = true).assertDoesNotExist()
    }

    @Test
    fun theQuestionSaysTheDeviceDeletesTheWorkspaceOnceOnlineAndKeepsItUntilThen() {
        show(DevicesState(devices = listOf(thisPhone, tablet), isLoading = false))

        compose.onNodeWithContentDescription("Remove Android", substring = true).performClick()

        compose.onNodeWithText(
            "Once your workspace confirms, it can't send as you or get anything new. When shyspace is next online there, it deletes " +
                "the workspace with its drafts, saved items and direct messages.",
        ).assertExists()
        compose.onNodeWithText("A device that never comes online keeps what it had.").assertExists()
    }

    @Test
    fun removingThisPhoneSaysTheWorkspaceGoesFromItAndStaysOnTheOthers() {
        show(DevicesState(devices = listOf(thisPhone.copy(mayRemove = true, whyNotRemovable = null), laptop), isLoading = false))

        compose.onNodeWithContentDescription("Remove this phone").performClick()

        compose.onNodeWithText(
            "Once your workspace confirms, shyspace deletes the workspace from this phone, with its drafts, saved items and direct " +
                "messages. Your other devices keep it.",
        ).assertExists()
        compose.onNodeWithText("A device that never comes online", substring = true).assertDoesNotExist()
    }

    @Test
    fun theRemoveQuestionIsADialogThatBackAndATapBesideItClose() {
        show(DevicesState(devices = listOf(thisPhone, tablet), isLoading = false))

        for (leave in listOf({ compose.pressBackOnDialog() }, { compose.tapBesideDialog() })) {
            compose.onNodeWithContentDescription("Remove Android", substring = true).performClick()
            compose.onNode(isHeading() and hasAnyAncestor(isDialog())).assert(hasText("Remove", substring = true))
            compose.onAllNodes(isFocused() and hasAnyAncestor(isDialog())).assertCountEquals(0)
            leave()
            compose.onNodeWithText("Once your workspace confirms", substring = true).assertDoesNotExist()
        }

        assertEquals(emptyList<String>(), removed)
    }

    @Test
    fun aDeviceThatLinkedOthersNamesThemAndCanTakeThemToo() {
        show(DevicesState(devices = listOf(thisPhone, laptop, tablet), isLoading = false))

        compose.onNodeWithContentDescription("Remove Mac, your first device").performClick()
        compose.onNodeWithText("It linked: Android, linked", substring = true).assertExists()
        compose.onNodeWithText("Also remove the devices it linked").performClick()

        assertEquals(listOf("laptop"), removedWithLinks)
        assertEquals(emptyList<String>(), removed)
    }

    @Test
    fun aDeviceThatCantBeRemovedFromHereSaysWhy() {
        val admins = testDevice("admins", mayRemove = false, whyNotRemovable = "The admin's own device can't be removed.")
        show(DevicesState(devices = listOf(thisPhone, admins), isLoading = false))

        compose.onNodeWithText("The admin's own device can't be removed.").assertExists()
    }

    @Test
    fun aDeviceBeingRemovedSaysSo() {
        show(DevicesState(devices = listOf(thisPhone, testDevice("old", isRemoving = true, mayRemove = false, whyNotRemovable = "Removing already.")), isLoading = false))

        compose.onNodeWithText("Removing… finishes when your workspace confirms", substring = true).assertExists()
        compose.onNodeWithText("Removing already.").assertDoesNotExist()
    }

    @Test
    fun whileReadingThereAreNoDevicesYet() {
        show(DevicesState(isReadingOnly = true, isLoading = false))

        compose.onNodeWithText("Your devices appear here once this phone is added.").assertExists()
    }

    @Test
    fun aRefusedRemovalShowsTheCoresReason() {
        show(DevicesState(devices = listOf(thisPhone), isLoading = false, error = "Couldn't reach your workspace. Try again."))

        compose.onNodeWithText("Couldn't reach your workspace. Try again.").assertExists()
    }
}
