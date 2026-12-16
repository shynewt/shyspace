package dev.shynewt.shyspace

import androidx.activity.ComponentActivity
import androidx.compose.material3.Text
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.navigation3.runtime.entryProvider
import dev.shynewt.shyspace.notices.ConversationOnScreen
import dev.shynewt.shyspace.ui.LastInput
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.shy_core.OnScreen

/** The app's screens say what they show, so a check leaves out only those alerts. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class NavigationOnScreenTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()

    private val onScreen = ConversationOnScreen()
    private val backStack = mutableStateListOf<Route>(Route.Home)

    private fun show() = compose.setContent {
        AppNavDisplay(backStack, LastInput(), onBack = { backStack.removeLastOrNull() }, onScreen) {
            entryProvider {
                entry<Route.Home> { Text("home") }
                entry<Route.Channel> { Text("channel") }
                entry<Route.Thread> { Text("thread") }
            }(it)
        }
    }

    @Test
    fun theChannelScreenSaysItsChannelAndAThreadScreenItsThread() {
        show()
        compose.waitForIdle()
        assertNull("home shows no conversation", onScreen.shownIn("acme"))

        compose.runOnIdle { backStack.add(Route.Channel("acme", "general", "general")) }
        compose.waitForIdle()
        assertEquals(OnScreen("general", threadRoot = null), onScreen.shownIn("acme"))

        compose.runOnIdle { backStack.add(Route.Thread("acme", "general", "plan", "general")) }
        compose.waitForIdle()
        assertEquals(OnScreen("general", threadRoot = "plan"), onScreen.shownIn("acme"))

        compose.runOnIdle { backStack.removeLastOrNull() }
        compose.waitForIdle()
        assertEquals("back in the channel", OnScreen("general", threadRoot = null), onScreen.shownIn("acme"))
    }
}
