package dev.shynewt.shyspace.features.settings

import dev.shynewt.shyspace.MainThreadRule
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DevicesViewModelTest {
    @get:Rule
    val folder = TemporaryFolder()

    @get:Rule
    val mainThread = MainThreadRule()

    @Test
    fun yourOnlyDeviceIsListedAsThisOneAndMayNotBeRemoved() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val devices = mainThread.viewModel { DevicesViewModel(core, acme.workspaceId()) }

        val state = withTimeout(5_000) { devices.state.first { !it.isLoading } }

        assertEquals(1, state.devices.size)
        assertTrue(state.devices.single().isThisDevice)
        assertFalse(state.devices.single().mayRemove)
        assertFalse(state.isReadingOnly)
    }

    @Test
    fun aRemovalTheCoreRefusesSaysWhyAndKeepsTheList() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val devices = mainThread.viewModel { DevicesViewModel(core, acme.workspaceId()) }
        val only = withTimeout(5_000) { devices.state.first { !it.isLoading } }.devices.single()

        devices.remove(only.id)

        val state = withTimeout(5_000) { devices.state.first { it.error != null } }
        assertEquals(only.whyNotRemovable, state.error)
        assertEquals(listOf(only.id), state.devices.map { it.id })
    }

    @Test
    fun removingWithItsLinksIsRefusedTheSameWay() = runBlocking {
        val core = testCore(folder.root)
        val acme = core.createAcme()
        val devices = mainThread.viewModel { DevicesViewModel(core, acme.workspaceId()) }
        val only = withTimeout(5_000) { devices.state.first { !it.isLoading } }.devices.single()

        devices.removeWithItsLinks(only.id)

        val state = withTimeout(5_000) { devices.state.first { it.error != null } }
        assertEquals(listOf(only.id), state.devices.map { it.id })
    }
}
