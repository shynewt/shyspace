package dev.shynewt.shyspace.features.sync

import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.NoticeCard
import dev.shynewt.shyspace.ui.NoticeIconAction
import dev.shynewt.shyspace.ui.NoticeTone

/** What a workspace's screens show for [line]: the quiet line, or a card with Try again ([onTryAgain]) once it lasts. */
@Composable
internal fun SyncStatus(line: SyncLine, onTryAgain: () -> Unit, modifier: Modifier = Modifier) {
    if (line is SyncLine.Problem && line.isLasting) SyncProblemCard(line, onTryAgain, modifier) else SyncStatusLine(line, modifier)
}

/**
 * A lasting sync problem: what it means, the core's reason cut as on the quiet line, and Try again as a retry icon,
 * which turns to a spinner named "Trying…" until the pass ends. A warning notice, never red, as the desktop's.
 */
@Composable
private fun SyncProblemCard(problem: SyncLine.Problem, onTryAgain: () -> Unit, modifier: Modifier) {
    NoticeCard(
        message = stringResource(R.string.sync_lasting_problem),
        tone = NoticeTone.WARNING,
        modifier = modifier,
        detail = problem.reason,
        iconAction = {
            NoticeIconAction(
                label = stringResource(if (problem.isTryingAgain) R.string.trying_again else R.string.try_again),
                icon = painterResource(R.drawable.ic_refresh),
                onClick = onTryAgain,
                isWorking = problem.isTryingAgain,
            )
        },
    )
}
