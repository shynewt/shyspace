package dev.shynewt.shyspace.features.sync

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors

/** What a workspace's screens show for [line]: the quiet line, or a card with Try again ([onTryAgain]) once it lasts. */
@Composable
internal fun SyncStatus(line: SyncLine, onTryAgain: () -> Unit, modifier: Modifier = Modifier) {
    if (line is SyncLine.Problem && line.isLasting) SyncProblemCard(line, onTryAgain, modifier) else SyncStatusLine(line, modifier)
}

/**
 * A lasting sync problem: what it means, the core's reason cut as on the quiet line, and Try again, which says
 * "Trying…" until the pass ends. In warning colours, never red, as the desktop's warning notice, and still: it
 * appears without motion.
 */
@Composable
private fun SyncProblemCard(problem: SyncLine.Problem, onTryAgain: () -> Unit, modifier: Modifier) {
    val palette = LocalShyColors.current.palette
    val shape = MaterialTheme.shapes.medium
    Column(
        modifier
            .fillMaxWidth()
            .clip(shape)
            .background(palette.warning.copy(alpha = 0.08f))
            .border(1.dp, palette.warning.copy(alpha = 0.4f), shape)
            .padding(start = 12.dp, top = 12.dp, end = 12.dp, bottom = 4.dp),
    ) {
        Row {
            Icon(painterResource(R.drawable.ic_sync_problem), contentDescription = null, tint = palette.warning, modifier = Modifier.size(20.dp))
            Spacer(Modifier.width(12.dp))
            ExpandableStatus(
                label = stringResource(R.string.sync_lasting_problem),
                detail = problem.reason,
                shortLines = SHORT_DETAIL_LINES,
                labelColor = palette.warningText,
                detailColor = palette.textMuted,
                modifier = Modifier.weight(1f),
            )
        }
        OutlinedButton(onClick = onTryAgain, enabled = !problem.isTryingAgain, modifier = Modifier.align(Alignment.End)) {
            Text(stringResource(if (problem.isTryingAgain) R.string.trying_again else R.string.try_again))
        }
    }
}
