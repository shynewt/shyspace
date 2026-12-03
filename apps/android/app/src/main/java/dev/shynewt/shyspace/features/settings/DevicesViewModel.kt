package dev.shynewt.shyspace.features.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.WorkspaceHandle
import dev.shynewt.shyspace.core.coreCall
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import uniffi.shy_core.Change
import uniffi.shy_core.DeviceInfo
import uniffi.shy_ffi.ShyWorkspace

data class DevicesState(
    /** This phone first, then your other devices, each saying whether it may be removed from here. */
    val devices: List<DeviceInfo> = emptyList(),
    /** Linked but not yet added: it isn't one of your devices yet, so there's no list. */
    val isReadingOnly: Boolean = false,
    val isLoading: Boolean = true,
    val error: String? = null,
)

/** Your devices in one workspace, kept current, and asking to remove one. */
class DevicesViewModel(core: ShyCore, workspaceId: String) : ViewModel() {
    private val mutableState = MutableStateFlow(DevicesState())
    val state: StateFlow<DevicesState> = mutableState.asStateFlow()
    private val followed = WorkspaceHandle(core, workspaceId, ::showError).also(::addCloseable)

    init {
        viewModelScope.launch {
            followed.changes().collect { change ->
                if (change is Change.Members || change is Change.Sync) followed.withWorkspace { reload(it) }
            }
        }
    }

    /** Asks the admin's app to remove the device [id]; the list shows it as removing once asked. */
    fun remove(id: String) = ask { workspace -> workspace.removeMyDevice(id) }

    /** Asks to remove the device [id] and the devices it linked that are still yours. */
    fun removeWithItsLinks(id: String) = ask { workspace -> workspace.removeMyDeviceAndItsLinks(id) }

    private fun ask(removal: suspend (ShyWorkspace) -> Unit) {
        mutableState.update { it.copy(error = null) }
        viewModelScope.launch {
            followed.withWorkspace { workspace -> coreCall(::showError) { removal(workspace) } }
        }
    }

    private suspend fun reload(workspace: ShyWorkspace) {
        if (workspace.isReadingOnly()) {
            mutableState.value = DevicesState(isReadingOnly = true, isLoading = false)
            return
        }
        val devices = coreCall(::showError) { workspace.myDevices() } ?: return
        mutableState.update { it.copy(devices = devices, isReadingOnly = false, isLoading = false) }
    }

    private fun showError(reason: String) {
        mutableState.update { it.copy(isLoading = false, error = reason) }
    }
}
