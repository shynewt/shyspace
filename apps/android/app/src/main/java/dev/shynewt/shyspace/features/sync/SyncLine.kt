package dev.shynewt.shyspace.features.sync

import androidx.compose.foundation.layout.Column
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.core.removal
import dev.shynewt.shyspace.ui.displayName
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import uniffi.shy_core.Member
import uniffi.shy_ffi.ShyWorkspace
import uniffi.shy_ffi.SyncProblems

/** What a workspace's screens say about its syncing, as the desktop's sync indicator does. */
sealed interface SyncLine {
    /** The last sync failed, for [reason], the core's words. */
    data class Problem(val reason: String) : SyncLine

    /** A newer app sent something this one can't read; [names] are whose, of the members known here. */
    data class UpdateNeeded(val names: List<String>) : SyncLine

    /** Someone signed a change as this device that it never made. It stays for good, so it waits behind the others. */
    data object SignedAsThisDevice : SyncLine
}

/**
 * The line for [problems], null while there is nothing to say. A failed sync comes first, as on the desktop,
 * then an update. A [removal] stops syncing and has its own line, so it hides this one.
 */
internal fun syncLine(problems: SyncProblems, members: List<Member>, removal: Removal?): SyncLine? {
    if (removal != null) return null
    problems.error?.let { return SyncLine.Problem(it) }
    if (problems.needsUpdate) {
        val names = problems.needsUpdateFrom.mapNotNull { id -> members.find { it.id == id }?.let { displayName(it.name, id) } }
        return SyncLine.UpdateNeeded(names)
    }
    return if (problems.signedAsThisDevice) SyncLine.SignedAsThisDevice else null
}

internal fun ShyWorkspace.syncLine(members: List<Member>): SyncLine? = syncLine(syncProblems(), members, removal())

/** The line in the app's quiet status style: muted, never red, announced politely and read as one item. */
@Composable
internal fun SyncStatusLine(line: SyncLine, modifier: Modifier = Modifier) {
    val muted = LocalShyColors.current.palette.textMuted
    val (label, detail) = when (line) {
        is SyncLine.Problem -> stringResource(R.string.sync_problem) to line.reason
        is SyncLine.UpdateNeeded -> stringResource(R.string.update_shyspace) to updateNotice(line.names)
        SyncLine.SignedAsThisDevice -> stringResource(R.string.signed_as_this_device) to stringResource(R.string.signed_as_this_device_detail)
    }
    Column(modifier.semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite }) {
        Text(label, color = muted, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
        Text(detail, color = muted, style = MaterialTheme.typography.bodySmall)
    }
}

/** Whose apps sent what this version can't read, without guessing why, and whom to ask if updating doesn't help. */
@Composable
private fun updateNotice(names: List<String>): String = when (names.size) {
    0 -> stringResource(R.string.update_needed_from_a_teammate)
    1 -> stringResource(R.string.update_needed_from_one, names[0])
    2 -> stringResource(R.string.update_needed_from_several, stringResource(R.string.whose_two, names[0], names[1]))
    3 -> stringResource(R.string.update_needed_from_several, stringResource(R.string.whose_three, names[0], names[1], names[2]))
    else -> stringResource(
        R.string.update_needed_from_several,
        pluralStringResource(R.plurals.whose_two_and_others, names.size - 2, names[0], names[1], names.size - 2),
    )
}
