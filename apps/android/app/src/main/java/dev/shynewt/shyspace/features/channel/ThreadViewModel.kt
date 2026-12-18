package dev.shynewt.shyspace.features.channel

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.WorkspaceHandle
import dev.shynewt.shyspace.core.coreCall
import dev.shynewt.shyspace.core.removal
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.features.sync.SyncRetry
import dev.shynewt.shyspace.features.sync.syncLine
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import uniffi.shy_core.Change
import uniffi.shy_core.Message
import uniffi.shy_ffi.ShyWorkspace

data class ThreadState(
    /** The message the thread started from. */
    val root: Message? = null,
    /** Its replies, newest first, as the list shows them from the bottom up. */
    val replies: List<Message> = emptyList(),
    /** Each message's text as shown, by id. */
    val plainTexts: Map<String, String> = emptyMap(),
    val isLoading: Boolean = true,
    /** Its first message was deleted, and the thread with it. */
    val isGone: Boolean = false,
    /** A linked phone that can read here but not send until the workspace adds it. */
    val isReadingOnly: Boolean = false,
    val writeGate: WriteGate = WriteGate.OPEN,
    val syncLine: SyncLine? = null,
    val error: String? = null,
) {
    fun textOf(message: Message): String = plainTexts[message.id] ?: message.text
}

/** One thread, kept current, and replying in it. */
class ThreadViewModel(
    private val core: ShyCore,
    workspaceId: String,
    private val channelId: String,
    private val rootId: String,
) : ViewModel() {
    private val mutableState = MutableStateFlow(ThreadState())
    val state: StateFlow<ThreadState> = mutableState.asStateFlow()
    // Released when the screen goes: the core needs every handle gone to swap a phone's key when linking.
    private val followed = WorkspaceHandle(core, workspaceId, ::showError).also(::addCloseable)
    private val syncRetry = SyncRetry()

    init {
        viewModelScope.launch { follow() }
    }

    /** Replies with [text], trimmed; false when there was nothing to send or sending failed. */
    suspend fun reply(text: String): Boolean {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return false
        return followed.withWorkspace { workspace -> coreCall(::showError) { workspace.sendMessage(channelId, trimmed, rootId) } != null } ?: false
    }

    suspend fun edit(message: String, text: String): Boolean {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return false
        return followed.withWorkspace { workspace -> coreCall(::showError) { workspace.editMessage(message, trimmed) } != null } ?: false
    }

    fun react(message: String, emoji: String, active: Boolean) {
        viewModelScope.launch {
            followed.withWorkspace { workspace -> coreCall(::showError) { workspace.react(message, emoji, active) } }
        }
    }

    fun delete(message: String) {
        viewModelScope.launch {
            followed.withWorkspace { workspace -> coreCall(::showError) { workspace.deleteMessage(message) } }
        }
    }

    /** Asks for a sync pass now, for Try again on a lasting sync problem. */
    fun tryAgain() {
        viewModelScope.launch {
            followed.withWorkspace { workspace ->
                syncRetry.start(workspace::checkNow)
                mutableState.update { it.copy(syncLine = syncRetry.shown(it.syncLine)) }
            }
        }
    }

    /** You saw [message], the newest reply: the thread is read up to it. */
    fun markSeen(message: String) {
        viewModelScope.launch {
            followed.withWorkspace { workspace -> coreCall(::showError) { workspace.markThreadRead(rootId, message) } }
        }
    }

    private suspend fun follow() {
        followed.changes().collect { change ->
            syncRetry.follow(change)
            if ((change is Change.Messages && change.channel == channelId) || change is Change.Channels || change is Change.Members || change is Change.Sync || change is Change.Removed) {
                followed.withWorkspace { workspace -> reload(workspace) }
            }
        }
    }

    private suspend fun reload(workspace: ShyWorkspace) {
        var failure: String? = null
        val thread = coreCall({ failure = it }) { workspace.thread(rootId) }
        if (thread == null) {
            val isRootThere = coreCall(::showError) { workspace.linkedMessage(rootId) != null } ?: return
            if (isRootThere) {
                showError(checkNotNull(failure) { "coreCall gives null only after reporting a failure" })
            } else {
                mutableState.value = ThreadState(isLoading = false, isGone = true)
            }
            return
        }
        val plain = coreCall(::showError) { workspace.plainTexts(thread.map { it.text }) } ?: return
        val around = coreCall(::showError) { loadAround(workspace) } ?: return
        mutableState.value = ThreadState(
            root = thread.firstOrNull(),
            replies = thread.drop(1).asReversed(),
            plainTexts = thread.map { it.id }.zip(plain).toMap(),
            isLoading = false,
            isReadingOnly = workspace.isReadingOnly(),
            writeGate = around.writeGate,
            syncLine = around.syncLine,
        )
    }

    private suspend fun loadAround(workspace: ShyWorkspace): Around {
        val members = workspace.members()
        val removal = workspace.removal()
        val gate = writeGate(workspace.channels().find { it.id == channelId }, members, removal)
        return Around(gate, syncRetry.shown(workspace.syncLine(members, removal)))
    }

    private data class Around(val writeGate: WriteGate, val syncLine: SyncLine?)

    private fun showError(reason: String) {
        mutableState.update { it.copy(isLoading = false, error = reason) }
    }
}
