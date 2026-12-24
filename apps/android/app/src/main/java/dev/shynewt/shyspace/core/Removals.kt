package dev.shynewt.shyspace.core

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.shy_core.RemovalNote

/** What the rest of the app does when a workspace is hidden or deleted here. */
interface RemovalEffects {
    /** Takes away the notifications of [workspaceId], and the notices kept for it. */
    suspend fun clearNotifications(workspaceId: String)

    /** Says in a notification that a workspace was deleted here, as no screen is there to. */
    suspend fun notify(note: RemovalNote)

    /** Takes that notification away: the person read it on a screen. */
    fun stopNotifying(workspaceId: String)

    /** Lets go of what the app kept for the workspaces just deleted, such as their push registrations. */
    suspend fun forgetErased()
}

/**
 * What a removal does on this phone, for the whole app. A workspace the admin removed the phone from is deleted here
 * once the phone followed that, leaving a note to show until it's dismissed. One the phone only looks removed from is
 * hidden and kept. The core tells which is which; this acts on it.
 */
class Removals(private val core: ShyCore, private val effects: RemovalEffects, private val onFailure: (String) -> Unit) {
    private val turn = Mutex()

    /** The notes as last read, to tell new ones apart; null until read once. */
    private var known: List<RemovalNote>? = null
    private val mutableNotes = MutableStateFlow<List<RemovalNote>>(emptyList())

    /** The workspaces deleted here, each until its note is dismissed. */
    val notes: StateFlow<List<RemovalNote>> = mutableNotes.asStateFlow()

    private val mutableHidden = MutableStateFlow<Set<String>>(emptySet())

    /** The workspaces no screen may show anything of: locked, being deleted, or deleted. */
    val hidden: StateFlow<Set<String>> = mutableHidden.asStateFlow()

    /**
     * Acts on what the core says now; call it whenever that may have changed. A workspace to delete is hidden first, so
     * its screens let go of it. A failure is reported, and what's left to delete is finished at the next start.
     */
    suspend fun update() {
        val added = turn.withLock {
            val before = known ?: coreCall(onFailure) { core.app.removalNotes() } ?: return
            hide(before)
            coreCall(onFailure) { core.app.eraseRemoved() }
            val after = coreCall(onFailure) { core.app.removalNotes() } ?: return
            show(after)
            hide(after)
            after - before.toSet()
        }
        if (added.isEmpty()) return
        // Screens collect the notes only while they are visible.
        if (mutableNotes.subscriptionCount.value == 0) added.forEach { effects.notify(it) }
        // Last: with no workspace left it stops the background checks, and with them the one this may run in.
        coreCall(onFailure) { effects.forgetErased() }
    }

    /** The person read the note about [workspaceId]. If that can't be saved, it shows again at the next start. */
    suspend fun dismiss(workspaceId: String) {
        mutableNotes.update { notes -> notes.filterNot { it.workspaceId == workspaceId } }
        effects.stopNotifying(workspaceId)
        turn.withLock {
            coreCall(onFailure) { core.app.dismissRemovalNote(workspaceId) }
            coreCall(onFailure) { core.app.removalNotes() }?.let(::show)
        }
    }

    private fun show(notes: List<RemovalNote>) {
        // An update that read a note just before it was dismissed mustn't bring it back.
        if (notes == known) return
        known = notes
        mutableNotes.value = notes
    }

    private suspend fun hide(erased: List<RemovalNote>) {
        val toHide = coreCall(onFailure) { hiddenOnes() + erased.map { it.workspaceId } } ?: return
        val newlyHidden = toHide - mutableHidden.value
        mutableHidden.value = toHide
        newlyHidden.forEach { effects.clearNotifications(it) }
    }

    private suspend fun hiddenOnes(): Set<String> = core.app.workspaces().map { it.workspaceId }
        .filter { workspaceId -> core.app.workspace(workspaceId)?.use { it.isHidden() } ?: false }
        .toSet()
}
