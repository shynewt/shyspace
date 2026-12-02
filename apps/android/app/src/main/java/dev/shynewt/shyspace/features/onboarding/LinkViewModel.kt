package dev.shynewt.shyspace.features.onboarding

import android.util.Log
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.shynewt.shyspace.core.coreCall
import uniffi.shy_ffi.ShyException
import dev.shynewt.shyspace.core.reason
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** Linking this phone, from the code to reading: each step of [PhoneLinking] in turn. */
class LinkViewModel(
    private val linking: PhoneLinking,
    private val takingLongAfterMillis: Long = TAKING_LONG_MILLIS,
) : ViewModel() {
    private val mutableStep = MutableStateFlow<LinkStep>(LinkStep.EnterCode())
    val step: StateFlow<LinkStep> = mutableStep.asStateFlow()
    private var hasResumed = false

    /** The code field changed: a code is taken as soon as it's whole, typed or pasted. */
    fun codeChanged(text: String) {
        if (mutableStep.value !is LinkStep.EnterCode || !isWholeCode(text)) return
        begin(text)
    }

    /** A code was handed in (pasted, scanned, or typed and Done): taken, or the core says why not. */
    fun codeSubmitted(text: String) {
        if (mutableStep.value !is LinkStep.EnterCode) return
        try {
            linking.readLinkCode(text)
        } catch (problem: ShyException) {
            mutableStep.value = LinkStep.EnterCode(problem = problem.reason())
            return
        }
        begin(text)
    }

    /**
     * Picks up a link a restart interrupted, still waiting for its hand-over; once, as the screen
     * asks again each time it's rebuilt.
     */
    fun resume() {
        if (hasResumed || mutableStep.value !is LinkStep.EnterCode) return
        hasResumed = true
        connect()
        viewModelScope.launch { followResumed() }
    }

    /** After the link ended: back to entering a code. */
    fun startAgain() {
        if (mutableStep.value !is LinkStep.Ended) return
        mutableStep.value = LinkStep.EnterCode()
    }

    /**
     * The person left the link screen part way: the link stops for good, and nothing is kept. The
     * core stops a running step itself, which then ends here as usual. Only for leaving the
     * screen: closing the app keeps the link, to pick up at the next start.
     */
    suspend fun stop(): StopOutcome? {
        val step = mutableStep.value
        if (step !is LinkStep.Connecting && step !is LinkStep.Checking) return null
        // The screen is closing, so a failure can only go to the log.
        return coreCall({ reason -> Log.w(TAG, "couldn't stop linking: $reason") }) { linking.cancelLink() }
    }

    /** Whether [text] is a whole link code that hasn't run out, as the core reads it. */
    fun isWholeCode(text: String): Boolean = try {
        linking.readLinkCode(text)
        true
    } catch (_: ShyException) {
        false
    }

    private fun begin(code: String) {
        connect()
        viewModelScope.launch { link(code) }
    }

    /** Shows the wait for the other device's answer, and after a while that it's taking long. */
    private fun connect() {
        val connecting = LinkStep.Connecting()
        mutableStep.value = connecting
        viewModelScope.launch {
            delay(takingLongAfterMillis)
            // By identity: a later link's wait, equal but new, keeps its own time.
            mutableStep.update { step -> if (step === connecting) LinkStep.Connecting(isTakingLong = true) else step }
        }
    }

    private suspend fun link(code: String) {
        // The code read as whole, so a failure from here on is the link ending.
        val check = coreCall(::end) { linking.beginLink(code) } ?: return
        if (check is LinkCheck.ShowNumber) mutableStep.value = LinkStep.Checking(check.code)
        awaitHandover()
    }

    /** Asks the core where a resumed link stands until it has a number or is confirmed, then waits for the hand-over. */
    private suspend fun followResumed() {
        var check = coreCall(::end) { linking.recheckLink() } ?: return
        while (check == RestartCheck.NotYet || check == RestartCheck.Unreachable) {
            if (check == RestartCheck.Unreachable) {
                mutableStep.update { step -> if (step is LinkStep.Connecting) LinkStep.Connecting(isTakingLong = true) else step }
            }
            delay(RECHECK_MILLIS)
            check = coreCall(::end) { linking.recheckLink() } ?: return
        }
        if (check is RestartCheck.ShowNumber) mutableStep.value = LinkStep.Checking(check.code)
        awaitHandover()
    }

    private suspend fun awaitHandover() {
        val workspaceId = coreCall(::end) { linking.waitForLinkHandover() } ?: return
        mutableStep.value = LinkStep.Reading(workspaceId)
    }

    private fun end(reason: String) {
        mutableStep.value = LinkStep.Ended(reason)
    }

    private companion object {
        const val TAG = "LinkViewModel"

        /** How often to ask again while the other device hasn't opened the request. */
        const val RECHECK_MILLIS = 3_000L

        /** How long an answer may take before the screen says it's taking long. */
        const val TAKING_LONG_MILLIS = 15_000L
    }
}
