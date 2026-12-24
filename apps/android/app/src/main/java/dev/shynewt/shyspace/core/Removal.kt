package dev.shynewt.shyspace.core

import uniffi.shy_ffi.ShyWorkspace

/** A removal of this phone that leaves its copy: one made before the app deleted removed workspaces ([Removals]). */
enum class Removal {
    /** This phone followed its own removal while its person stayed in on their other devices. */
    PHONE_REMOVED,

    /** This phone followed its person's removal, with every device of theirs. */
    YOU_REMOVED,
}

/** Whether this phone was removed from [this] workspace, and whose removal it was; null while it's in. */
suspend fun ShyWorkspace.removal(): Removal? = when {
    isRemoved() -> if (isOnlyThisDeviceRemoved()) Removal.PHONE_REMOVED else Removal.YOU_REMOVED
    else -> null
}

/** Whether nothing of [this] workspace may show: this phone may have been removed from it, or was and its copy is about to go. */
suspend fun ShyWorkspace.isHidden(): Boolean = isLocked() || isToBeErased()
