package dev.shynewt.shyspace

import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import org.junit.Assert.assertEquals
import org.junit.Test

class GoesOnlineWhenShownTest {
    private class Screen : LifecycleOwner {
        val registry = LifecycleRegistry.createUnsafe(this)
        override val lifecycle: Lifecycle get() = registry
    }

    @Test
    fun theWorkspacesGoOnlineEachTimeAScreenShows() {
        val screen = Screen()
        var tries = 0
        screen.registry.addObserver(GoesOnlineWhenShown { tries++ })

        screen.registry.currentState = Lifecycle.State.CREATED
        assertEquals("not before it shows", 0, tries)
        screen.registry.currentState = Lifecycle.State.RESUMED
        screen.registry.currentState = Lifecycle.State.STARTED
        screen.registry.currentState = Lifecycle.State.RESUMED

        assertEquals("again when it comes back, so a failed try goes again", 2, tries)
    }
}
