package dev.shynewt.shyspace.features.channel

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import uniffi.shy_core.Channel
import uniffi.shy_core.ChannelKind
import uniffi.shy_core.Member
import uniffi.shy_ffi.ShyWorkspace

/** Whether you can still write in a channel, and if not, why; as the desktop decides. */
enum class WriteGate {
    OPEN,
    /** You left or were removed; what was said while you were in it stays readable. */
    NOT_A_MEMBER,
    /** A direct message whose others all left the workspace. */
    OTHERS_LEFT,
    /** The owner started a new key this device didn't get. You can still write. */
    MISSING_KEY,
}

/** The gate for [channel]; one the core no longer lists stays open, as on the desktop. */
internal fun writeGate(channel: Channel?, members: List<Member>): WriteGate {
    if (channel == null) return WriteGate.OPEN
    if (!channel.isMember) return WriteGate.NOT_A_MEMBER
    if (channel.kind == ChannelKind.DM) {
        val others = members.filter { it.id in channel.dmMembers }
        if (others.isNotEmpty() && others.none { it.active }) return WriteGate.OTHERS_LEFT
    }
    return if (channel.isMissingKey) WriteGate.MISSING_KEY else WriteGate.OPEN
}

internal suspend fun ShyWorkspace.writeGateOf(channelId: String): WriteGate =
    writeGate(channels().find { it.id == channelId }, members())

/**
 * The message box where you can still write, else why not. A phone that only reads until it's
 * added keeps its line and the box, whose sending the core refuses with its reason.
 */
@Composable
internal fun GatedComposer(gate: WriteGate, isReadingOnly: Boolean, title: String, composer: @Composable () -> Unit) {
    if (isReadingOnly) {
        ReadingOnlyLine()
        composer()
        return
    }
    when (gate) {
        WriteGate.OPEN -> composer()
        WriteGate.MISSING_KEY -> {
            GateNotice(stringResource(R.string.missing_key_notice))
            composer()
        }
        WriteGate.NOT_A_MEMBER -> GateNotice(stringResource(R.string.no_longer_member))
        WriteGate.OTHERS_LEFT -> GateNotice(stringResource(R.string.others_left_workspace, title))
    }
}

@Composable
private fun GateNotice(text: String) {
    val colors = LocalShyColors.current.palette
    Text(
        text,
        style = MaterialTheme.typography.bodyMedium,
        color = colors.textMuted,
        modifier = Modifier
            .padding(horizontal = GUTTER, vertical = 8.dp)
            .fillMaxWidth()
            .background(colors.surface2, MaterialTheme.shapes.small)
            .padding(12.dp),
    )
}
