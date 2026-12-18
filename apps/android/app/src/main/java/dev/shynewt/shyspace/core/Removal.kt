package dev.shynewt.shyspace.core

import uniffi.shy_ffi.ShyWorkspace

enum class Removal {
    /** This phone followed its own removal while its person stayed in on their other devices. */
    PHONE_REMOVED,

    /** This phone followed its person's removal, with every device of theirs. */
    YOU_REMOVED,

    /** The admin's device turned this phone away, so it stopped syncing: most likely it was removed while away. */
    LIKELY_REMOVED,
}

/** Whether this phone was, or most likely was, removed from [this] workspace, and whose removal it was; null while it's in. */
suspend fun ShyWorkspace.removal(): Removal? = when {
    isRemoved() -> if (isOnlyThisDeviceRemoved()) Removal.PHONE_REMOVED else Removal.YOU_REMOVED
    isLikelyRemoved() -> Removal.LIKELY_REMOVED
    else -> null
}
