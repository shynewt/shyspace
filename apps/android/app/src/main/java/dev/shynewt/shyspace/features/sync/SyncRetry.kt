package dev.shynewt.shyspace.features.sync

import dev.shynewt.shyspace.core.coreCall
import uniffi.shy_core.Change

/**
 * Try again on a lasting sync problem, for a screen's ViewModel: asks the core for a pass now, and shows the problem as
 * being tried again until a pass ends, the one asked for or one already running. When no pass will come, the problem
 * says why instead.
 */
internal class SyncRetry {
    private sealed interface Attempt {
        data object Trying : Attempt

        data class Refused(val reason: String) : Attempt
    }

    @Volatile
    private var attempt: Attempt? = null

    /** Asks for a pass through [tryAgain]; [onShownChanged] runs each time what [shown] gives may have changed. */
    suspend fun start(tryAgain: suspend () -> Unit, onShownChanged: () -> Unit) {
        // Shown first: the pass may end before tryAgain returns, and its end must end the trying.
        attempt = Attempt.Trying
        onShownChanged()
        coreCall({ reason -> attempt = Attempt.Refused(reason) }, tryAgain)
        onShownChanged()
    }

    /** Ends the attempt once a pass has. */
    fun follow(change: Change) {
        if (change is Change.Sync) attempt = null
    }

    fun shown(line: SyncLine?): SyncLine? {
        if (line !is SyncLine.Problem) return line
        val current = attempt
        return line.copy(isTryingAgain = current == Attempt.Trying, reason = (current as? Attempt.Refused)?.reason ?: line.reason)
    }
}
