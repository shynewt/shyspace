package dev.shynewt.shyspace.features.home

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.removal
import dev.shynewt.shyspace.core.WorkspaceHandle
import dev.shynewt.shyspace.core.coreCall
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.features.sync.SyncRetry
import dev.shynewt.shyspace.features.sync.syncLine
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import uniffi.shy_core.Change
import uniffi.shy_core.Channel
import uniffi.shy_core.Member
import uniffi.shy_core.WorkspaceItem
import uniffi.shy_ffi.BucketSettings
import uniffi.shy_core.PrivateAccess
import uniffi.shy_ffi.OpenFailure
import uniffi.shy_ffi.ShyWorkspace

sealed interface HomeState {
    data object Loading : HomeState

    /** Nothing on this phone yet; [createError] says why the last create failed. */
    data class NoWorkspace(val isCreating: Boolean = false, val createError: String? = null) : HomeState

    data class Ready(
        val workspaceId: String,
        val workspaceName: String,
        val channels: List<Channel>,
        /** Everyone in it, for direct messages' names. */
        val members: List<Member> = emptyList(),
        /** Workspaces here that couldn't open, and why. */
        val openFailures: List<OpenFailure>,
        /** Whether this phone has its private channels and direct messages yet. */
        val privateAccess: PrivateAccess = PrivateAccess.READY,
        /** Whether this phone was, or most likely was, removed from the workspace. */
        val removal: Removal? = null,
        val syncLine: SyncLine? = null,
    ) : HomeState

    /**
     * Opening failed. [removable] are the workspaces that couldn't open, which can be removed from
     * this phone; [removeError] says why the last removal failed.
     */
    data class Failed(
        val reason: String,
        val removable: List<Removable> = emptyList(),
        val removeError: String? = null,
    ) : HomeState
}

/** A workspace on this phone that couldn't open. */
data class Removable(val workspaceId: String, val name: String)

/** The device's first workspace and its channels, kept current. */
class HomeViewModel(private val core: ShyCore) : ViewModel() {
    private val mutableState = MutableStateFlow<HomeState>(HomeState.Loading)
    val state: StateFlow<HomeState> = mutableState.asStateFlow()
    /** The handle on the workspace shown, released when another replaces it or Home ends. */
    private var shown: WorkspaceHandle? = null
    /** Keeps the shown workspace current; stopped before its handle is released. */
    private var showing: Job? = null
    private val syncRetry = SyncRetry()

    init {
        viewModelScope.launch { open() }
    }

    /** Creates a workspace on the given bucket, for development builds. */
    fun createWorkspace(workspaceName: String, memberName: String, bucket: BucketSettings) {
        mutableState.value = HomeState.NoWorkspace(isCreating = true)
        viewModelScope.launch {
            val workspace = coreCall({ reason -> mutableState.value = HomeState.NoWorkspace(createError = reason) }) {
                core.app.createWorkspace(workspaceName, memberName, bucket)
            } ?: return@launch
            val workspaceId = workspace.workspaceId()
            workspace.close()
            show(workspaceId, emptyList())
        }
    }

    /** Asks for a sync pass now, for Try again on a lasting sync problem. */
    fun tryAgain() {
        val handle = shown ?: return
        viewModelScope.launch {
            handle.withWorkspace { workspace ->
                syncRetry.start(workspace::checkNow)
                mutableState.update { state -> if (state is HomeState.Ready) state.copy(syncLine = syncRetry.shown(state.syncLine)) else state }
            }
        }
    }

    /** Opens this phone's workspaces again, after they failed to. */
    fun retry() {
        mutableState.value = HomeState.Loading
        viewModelScope.launch { open() }
    }

    /**
     * Deletes a workspace that couldn't open from this phone (its folder and device key), then opens
     * again. Everyone else keeps it. [onRemoved] runs once it's gone.
     */
    fun removeFromDevice(workspaceId: String, onRemoved: () -> Unit) {
        // The core deletes only a workspace nothing holds open.
        stopShowing()
        mutableState.value = HomeState.Loading
        viewModelScope.launch {
            var removeError: String? = null
            val isRemoved = coreCall({ reason -> removeError = reason }) { core.app.leave(workspaceId) } != null
            if (isRemoved) onRemoved()
            open()
            val error = removeError ?: return@launch
            mutableState.value = when (val state = mutableState.value) {
                is HomeState.Failed -> state.copy(removeError = error)
                else -> HomeState.Failed(error)
            }
        }
    }

    private suspend fun open() {
        val failures = coreCall(::fail) { core.app.openAll() } ?: return
        val listed = coreCall(::fail) { core.app.workspaces() } ?: return
        val toShow = workspaceToShow(listed, failures)
        if (toShow == null) {
            mutableState.value = if (failures.isEmpty()) {
                HomeState.NoWorkspace()
            } else {
                val names = listed.associate { it.workspaceId to it.name }
                HomeState.Failed(failures.describe(), failures.map { Removable(it.workspaceId, names[it.workspaceId] ?: it.workspaceId) })
            }
            return
        }
        show(toShow, failures)
    }

    private fun show(workspaceId: String, failures: List<OpenFailure>) {
        stopShowing()
        // A link that ended takes the reading workspace away with nothing joined: load again, and
        // the welcome screen shows the core's reason.
        val handle = WorkspaceHandle(core, workspaceId, onFailure = ::fail, onClosed = ::retry)
        shown = handle
        showing = viewModelScope.launch {
            handle.changes().collect { change ->
                syncRetry.follow(change)
                if (change is Change.Channels || change is Change.Messages || change is Change.Members || change is Change.Sync || change is Change.Removed) {
                    handle.withWorkspace { workspace -> showReady(workspace, failures) }
                }
            }
        }
    }

    private suspend fun showReady(workspace: ShyWorkspace, failures: List<OpenFailure>) {
        mutableState.value = coreCall(::fail) { readyState(workspace, failures) } ?: return
    }

    private suspend fun readyState(workspace: ShyWorkspace, failures: List<OpenFailure>): HomeState.Ready {
        val members = workspace.members()
        val removal = workspace.removal()
        return HomeState.Ready(
            workspaceId = workspace.workspaceId(),
            workspaceName = workspace.name(),
            channels = workspace.channels(),
            members = members,
            openFailures = failures,
            privateAccess = workspace.privateAccess(),
            removal = removal,
            syncLine = syncRetry.shown(workspace.syncLine(members, removal)),
        )
    }

    override fun onCleared() = stopShowing()

    private fun stopShowing() {
        showing?.cancel()
        shown?.close()
        shown = null
    }

    private fun fail(reason: String) {
        mutableState.value = HomeState.Failed(reason)
    }

    private fun List<OpenFailure>.describe() = joinToString("\n") { "${it.workspaceId}: ${it.reason}" }
}

/**
 * The workspace Home opens on: one this phone is still reading, as a link just opened it, or else
 * the first listed. Null when that one failed to open, or there's none.
 */
internal fun workspaceToShow(listed: List<WorkspaceItem>, failures: List<OpenFailure>): String? {
    val chosen = listed.firstOrNull { it.isReading } ?: listed.firstOrNull() ?: return null
    return chosen.workspaceId.takeIf { id -> failures.none { it.workspaceId == id } }
}
