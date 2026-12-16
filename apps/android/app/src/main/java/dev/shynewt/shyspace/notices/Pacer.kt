package dev.shynewt.shyspace.notices

import android.os.SystemClock
import kotlinx.coroutines.delay
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Runs actions one at a time, each starting at least [gapMs] after the last one ended, by [clock]. */
class Pacer(private val gapMs: Long, private val clock: () -> Long = SystemClock::elapsedRealtime) {
    private val turn = Mutex()
    private var lastEndedMs: Long? = null

    suspend fun <T> paced(action: () -> T): T = turn.withLock {
        lastEndedMs?.let { lastEnded -> delay(lastEnded + gapMs - clock()) }
        try {
            action()
        } finally {
            lastEndedMs = clock()
        }
    }
}
