package dev.shynewt.shyspace.features.channel

import android.text.format.DateUtils
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.Avatar
import dev.shynewt.shyspace.ui.Badge
import dev.shynewt.shyspace.ui.displayName
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import uniffi.shy_core.DeviceInfo
import uniffi.shy_core.Management
import uniffi.shy_core.Member
import uniffi.shy_core.Platform
import uniffi.shy_core.PrivateMembers

/** A private channel's people, as its members sheet shows them. */
data class ChannelMembers(
    val members: PrivateMembers,
    /** Everyone in the workspace, for names. */
    val people: List<Member>,
    /** Your devices, when another of them manages the channel. */
    val devices: List<DeviceInfo> = emptyList(),
)

/**
 * Who's in a private channel, the owner and the invited marked, and when you own it but this
 * phone can't change who's in it, why and where that's done; as the desktop's members dialog.
 * The phone manages no channel, so it has nothing to add, hand over or remove.
 */
@Composable
fun PrivateMembersSheet(title: String, channel: ChannelMembers, onDismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = onDismiss, containerColor = LocalShyColors.current.palette.surface) {
        PrivateMembersContent(title, channel)
    }
}

/** What [PrivateMembersSheet] shows. */
@Composable
internal fun PrivateMembersContent(title: String, channel: ChannelMembers) {
    val colors = LocalShyColors.current.palette
    val members = channel.members
    Column(
        verticalArrangement = Arrangement.spacedBy(12.dp),
        modifier = Modifier.navigationBarsPadding().verticalScroll(rememberScrollState()).padding(horizontal = GUTTER).padding(bottom = 16.dp),
    ) {
        Text(
            stringResource(R.string.people_in, title),
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
            color = colors.text,
            modifier = Modifier.semantics { heading() },
        )
        members.members.forEach { id ->
            val person = channel.people.find { it.id == id }
            val name = displayName(person?.name.orEmpty(), id)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp), modifier = Modifier.fillMaxWidth()) {
                Avatar(id = id, name = name, size = 32.dp, isBot = person?.isBot == true)
                Text(name, style = MaterialTheme.typography.bodyLarge, color = colors.text, modifier = Modifier.weight(1f))
                if (id == members.owner) Badge(stringResource(R.string.owner))
                if (id in members.invited) Badge(stringResource(R.string.invited))
            }
        }
        if (members.invited.isNotEmpty()) Note(stringResource(R.string.invited_note))
        members.management?.let { management -> managementText(management, channel.devices)?.let { Note(it) } }
        leaveHint(members, channel.devices)?.let { Note(it) }
    }
}

@Composable
private fun Note(text: String) {
    Text(text, style = MaterialTheme.typography.bodyMedium, color = LocalShyColors.current.palette.textMuted)
}

/** Why this phone can't change who's in a channel you own, and where that's done; null when it can. */
@Composable
private fun managementText(management: Management, devices: List<DeviceInfo>): String? = when (management) {
    Management.Here -> null
    Management.Removed -> stringResource(R.string.management_removed)
    Management.AwaitingSecrets -> stringResource(R.string.management_awaiting_secrets)
    Management.BeingRemoved -> stringResource(R.string.management_being_removed)
    Management.DeviceRemoved -> stringResource(R.string.management_device_removed)
    is Management.Elsewhere -> managedFrom(devices.find { it.id == management.device })
}

@Composable
private fun managedFrom(device: DeviceInfo?): String {
    val name = managingDeviceName(device)
    val lastActiveMs = device?.lastActiveMs
    if (device == null || device.isActiveNow || device.hasNoActivitySeen || lastActiveMs == null) {
        return stringResource(R.string.managed_from, name)
    }
    return stringResource(R.string.managed_from_last_active, name, DateUtils.getRelativeTimeSpanString(lastActiveMs).toString())
}

/** How to leave a channel you own while another of your devices manages it; null otherwise. */
@Composable
private fun leaveHint(members: PrivateMembers, devices: List<DeviceInfo>): String? {
    val management = members.management as? Management.Elsewhere ?: return null
    // Alone in it, you could just leave.
    if (members.members.size <= 1) return null
    return stringResource(R.string.leave_from_device, managingDeviceName(devices.find { it.id == management.device }))
}

/** "your laptop" or "your phone"; "your other device" when the platform, or the device, isn't known here yet. */
@Composable
private fun managingDeviceName(device: DeviceInfo?): String = stringResource(
    when (device?.platform) {
        null -> R.string.your_other_device
        Platform.ANDROID, Platform.IOS -> R.string.your_phone
        Platform.MAC_OS, Platform.LINUX, Platform.WINDOWS -> R.string.your_laptop
    },
)
