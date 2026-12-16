package dev.shynewt.shyspace.notices

import uniffi.shy_core.OnScreen
import java.util.concurrent.atomic.AtomicReference

/**
 * The conversation in front of the person: a channel, or a thread in it, while its screen is
 * resumed. A check leaves out the alerts for what it shows, as the desktop shows none for the
 * channel you're in.
 */
class ConversationOnScreen {
    /** One screen showing [conversation] in [workspaceId]. */
    class Showing internal constructor(val workspaceId: String, val conversation: OnScreen)

    private val current = AtomicReference<Showing?>(null)

    fun show(workspaceId: String, conversation: OnScreen): Showing = Showing(workspaceId, conversation).also(current::set)

    /** Ends [showing] only: the screen that took its place may already show, the same conversation too. */
    fun hide(showing: Showing) {
        current.compareAndSet(showing, null)
    }

    fun shownIn(workspaceId: String): OnScreen? = current.get()?.takeIf { it.workspaceId == workspaceId }?.conversation
}
