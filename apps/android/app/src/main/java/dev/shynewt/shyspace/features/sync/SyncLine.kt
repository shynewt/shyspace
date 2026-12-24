package dev.shynewt.shyspace.features.sync

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.ui.displayName
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import uniffi.shy_core.Member
import uniffi.shy_ffi.ShyWorkspace
import uniffi.shy_ffi.SyncProblems

/** What a workspace's screens say about its syncing, as the desktop's sync indicator does. */
sealed interface SyncLine {
    /**
     * The last sync failed, for [reason], the core's words. [isLasting] once the run of failed passes spans
     * [LASTING_PROBLEM_MS]; [isTryingAgain] until a pass ends after Try again.
     */
    data class Problem(val reason: String, val isLasting: Boolean = false, val isTryingAgain: Boolean = false) : SyncLine

    /** A newer app sent something this one can't read; [names] are whose, of the members known here. */
    data class UpdateNeeded(val names: List<String>) : SyncLine

    /** What this phone sends reaches only who is online, until one of the admin's devices renews its access to the bucket. */
    data object WaitingForTheAdmin : SyncLine

    /** Someone signed a change as this device that it never made. It stays for good, so it waits behind the others. */
    data object SignedAsThisDevice : SyncLine
}

/**
 * The line for [problems], null while there is nothing to say. A failed sync comes first, as on the desktop,
 * then an update, then messages that wait for the admin's app. A [removal] stops syncing and has its own line, so it hides this one.
 */
internal fun syncLine(problems: SyncProblems, members: List<Member>, removal: Removal?): SyncLine? {
    if (removal != null) return null
    problems.error?.let { return SyncLine.Problem(it, isLasting = hasLasted(problems)) }
    if (problems.needsUpdate) {
        val names = problems.needsUpdateFrom.mapNotNull { id -> members.find { it.id == id }?.let { displayName(it.name, id) } }
        return SyncLine.UpdateNeeded(names)
    }
    return when {
        problems.waitingForPass -> SyncLine.WaitingForTheAdmin
        problems.signedAsThisDevice -> SyncLine.SignedAsThisDevice
        else -> null
    }
}

internal fun ShyWorkspace.syncLine(members: List<Member>, removal: Removal?): SyncLine? = syncLine(syncProblems(), members, removal)

private const val SHORT_DETAIL_LINES = 2

/**
 * The line in the app's quiet status style: muted, never red. A sync problem's reason is cut to two lines; the other
 * lines are this app's own words, written to be read in full.
 */
@Composable
internal fun SyncStatusLine(line: SyncLine, modifier: Modifier = Modifier) {
    val (label, detail) = when (line) {
        is SyncLine.Problem -> stringResource(R.string.sync_problem) to line.reason
        is SyncLine.UpdateNeeded -> stringResource(R.string.update_shyspace) to updateNotice(line.names)
        SyncLine.WaitingForTheAdmin -> stringResource(R.string.waiting_for_the_admin) to stringResource(R.string.waiting_for_the_admin_detail)
        SyncLine.SignedAsThisDevice -> stringResource(R.string.signed_as_this_device) to stringResource(R.string.signed_as_this_device_detail)
    }
    val shortLines = if (line is SyncLine.Problem) SHORT_DETAIL_LINES else Int.MAX_VALUE
    ExpandableStatus(label, detail, shortLines, modifier)
}

/**
 * A [label] over its [detail], announced politely and read as one item. A detail longer than [shortLines] ends in an
 * ellipsis, and the whole becomes a button that shows all of it in place; TalkBack reads all of it either way.
 */
@Composable
private fun ExpandableStatus(label: String, detail: String, shortLines: Int, modifier: Modifier) {
    val muted = LocalShyColors.current.palette.textMuted
    var isExpanded by remember(label, detail) { mutableStateOf(false) }
    var isCut by remember(label, detail) { mutableStateOf(false) }
    val canToggle = isCut || isExpanded
    val toggleLabel = stringResource(if (isExpanded) R.string.show_less else R.string.show_more)
    val toggle = if (canToggle) Modifier.clickable(onClickLabel = toggleLabel, role = Role.Button) { isExpanded = !isExpanded } else Modifier
    Column(modifier.then(toggle).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite }) {
        Row {
            Text(label, Modifier.weight(1f).alignByBaseline(), color = muted, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
            if (canToggle) {
                // TalkBack hears this as the button's action, so it isn't read as part of the status too.
                Text(toggleLabel, Modifier.alignByBaseline().clearAndSetSemantics {}, color = muted, style = MaterialTheme.typography.labelMedium)
            }
        }
        Text(
            detail,
            color = muted,
            style = MaterialTheme.typography.bodySmall,
            maxLines = if (isExpanded) Int.MAX_VALUE else shortLines,
            overflow = TextOverflow.Ellipsis,
            onTextLayout = { layout -> if (!isExpanded) isCut = layout.hasVisualOverflow },
        )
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

/**
 * How long the failed passes of one run must span, by the core's dates, before the problem shows as a card instead of
 * the quiet line. A single failed pass spans none, however long ago it was: the phone may have slept since.
 */
internal const val LASTING_PROBLEM_MS = 2 * 60_000L

private fun hasLasted(problems: SyncProblems): Boolean {
    val since = problems.failingSinceMs ?: return false
    val latest = problems.lastFailedMs ?: return false
    return latest - since >= LASTING_PROBLEM_MS
}
