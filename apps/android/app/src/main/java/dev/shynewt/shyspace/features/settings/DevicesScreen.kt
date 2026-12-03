package dev.shynewt.shyspace.features.settings

import android.text.format.DateFormat
import android.text.format.DateUtils
import androidx.annotation.StringRes
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedListItem
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import uniffi.shy_core.DeviceInfo
import uniffi.shy_core.Platform

/** You › Devices: your devices in this workspace, and asking to remove one. */
@Composable
fun DevicesScreen(
    state: DevicesState,
    onRemove: (id: String) -> Unit,
    onRemoveWithItsLinks: (id: String) -> Unit,
    onBack: () -> Unit,
) {
    val colors = LocalShyColors.current.palette
    // Only the id is kept, so a rotated screen asks about the device as it is now.
    var confirmingId by rememberSaveable { mutableStateOf<String?>(null) }
    Scaffold(
        containerColor = colors.bg,
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        stringResource(R.string.your_devices),
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.semantics { heading() },
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(painterResource(R.drawable.ic_arrow_back), contentDescription = stringResource(R.string.back))
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = colors.bg),
            )
        },
    ) { padding ->
        Column(
            verticalArrangement = Arrangement.spacedBy(12.dp),
            modifier = Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()).padding(horizontal = 16.dp),
        ) {
            val explanation = if (state.isReadingOnly) R.string.devices_while_reading else R.string.devices_explained
            if (!state.isLoading) {
                Text(
                    stringResource(explanation),
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.textMuted,
                    modifier = Modifier.padding(horizontal = 16.dp),
                )
            }
            Column(verticalArrangement = Arrangement.spacedBy(ListItemDefaults.SegmentedGap)) {
                state.devices.forEachIndexed { index, device ->
                    DeviceRow(device, index, state.devices.size, onRemove = { confirmingId = device.id })
                }
            }
            state.error?.let { error ->
                Text(
                    error,
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.dangerText,
                    modifier = Modifier.padding(horizontal = 16.dp).semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
        }
    }
    val confirming = state.devices.find { it.id == confirmingId }
    if (confirming != null) {
        RemoveDeviceDialog(
            device = confirming,
            linked = state.devices.filter { it.id in confirming.linkedDevices },
            onRemove = {
                confirmingId = null
                onRemove(confirming.id)
            },
            onRemoveWithItsLinks = {
                confirmingId = null
                onRemoveWithItsLinks(confirming.id)
            },
            onDismiss = { confirmingId = null },
        )
    }
}

@Composable
private fun DeviceRow(device: DeviceInfo, index: Int, count: Int, onRemove: () -> Unit) {
    val colors = LocalShyColors.current.palette
    val name = deviceName(device)
    SegmentedListItem(
        shapes = ListItemDefaults.segmentedShapes(index = index, count = count),
        colors = ListItemDefaults.colors(containerColor = colors.surface),
        leadingContent = { Icon(painterResource(platformIcon(device.platform)), contentDescription = null, tint = colors.textMuted) },
        supportingContent = {
            Column {
                Text(deviceState(device))
                // This phone's own reason (your only device) is plain from the rest of the screen.
                val why = device.whyNotRemovable.takeUnless { device.mayRemove || device.isThisDevice || device.isRemoving }
                if (why != null) Text(why, style = MaterialTheme.typography.bodySmall, color = colors.textMuted)
            }
        },
        trailingContent = {
            if (device.mayRemove) {
                IconButton(onClick = onRemove) {
                    val label = if (device.isThisDevice) stringResource(R.string.remove_this_phone) else stringResource(R.string.remove_device, name)
                    Icon(painterResource(R.drawable.ic_delete), contentDescription = label)
                }
            }
        },
    ) {
        Text(name)
    }
}

/** Asks before removing a device; if it linked others, it names them and offers to remove those too. */
@Composable
private fun RemoveDeviceDialog(
    device: DeviceInfo,
    linked: List<DeviceInfo>,
    onRemove: () -> Unit,
    onRemoveWithItsLinks: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = LocalShyColors.current.palette
    val title = if (device.isThisDevice) stringResource(R.string.remove_this_phone_title) else stringResource(R.string.remove_device_title, deviceName(device))
    val linkedNames = linked.map { deviceName(it) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(stringResource(if (device.isLinking) R.string.remove_linking_device_detail else R.string.remove_device_detail))
                if (device.hasNoActivitySeen) Text(stringResource(R.string.device_not_seen), color = colors.textMuted)
                if (linkedNames.isNotEmpty()) Text(stringResource(R.string.device_linked_these, linkedNames.joinToString(", ")))
            }
        },
        confirmButton = {
            Column(horizontalAlignment = Alignment.End) {
                TextButton(onClick = onRemove) {
                    Text(stringResource(if (linkedNames.isEmpty()) R.string.remove else R.string.remove_this_one), color = colors.dangerText)
                }
                if (linkedNames.isNotEmpty()) {
                    TextButton(onClick = onRemoveWithItsLinks) { Text(stringResource(R.string.remove_with_its_links)) }
                }
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } },
    )
}

/** A device as your own screens name it: "This phone", or "Mac, linked 3 Dec". */
@Composable
private fun deviceName(device: DeviceInfo): String {
    val platform = stringResource(platformName(device.platform))
    val linkedMs = device.linkedMs
    return when {
        device.isThisDevice -> stringResource(R.string.this_phone)
        linkedMs == null -> stringResource(R.string.first_device, platform)
        else -> stringResource(R.string.linked_device, platform, linkedDate(linkedMs))
    }
}

/** How a device stands, in one still line. */
@Composable
private fun deviceState(device: DeviceInfo): String {
    val lastActiveMs = device.lastActiveMs
    return when {
        device.isLinking -> stringResource(R.string.device_linking)
        device.isRemoving -> stringResource(R.string.device_removing)
        device.isThisDevice || device.isActiveNow -> stringResource(R.string.device_active_now)
        device.hasNoActivitySeen || lastActiveMs == null -> stringResource(R.string.device_no_activity)
        else -> stringResource(R.string.device_last_active, DateUtils.getRelativeTimeSpanString(lastActiveMs).toString())
    }
}

@StringRes
private fun platformName(platform: Platform?): Int = when (platform) {
    null -> R.string.platform_unknown
    Platform.ANDROID -> R.string.platform_android
    Platform.IOS -> R.string.platform_ios
    Platform.MAC_OS -> R.string.platform_mac
    Platform.LINUX -> R.string.platform_linux
    Platform.WINDOWS -> R.string.platform_windows
}

private fun platformIcon(platform: Platform?): Int = when (platform) {
    null -> R.drawable.ic_monitor
    Platform.ANDROID, Platform.IOS -> R.drawable.ic_smartphone
    Platform.MAC_OS, Platform.LINUX, Platform.WINDOWS -> R.drawable.ic_laptop
}

private fun linkedDate(ms: Long): String {
    val pattern = DateFormat.getBestDateTimePattern(Locale.getDefault(), "dMMM")
    return DateTimeFormatter.ofPattern(pattern).format(Instant.ofEpochMilli(ms).atZone(ZoneId.systemDefault()))
}
