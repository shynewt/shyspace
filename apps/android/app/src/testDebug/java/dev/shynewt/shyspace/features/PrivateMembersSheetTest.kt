package dev.shynewt.shyspace.features

import android.text.format.DateUtils
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.shynewt.shyspace.features.channel.ChannelMembers
import dev.shynewt.shyspace.features.channel.ChannelScreen
import dev.shynewt.shyspace.features.channel.ChannelState
import dev.shynewt.shyspace.features.settings.testDevice
import dev.shynewt.shyspace.sampleMember
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.shy_core.DeviceInfo
import uniffi.shy_core.Management
import uniffi.shy_core.Platform
import uniffi.shy_core.PrivateMembers

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class PrivateMembersSheetTest {
    @get:Rule
    val compose = createComposeRule()

    private val people = listOf(sampleMember("ada", "Ada"), sampleMember("grace", "Grace"))

    @Test
    fun theSheetListsWhoIsInTheChannelWithTheOwnerAndInvitedMarked() {
        showMembersOf(owned(Management.Here).copy(invited = listOf("grace")))

        compose.onNodeWithText("People in #plans").assertExists()
        compose.onNodeWithText("Ada").assertExists()
        compose.onNodeWithText("Owner").assertExists()
        compose.onNodeWithText("Grace").assertExists()
        compose.onNodeWithText("Invited").assertExists()
        compose.onNodeWithText("Invited people haven't read anything here yet, so they may not have its key.").assertExists()
    }

    @Test
    fun managedHereNeedsNoLineAndNoLeaveHint() {
        showMembersOf(owned(Management.Here))

        compose.onNodeWithText("Managed from", substring = true).assertDoesNotExist()
        compose.onNodeWithText("To leave", substring = true).assertDoesNotExist()
    }

    @Test
    fun anotherDeviceManagingItIsNamedWithWhenItWasLastActive() {
        val twoHoursAgo = System.currentTimeMillis() - 2 * 60 * 60 * 1000L
        showMembersOf(owned(Management.Elsewhere("laptop")), devices = listOf(device("laptop", Platform.LINUX, lastActiveMs = twoHoursAgo)))

        // Android words the time ("2 hr. ago"), in the phone's language.
        val whenActive = DateUtils.getRelativeTimeSpanString(twoHoursAgo)
        compose.onNodeWithText("Managed from your laptop, last active $whenActive.").assertExists()
        compose.onNodeWithText("To leave, make someone else the owner from your laptop first.").assertExists()
    }

    @Test
    fun aManagingDeviceActiveNowOrNotListedIsNamedWithoutATime() {
        showMembersOf(owned(Management.Elsewhere("phone")), devices = listOf(device("phone", Platform.IOS, isActiveNow = true)))
        compose.onNodeWithText("Managed from your phone.").assertExists()
    }

    @Test
    fun aManagingDeviceThisPhoneDoesNotKnowYetIsYourOtherDevice() {
        showMembersOf(owned(Management.Elsewhere("unknown")))
        compose.onNodeWithText("Managed from your other device.").assertExists()
        compose.onNodeWithText("To leave, make someone else the owner from your other device first.").assertExists()
    }

    @Test
    fun aDeviceThatWasRemovedSaysNobodyCanChangeItAndHidesTheLeaveHint() {
        showMembersOf(owned(Management.DeviceRemoved))
        compose.onNodeWithText(
            "Managed from a device that was removed, so nobody can add or remove people here any more. To do that, start a new channel.",
        ).assertExists()
        compose.onNodeWithText("To leave", substring = true).assertDoesNotExist()
    }

    @Test
    fun aDeviceStillGettingItsSecretsSaysSo() {
        showMembersOf(owned(Management.AwaitingSecrets))
        compose.onNodeWithText(
            "This device is still getting your private channels from your other devices, so it can't change who's in this one yet.",
        ).assertExists()
    }

    @Test
    fun aMemberWhoDoesNotOwnItSeesNoManagementLine() {
        showMembersOf(PrivateMembers(members = listOf("grace", "ada"), invited = emptyList(), owner = "grace", isOwner = false, management = null))
        compose.onNodeWithText("Owner").assertExists()
        compose.onNodeWithText("Managed from", substring = true).assertDoesNotExist()
        compose.onNodeWithText("can't change", substring = true).assertDoesNotExist()
    }

    private fun owned(management: Management) =
        PrivateMembers(members = listOf("ada", "grace"), invited = emptyList(), owner = "ada", isOwner = true, management = management)

    private fun device(id: String, platform: Platform, lastActiveMs: Long? = null, isActiveNow: Boolean = false) =
        testDevice(id, platform = platform).copy(lastActiveMs = lastActiveMs, isActiveNow = isActiveNow)

    private fun showMembersOf(members: PrivateMembers, devices: List<DeviceInfo> = emptyList()) {
        compose.setContent {
            ShyTheme(isDark = false) {
                ChannelScreen(
                    title = "#plans",
                    state = ChannelState(isLoading = false, channelMembers = ChannelMembers(members, people, devices)),
                    onBack = {},
                    onSend = { true },
                    onSeen = {},
                    onEdit = { _, _ -> true },
                    onReact = { _, _, _ -> },
                    onDelete = {},
                    onLoadOlder = {},
                    onOpenThread = {},
                    onNotifyLevel = {},
                    onTryAgain = {},
                )
            }
        }
        compose.onNodeWithContentDescription("Members").performClick()
    }
}
