package dev.shynewt.shyspace.features.home

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.core.Removals
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.removal
import dev.shynewt.shyspace.core.WorkspaceHandle
import dev.shynewt.shyspace.core.coreCall
import dev.shynewt.shyspace.core.isHidden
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
        /** Set when this phone was removed by a version that kept its copy. */
        val removal: Removal? = null,
        val syncLine: SyncLine? = null,
    ) : HomeState

    /**
     * This phone may have been removed from the workspace, so nothing of it shows until a sync works. [others] are the
     * workspaces that can be opened instead.
     */
    data class Locked(
        val workspaceId: String,
        val workspaceName: String,
        val check: LockCheck = LockCheck.NotAsked,
        val others: List<WorkspaceItem> = emptyList(),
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

/** How asking a locked workspace again whether this phone is still in it went. */
sealed interface LockCheck {
    data object NotAsked : LockCheck

    data object Running : LockCheck

    /** The workspace turned this phone away again. */
    data object StillRefused : LockCheck

    /** No answer, for [reason]. */
    data class Failed(val reason: String) : LockCheck
}

/** A workspace on this phone that couldn't open. */
data class Removable(val workspaceId: String, val name: String)

/** One workspace of the device and its channels, kept current: the first, until another is chosen. */
class HomeViewModel(private val core: ShyCore, private val removals: Removals) : ViewModel() {
    private val mutableState = MutableStateFlow<HomeState>(HomeState.Loading)
    val state: StateFlow<HomeState> = mutableState.asStateFlow()
    /** The handle on the workspace shown, released when another replaces it or Home ends. */
    private var shown: WorkspaceHandle? = null
    /** Keeps the shown workspace current; stopped before its handle is released. */
    private var showing: Job? = null
    private val syncRetry = SyncRetry()
    /** The workspace opened from a locked one's screen, by id. */
    private var chosen: String? = null
    /** How the last check of the locked workspace shown went. */
    private var lockCheck: LockCheck = LockCheck.NotAsked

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
                syncRetry.start(workspace::tryAgain) {
                    mutableState.update { state -> if (state is HomeState.Ready) state.copy(syncLine = syncRetry.shown(state.syncLine)) else state }
                }
            }
        }
    }

    /** Opens this phone's workspaces again, after they failed to. */
    fun retry() {
        mutableState.value = HomeState.Loading
        viewModelScope.launch { open() }
    }

    /** Shows [workspaceId] instead of the locked one. */
    fun openWorkspace(workspaceId: String) {
        chosen = workspaceId
        lockCheck = LockCheck.NotAsked
        viewModelScope.launch { open() }
    }

    /**
     * Asks the locked workspace again whether this phone is still in it: opens it anew and syncs it once. If that
     * works, it shows again. [onReopened] runs after, as what followed the workspace follows its old instance.
     */
    fun checkAgain(onReopened: () -> Unit) {
        val locked = mutableState.value as? HomeState.Locked ?: return
        if (locked.check == LockCheck.Running) return
        // The core opens anew only a workspace nothing holds open.
        stopShowing()
        mutableState.value = locked.copy(check = LockCheck.Running)
        viewModelScope.launch {
            lockCheck = askAgain(locked.workspaceId)
            open()
            onReopened()
        }
    }

    private suspend fun askAgain(workspaceId: String): LockCheck {
        var failure: LockCheck = LockCheck.NotAsked
        val answer = coreCall({ reason -> failure = LockCheck.Failed(reason) }) {
            core.app.reopen(workspaceId)
            core.app.workspace(workspaceId)?.use { workspace ->
                workspace.syncOnce(LOCK_CHECK_MS)
                when {
                    !workspace.isLocked() -> LockCheck.NotAsked
                    workspace.isLikelyRemoved() -> LockCheck.StillRefused
                    else -> LockCheck.Failed(workspace.syncProblems().error ?: CHECK_TOOK_TOO_LONG)
                }
            }
        }
        // One that no longer opens has no answer: opening the workspaces next says why.
        return answer ?: failure
    }

    /** The person read that the workspace was deleted from this phone. */
    fun dismissRemoval(workspaceId: String) {
        viewModelScope.launch { removals.dismiss(workspaceId) }
    }

    /**
     * Deletes a workspace that couldn't open or is locked from this phone (its folder and device key), then opens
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
        removals.update()
        // One whose deletion failed stays out of sight until the next start finishes it.
        val listed = coreCall(::fail) { core.app.workspaces().filterNot { isToBeErased(it.workspaceId) } } ?: return
        val toShow = workspaceToShow(listed, failures, chosen)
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
        // A removal, or a link that ended with nothing joined, takes the workspace away: load
        // again, and show what's left.
        val handle = WorkspaceHandle(core, workspaceId, onFailure = ::fail, onClosed = ::retry, mayShow = { true })
        shown = handle
        showing = viewModelScope.launch {
            handle.changes().collect { change ->
                syncRetry.follow(change)
                if (change is Change.Channels || change is Change.Messages || change is Change.Members || change is Change.Sync) {
                    handle.withWorkspace { workspace -> showLatest(workspace, failures) }
                }
            }
        }
    }

    private suspend fun isToBeErased(workspaceId: String) = core.app.workspace(workspaceId)?.use { it.isToBeErased() } ?: false

    private suspend fun showLatest(workspace: ShyWorkspace, failures: List<OpenFailure>) {
        val isLocked = workspace.isLocked()
        if (!isLocked) lockCheck = LockCheck.NotAsked
        mutableState.value = coreCall(::fail) {
            when {
                isLocked -> lockedState(workspace)
                // Its removal is the next change to arrive, and takes it off the screen.
                workspace.isToBeErased() -> null
                else -> readyState(workspace, failures)
            }
        } ?: return
    }

    private suspend fun lockedState(workspace: ShyWorkspace): HomeState.Locked {
        val workspaceId = workspace.workspaceId()
        val others = core.app.workspaces().filter { other ->
            other.workspaceId != workspaceId && core.app.workspace(other.workspaceId)?.use { !it.isHidden() } ?: false
        }
        return HomeState.Locked(workspaceId, workspace.name(), lockCheck, others)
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

/** How long Check again waits for an answer. */
private val LOCK_CHECK_MS = 20_000uL

private const val CHECK_TOOK_TOO_LONG = "it took too long. Make sure this phone is online, then try again."

/**
 * The workspace Home opens on: one this phone is still reading, as a link just opened it, or else
 * the [chosen] one, or the first listed. Null when that one failed to open, or there's none.
 */
internal fun workspaceToShow(listed: List<WorkspaceItem>, failures: List<OpenFailure>, chosen: String?): String? {
    val toShow = listed.firstOrNull { it.isReading } ?: listed.firstOrNull { it.workspaceId == chosen } ?: listed.firstOrNull() ?: return null
    return toShow.workspaceId.takeIf { id -> failures.none { it.workspaceId == id } }
}
