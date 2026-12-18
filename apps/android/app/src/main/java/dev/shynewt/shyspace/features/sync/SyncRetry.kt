package dev.shynewt.shyspace.features.sync

import java.util.concurrent.atomic.AtomicBoolean
import uniffi.shy_core.Change

/**
 * Try again on a lasting sync problem, for a screen's ViewModel: asks the core for a pass now, and shows the problem as
 * being tried again until a pass ends, the one asked for or one already running. With nothing to run the pass (the
 * phone couldn't go online), it isn't shown as tried again: no pass would end it.
 */
internal class SyncRetry {
    private val isTrying = AtomicBoolean(false)

    /** Asks for a pass through [checkNow], which says whether a loop will run it. */
    fun start(checkNow: () -> Boolean) {
        // Shown first: the pass may end before checkNow returns, and its end must end the trying.
        isTrying.set(true)
        if (!checkNow()) isTrying.set(false)
    }

    /** Ends the trying once a pass has. */
    fun follow(change: Change) {
        if (change is Change.Sync) isTrying.set(false)
    }

    fun shown(line: SyncLine?): SyncLine? = if (line is SyncLine.Problem && isTrying.get()) line.copy(isTryingAgain = true) else line
}
