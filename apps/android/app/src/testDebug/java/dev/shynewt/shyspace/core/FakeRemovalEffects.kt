package dev.shynewt.shyspace.core

import java.util.concurrent.CopyOnWriteArrayList
import uniffi.shy_core.RemovalNote

/** What [Removals] asked of the rest of the app, in order. */
class FakeRemovalEffects : RemovalEffects {
    val asked = CopyOnWriteArrayList<String>()

    override suspend fun clearNotifications(workspaceId: String) {
        asked += "clear $workspaceId"
    }

    override suspend fun notify(note: RemovalNote) {
        asked += "notify ${note.workspaceId}"
    }

    override fun stopNotifying(workspaceId: String) {
        asked += "stop notifying $workspaceId"
    }

    override suspend fun forgetErased() {
        asked += "forget erased"
    }
}

fun testRemovals(core: ShyCore, effects: RemovalEffects = FakeRemovalEffects()) = Removals(core, effects, onFailure = { error(it) })
