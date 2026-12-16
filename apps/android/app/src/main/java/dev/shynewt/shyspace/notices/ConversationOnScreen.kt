package dev.shynewt.shyspace.notices

import java.util.concurrent.atomic.AtomicReference

/**
 * The conversation in front of the person: a channel, or a thread in it, while its screen is
 * resumed. A check leaves its alerts out, as the desktop shows none for the channel you're in.
 */
class ConversationOnScreen {
    /** One screen showing [conversation]. */
    class Showing internal constructor(val conversation: OpenedConversation)

    private val current = AtomicReference<Showing?>(null)

    fun show(conversation: OpenedConversation): Showing = Showing(conversation).also(current::set)

    /** Ends [showing] only: the screen that took its place may already show, the same conversation too. */
    fun hide(showing: Showing) {
        current.compareAndSet(showing, null)
    }

    fun channelIn(workspaceId: String): String? = current.get()?.conversation?.takeIf { it.workspaceId == workspaceId }?.channelId
}
