package dev.shynewt.shyspace.features.onboarding

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState

/**
 * Once [isReady] (the workspaces have opened): picks up a link a restart interrupted, through the
 * app-long [linkKeeper], so it happens once per start however often the screens are rebuilt. A link
 * still waiting for its hand-over goes to [onWaitingForHandover]; one already reading, to [onReading].
 */
@Composable
fun PickUpInterruptedLink(isReady: Boolean, linkKeeper: LinkKeeper, onWaitingForHandover: () -> Unit, onReading: () -> Unit) {
    val currentOnWaitingForHandover by rememberUpdatedState(onWaitingForHandover)
    val currentOnReading by rememberUpdatedState(onReading)
    LaunchedEffect(isReady) {
        if (!isReady) return@LaunchedEffect
        when (linkKeeper.takeInterruptedLink()) {
            PickedUpLink.Waiting -> currentOnWaitingForHandover()
            is PickedUpLink.Reading -> currentOnReading()
            null -> Unit
        }
    }
}
