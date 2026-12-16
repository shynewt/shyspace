package dev.shynewt.shyspace.notices

import uniffi.shy_core.OnScreen

/**
 * The conversation in front of the person: a channel, or a thread in it, while its screen is
 * resumed. A check leaves out the alerts for what it shows, as the desktop shows none for the
 * channel you're in. The screen shown last is in front; when it hides, the one it covered is in
 * front again, as when a back gesture is let go of.
 */
class ConversationOnScreen {
    /** One screen showing [conversation] in [workspaceId]. */
    class Showing internal constructor(val workspaceId: String, val conversation: OnScreen)

    private val screens = mutableListOf<Showing>()

    fun show(workspaceId: String, conversation: OnScreen): Showing =
        Showing(workspaceId, conversation).also { showing -> synchronized(screens) { screens += showing } }

    /** Ends [showing] only: the screen that took its place may already show, the same conversation too. */
    fun hide(showing: Showing) {
        synchronized(screens) { screens.remove(showing) }
    }

    fun shownIn(workspaceId: String): OnScreen? =
        synchronized(screens) { screens.lastOrNull() }?.takeIf { it.workspaceId == workspaceId }?.conversation
}
