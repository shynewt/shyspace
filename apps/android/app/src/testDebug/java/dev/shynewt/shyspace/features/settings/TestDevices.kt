package dev.shynewt.shyspace.features.settings

import uniffi.shy_core.DeviceInfo
import uniffi.shy_core.Platform

/** A device as `myDevices` lists it, removable unless the test says otherwise. */
fun testDevice(
    id: String,
    isThisDevice: Boolean = false,
    platform: Platform? = Platform.MAC_OS,
    linkedMs: Long? = 1_764_720_000_000,
    mayRemove: Boolean = true,
    whyNotRemovable: String? = null,
    isRemoving: Boolean = false,
    isLinking: Boolean = false,
    linkedDevices: List<String> = emptyList(),
) = DeviceInfo(
    id = id,
    isThisDevice = isThisDevice,
    isFirstDevice = linkedMs == null,
    platform = platform,
    linkedMs = linkedMs,
    isActiveNow = isThisDevice,
    lastActiveMs = null,
    hasNoActivitySeen = false,
    isRemoving = isRemoving,
    isLinking = isLinking,
    linkedDevices = linkedDevices,
    mayRemove = mayRemove,
    whyNotRemovable = whyNotRemovable,
)
