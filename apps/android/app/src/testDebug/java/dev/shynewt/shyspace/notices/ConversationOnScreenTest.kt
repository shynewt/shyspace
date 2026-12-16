package dev.shynewt.shyspace.notices

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import uniffi.shy_core.OnScreen

class ConversationOnScreenTest {
    private val general = OnScreen("general", threadRoot = null)
    private val plan = OnScreen("general", threadRoot = "plan")

    @Test
    fun aConversationIsOnScreenInItsOwnWorkspaceUntilItsScreenHides() {
        val onScreen = ConversationOnScreen()

        val showing = onScreen.show("acme", general)

        assertEquals(general, onScreen.shownIn("acme"))
        assertNull(onScreen.shownIn("globex"))
        onScreen.hide(showing)
        assertNull(onScreen.shownIn("acme"))
    }

    @Test
    fun aScreenThatHidesAfterTheNextOneShowedLeavesThatOneOnScreen() {
        val onScreen = ConversationOnScreen()
        val channel = onScreen.show("acme", general)

        onScreen.show("acme", plan)
        onScreen.hide(channel)

        assertEquals("its thread is still in front", plan, onScreen.shownIn("acme"))
    }

    @Test
    fun aScreenShownOverAnotherThatHidesUncoversIt() {
        val onScreen = ConversationOnScreen()
        onScreen.show("acme", plan)
        val covering = onScreen.show("acme", general)
        assertEquals(general, onScreen.shownIn("acme"))

        onScreen.hide(covering)

        assertEquals("a back gesture let go of leaves the thread in front", plan, onScreen.shownIn("acme"))
    }
}
