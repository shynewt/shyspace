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
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.sync.Mutex
import uniffi.shy_core.Change
import uniffi.shy_core.Channel
import uniffi.shy_core.Member
import uniffi.shy_core.Message
import uniffi.shy_core.NotifyLevel
import uniffi.shy_ffi.ShyWorkspace
import uniffi.shy_core.Management
import uniffi.shy_core.ChannelKind

data class ChannelState(
    /** Newest first, as the list shows them from the bottom up. */
    val messages: List<Message> = emptyList(),
    /** Each message's text as shown, by id: app links named, no markdown marks, lines and list items kept. */
    val plainTexts: Map<String, String> = emptyMap(),
    val isLoading: Boolean = true,
    /** Whether older messages may be left to load: the last load came back full. */
    val hasOlder: Boolean = false,
    val isLoadingOlder: Boolean = false,
    /** A linked phone that can read here but not send until the workspace adds it. */
    val isReadingOnly: Boolean = false,
    val writeGate: WriteGate = WriteGate.OPEN,
    /** Who's in it, for a private channel you're in; null otherwise. */
    val channelMembers: ChannelMembers? = null,
    val syncLine: SyncLine? = null,
    /** The channel as the core knows it, and the workspace's people, to title it; null until loaded or if it's gone. */
    val channel: Channel? = null,
    val people: List<Member> = emptyList(),
    val error: String? = null,
) {
    /** A message's plain text, or its own where none is known (screens drawn without a core). */
    fun textOf(message: Message): String = plainTexts[message.id] ?: message.text
}

/** One channel's latest messages, kept current, and sending into it. */
class ChannelViewModel(
    private val core: ShyCore,
    workspaceId: String,
    private val channelId: String,
) : ViewModel() {
    private val mutableState = MutableStateFlow(ChannelState())
    val state: StateFlow<ChannelState> = mutableState.asStateFlow()
    // Released when the screen goes: the core needs every handle gone to swap a phone's key when linking.
    private val followed = WorkspaceHandle(core, workspaceId, ::showError).also(::addCloseable)
    private val syncRetry = SyncRetry()

    /** How many of the newest messages to show; loading older ones raises it a page at a time. */
    private var shownLimit = PAGE
    private val reloading = Mutex()

    init {
        viewModelScope.launch { follow() }
    }

    /** Sends [text], trimmed; false when there was nothing to send or sending failed. */
    suspend fun send(text: String): Boolean {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return false
        return followed.withWorkspace { workspace -> coreCall(::showError) { workspace.sendMessage(channelId, trimmed, null) } != null } ?: false
    }

    /** Replaces a message's text with [text], trimmed; false when it's blank or the edit failed. */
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

    /** Which new messages in this channel alert you, on this phone. */
    fun setNotifyLevel(level: NotifyLevel) {
        viewModelScope.launch {
            followed.withWorkspace { workspace -> coreCall(::showError) { workspace.setNotifyLevel(channelId, level) } }
        }
    }

    /** Loads the page of messages just older than the oldest shown. */
    fun loadOlder() {
        val current = mutableState.value
        if (!current.hasOlder || current.isLoadingOlder) return
        mutableState.update { it.copy(isLoadingOlder = true) }
        shownLimit += PAGE
        viewModelScope.launch {
            followed.withWorkspace { workspace -> reload(workspace) }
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

    /** You saw [message], the newest: the channel is read up to it. */
    fun markSeen(message: String) {
        viewModelScope.launch {
            followed.withWorkspace { workspace -> coreCall(::showError) { workspace.markRead(channelId, message) } }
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

    /**
     * Shows the newest [shownLimit] messages. The only writer of the list, one at a time, so a
     * change arriving while older ones load can neither drop the page nor leave a gap.
     */
    private suspend fun reload(workspace: ShyWorkspace) = reloading.withLock {
        val limit = shownLimit
        val messages = coreCall(::showError) { workspace.messages(channelId, null, limit) }
        val plain = messages?.let { coreCall(::showError) { workspace.plainTexts(it.map { message -> message.text }) } }
        val around = plain?.let { coreCall(::showError) { loadAround(workspace) } }
        if (messages == null || plain == null || around == null) {
            mutableState.update { it.copy(isLoadingOlder = false) }
            return@withLock
        }
        mutableState.value = ChannelState(
            messages = messages.asReversed(),
            plainTexts = messages.map { it.id }.zip(plain).toMap(),
            isLoading = false,
            // A short load reached the channel's start; one that grew later fills the page again.
            hasOlder = messages.size.toUInt() == limit,
            // Older ones asked for after this load began are still on their way.
            isLoadingOlder = shownLimit > limit,
            isReadingOnly = workspace.isReadingOnly(),
            writeGate = around.writeGate,
            channelMembers = around.members,
            syncLine = around.syncLine,
            channel = around.channel,
            people = around.people,
        )
    }

    /**
     * What's around the messages: whether you can write, what stands in the way of syncing, and for a
     * private channel you're in, who's in it.
     */
    private suspend fun loadAround(workspace: ShyWorkspace): Around {
        val channel = workspace.channels().find { it.id == channelId }
        val people = workspace.members()
        val removal = workspace.removal()
        val gate = writeGate(channel, people, removal)
        val syncLine = syncRetry.shown(workspace.syncLine(people, removal))
        if (channel?.kind != ChannelKind.PRIVATE || !channel.isMember) return Around(channel, people, gate, syncLine, members = null)
        val members = workspace.privateMembers(channelId)
        val devices = if (members.management is Management.Elsewhere) workspace.myDevices() else emptyList()
        return Around(channel, people, gate, syncLine, ChannelMembers(members, people, devices))
    }

    private data class Around(
        val channel: Channel?,
        val people: List<Member>,
        val writeGate: WriteGate,
        val syncLine: SyncLine?,
        val members: ChannelMembers?,
    )

    private fun showError(reason: String) {
        mutableState.update { it.copy(isLoading = false, error = reason) }
    }

    private companion object {
        const val PAGE = 50u
    }
}
