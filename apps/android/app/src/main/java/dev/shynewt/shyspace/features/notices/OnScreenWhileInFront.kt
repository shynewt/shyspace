package dev.shynewt.shyspace.features.notices

import androidx.compose.runtime.Composable
import androidx.lifecycle.compose.LifecycleResumeEffect
import dev.shynewt.shyspace.notices.ConversationOnScreen
import dev.shynewt.shyspace.notices.OpenedConversation

/** While this screen is in front, [conversation] is the one on screen, so it doesn't notify. */
@Composable
fun OnScreenWhileInFront(conversation: OpenedConversation, onScreen: ConversationOnScreen) {
    LifecycleResumeEffect(conversation, onScreen) {
        val showing = onScreen.show(conversation)
        onPauseOrDispose { onScreen.hide(showing) }
    }
}
