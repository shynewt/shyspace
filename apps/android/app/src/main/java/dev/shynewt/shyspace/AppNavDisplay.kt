package dev.shynewt.shyspace

import androidx.compose.runtime.Composable
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavEntry
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import androidx.navigation3.ui.NavDisplay
import dev.shynewt.shyspace.features.notices.OnScreenWhileInFront
import dev.shynewt.shyspace.notices.ConversationOnScreen
import dev.shynewt.shyspace.ui.LastInput
import uniffi.shy_core.OnScreen

/**
 * The app's screens, moving as NavMotion.kt says. A channel or thread screen in front is the
 * conversation on screen, so a check leaves out the alerts for what it shows.
 */
@Composable
internal fun AppNavDisplay(
    backStack: List<Route>,
    lastInput: LastInput,
    onBack: () -> Unit,
    onScreen: ConversationOnScreen,
    entryProvider: (Route) -> NavEntry<Route>,
) {
    NavDisplay(
        backStack = backStack,
        onBack = onBack,
        transitionSpec = { openMotion(lastInput) },
        popTransitionSpec = { closeMotion(lastInput) },
        predictivePopTransitionSpec = { predictiveBackMotion() },
        entryDecorators = listOf(
            rememberSaveableStateHolderNavEntryDecorator(),
            rememberViewModelStoreNavEntryDecorator(),
        ),
        entryProvider = { route -> showingOnScreen(route, entryProvider(route), onScreen) },
    )
}

private fun showingOnScreen(route: Route, entry: NavEntry<Route>, onScreen: ConversationOnScreen): NavEntry<Route> {
    val (workspaceId, conversation) = when (route) {
        is Route.Channel -> route.workspaceId to OnScreen(route.channelId, threadRoot = null)
        is Route.Thread -> route.workspaceId to OnScreen(route.channelId, threadRoot = route.rootId)
        else -> return entry
    }
    return NavEntry<Route>(entry) { _ ->
        OnScreenWhileInFront(workspaceId, conversation, onScreen)
        entry.Content()
    }
}
