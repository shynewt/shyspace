package dev.shynewt.shyspace.core

import uniffi.shy_ffi.ShyWorkspace

enum class Removal {
    /** This phone followed its own removal. */
    REMOVED,

    /** The admin's device turned this phone away, so it stopped syncing: most likely it was removed while away. */
    LIKELY_REMOVED,
}

/** Whether this phone was, or most likely was, removed from [this] workspace; null while it's in. */
fun ShyWorkspace.removal(): Removal? = when {
    isRemoved() -> Removal.REMOVED
    isLikelyRemoved() -> Removal.LIKELY_REMOVED
    else -> null
}
