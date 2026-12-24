package dev.shynewt.shyspace.core

import androidx.annotation.StringRes
import dev.shynewt.shyspace.R
import uniffi.shy_core.RemovalNote

/** Who was removed, and from which workspace: takes its name. */
@get:StringRes
internal val RemovalNote.title: Int
    get() = if (isOnlyThisDevice) R.string.erased_phone_title else R.string.removed_you_title

@get:StringRes
internal val RemovalNote.detail: Int
    get() = if (isOnlyThisDevice) R.string.erased_phone_detail else R.string.erased_you_detail
