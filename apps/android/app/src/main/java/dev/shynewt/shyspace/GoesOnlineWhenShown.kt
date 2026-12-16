package dev.shynewt.shyspace

import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner

/**
 * Brings the workspaces online each time a screen shows: a push or a background check opened them
 * offline, and a try that failed goes again.
 */
class GoesOnlineWhenShown(private val goOnline: () -> Unit) : DefaultLifecycleObserver {
    override fun onResume(owner: LifecycleOwner) = goOnline()
}
