package dev.shynewt.shyspace.features.onboarding

import dev.shynewt.shyspace.core.coreCall
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.completeWith
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/**
 * The part of linking that outlives the link screen, for the app's whole life ([scope]): the wait
 * until the workspace adds this phone, which can take a while, and a link a restart interrupted.
 * [onAdded] runs once the workspace has added it.
 */
class LinkKeeper(private val linking: PhoneLinking, private val scope: CoroutineScope, private val onAdded: () -> Unit = {}) {
    private val mutableProblem = MutableStateFlow<String?>(null)

    /** Why the last link ended without this phone being added, in the core's words. */
    val problem: StateFlow<String?> = mutableProblem.asStateFlow()
    private var waiting: Job? = null
    private val hasStartedPickUp = AtomicBoolean(false)
    private val hasHandedOutPickUp = AtomicBoolean(false)
    private val pickedUp = CompletableDeferred<PickedUpLink?>()

    /** After the hand-over: waits here until the workspace adds this phone, and the joined one takes over. */
    fun waitUntilAdded() {
        if (waiting?.isActive == true) return
        mutableProblem.value = null
        waiting = scope.launch {
            coreCall({ reason -> mutableProblem.value = reason }) { linking.waitUntilLinked() } ?: return@launch
            onAdded()
        }
    }

    /**
     * After the workspaces opened: picks up a link a restart interrupted, once in the app's life,
     * and hands it to the first caller to get it back. One reading goes on waiting here; one still
     * waiting for its hand-over is for the link screen to show. The pick-up runs in the app's
     * scope, so a caller cancelled part way (a turned phone rebuilds its screens) doesn't cut it
     * short, and hasn't taken it. Null when there's none, or it was handed out already. A screen
     * restored after Android ended the app comes with a new keeper, and so picks up anew.
     */
    suspend fun takeInterruptedLink(): PickedUpLink? {
        startPickUp()
        val picked = pickedUp.await()
        // A finished Deferred returns without checking that the caller is still wanted.
        currentCoroutineContext().ensureActive()
        return if (hasHandedOutPickUp.compareAndSet(false, true)) picked else null
    }

    /**
     * What the pick-up found, once [takeInterruptedLink] has started it and it has finished. The
     * link screen waits for it, since the core answers its questions about a link only after the
     * link was picked up.
     */
    suspend fun interruptedLink(): PickedUpLink? = pickedUp.await()

    private fun startPickUp() {
        if (!hasStartedPickUp.compareAndSet(false, true)) return
        scope.launch {
            pickedUp.completeWith(
                runCatching {
                    val picked = coreCall({ reason -> mutableProblem.value = reason }) { linking.resumeLink() }
                    if (picked is PickedUpLink.Reading) waitUntilAdded()
                    picked
                },
            )
        }
    }

    /** A new link begins: why the last one ended no longer matters. */
    fun forgetProblem() {
        mutableProblem.value = null
    }
}
