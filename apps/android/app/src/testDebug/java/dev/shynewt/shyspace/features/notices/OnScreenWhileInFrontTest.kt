package dev.shynewt.shyspace.features.notices

import androidx.activity.ComponentActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.shynewt.shyspace.notices.ConversationOnScreen
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.shy_core.OnScreen

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class OnScreenWhileInFrontTest {
    private val general = OnScreen("general", threadRoot = null)

    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()

    private class Screen : LifecycleOwner {
        val registry = LifecycleRegistry.createUnsafe(this).apply { currentState = Lifecycle.State.RESUMED }
        override val lifecycle: Lifecycle get() = registry
    }

    @Test
    fun aConversationIsOnScreenOnlyWhileItsScreenIsInFront() {
        val onScreen = ConversationOnScreen()
        val screen = Screen()
        var isShown by mutableStateOf(true)
        compose.setContent {
            CompositionLocalProvider(LocalLifecycleOwner provides screen) {
                if (isShown) OnScreenWhileInFront("acme", general, onScreen)
            }
        }
        compose.waitForIdle()
        assertEquals(general, onScreen.shownIn("acme"))

        compose.runOnIdle { screen.registry.currentState = Lifecycle.State.STARTED }
        assertNull("behind another app", onScreen.shownIn("acme"))
        compose.runOnIdle { screen.registry.currentState = Lifecycle.State.RESUMED }
        assertEquals(general, onScreen.shownIn("acme"))

        isShown = false
        compose.waitForIdle()
        assertNull("its screen gone", onScreen.shownIn("acme"))
    }
}
