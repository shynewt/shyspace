package dev.shynewt.shyspace.features.notices

import androidx.compose.runtime.Composable
import androidx.lifecycle.compose.LifecycleResumeEffect
import dev.shynewt.shyspace.notices.ConversationOnScreen
import uniffi.shy_core.OnScreen

/** While this screen is in front, [conversation] in [workspaceId] is the one on screen, so it doesn't notify. */
@Composable
fun OnScreenWhileInFront(workspaceId: String, conversation: OnScreen, onScreen: ConversationOnScreen) {
    LifecycleResumeEffect(workspaceId, conversation, onScreen) {
        val showing = onScreen.show(workspaceId, conversation)
        onPauseOrDispose { onScreen.hide(showing) }
    }
}
