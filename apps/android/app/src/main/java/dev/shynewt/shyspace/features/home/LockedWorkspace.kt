package dev.shynewt.shyspace.features.home

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.Avatar
import dev.shynewt.shyspace.ui.theme.LocalShyColors

/**
 * A workspace this phone may have been removed from: its name, why nothing of it shows, and what to do. How a check
 * went shows last, so the buttons stay where they were tapped.
 */
@Composable
internal fun LockedWorkspace(
    state: HomeState.Locked,
    onCheckAgain: () -> Unit,
    onOpenWorkspace: (workspaceId: String) -> Unit,
    onDelete: (workspaceId: String) -> Unit,
    bottomBar: @Composable () -> Unit,
) {
    val colors = LocalShyColors.current.palette
    var isConfirming by rememberSaveable(state.workspaceId) { mutableStateOf(false) }
    val isChecking = state.check == LockCheck.Running
    Scaffold(containerColor = colors.bg, bottomBar = bottomBar) { padding ->
        Column(
            verticalArrangement = Arrangement.spacedBy(16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            modifier = Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()).padding(horizontal = 24.dp, vertical = 96.dp),
        ) {
            Avatar(id = state.workspaceId, name = state.workspaceName, size = 48.dp)
            Text(
                stringResource(R.string.locked_title, state.workspaceName),
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
                color = colors.text,
                textAlign = TextAlign.Center,
                modifier = Modifier.semantics { heading() },
            )
            Text(
                stringResource(R.string.locked_detail),
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textMuted,
                textAlign = TextAlign.Center,
                modifier = Modifier.widthIn(max = 400.dp),
            )
            Column(verticalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.padding(top = 8.dp).widthIn(max = 400.dp)) {
                val fullWidth = Modifier.fillMaxWidth().heightIn(min = 48.dp)
                // Its label says what's going on, so it stays readable while it can't be tapped.
                val checkColors = ButtonDefaults.buttonColors(disabledContainerColor = colors.surface3, disabledContentColor = colors.textMuted)
                Button(onClick = onCheckAgain, enabled = !isChecking, colors = checkColors, modifier = fullWidth) {
                    if (isChecking) {
                        CircularProgressIndicator(strokeWidth = 2.dp, modifier = Modifier.padding(end = 8.dp).size(16.dp))
                    }
                    Text(stringResource(if (isChecking) R.string.checking else R.string.check_again))
                }
                OutlinedButton(onClick = { isConfirming = true }, enabled = !isChecking, modifier = fullWidth) {
                    Text(stringResource(R.string.delete_from_phone), color = if (isChecking) colors.textFaint else colors.dangerText)
                }
                state.others.forEach { other ->
                    TextButton(onClick = { onOpenWorkspace(other.workspaceId) }, enabled = !isChecking, modifier = fullWidth) {
                        Text(stringResource(R.string.open_named, other.name))
                    }
                }
            }
            checkResult(state.check)?.let { result -> CheckResult(result) }
        }
    }
    if (isConfirming) {
        DeleteFromPhoneDialog(
            state.workspaceName,
            onDelete = {
                isConfirming = false
                onDelete(state.workspaceId)
            },
            onCancel = { isConfirming = false },
        )
    }
}

/** Announced politely, and scrolled to where the screen is too short to show it. */
@Composable
private fun CheckResult(result: String) {
    val place = remember { BringIntoViewRequester() }
    LaunchedEffect(result) { place.bringIntoView() }
    Text(
        result,
        style = MaterialTheme.typography.bodyMedium,
        color = LocalShyColors.current.palette.text,
        textAlign = TextAlign.Center,
        modifier = Modifier.widthIn(max = 400.dp).bringIntoViewRequester(place).semantics { liveRegion = LiveRegionMode.Polite },
    )
}

@Composable
private fun checkResult(check: LockCheck): String? = when (check) {
    LockCheck.NotAsked, LockCheck.Running -> null
    LockCheck.StillRefused -> stringResource(R.string.still_refused)
    is LockCheck.Failed -> stringResource(R.string.check_failed, check.reason)
}
