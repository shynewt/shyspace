package dev.shynewt.shyspace.notices

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ConversationOnScreenTest {
    private val general = OpenedConversation("acme", "general")

    @Test
    fun aConversationIsOnScreenInItsOwnWorkspaceUntilItsScreenHides() {
        val onScreen = ConversationOnScreen()

        val showing = onScreen.show(general)

        assertEquals("general", onScreen.channelIn("acme"))
        assertNull(onScreen.channelIn("globex"))
        onScreen.hide(showing)
        assertNull(onScreen.channelIn("acme"))
    }

    @Test
    fun aScreenThatHidesAfterTheNextOneShowedLeavesThatOneOnScreen() {
        val onScreen = ConversationOnScreen()
        val channel = onScreen.show(general)

        onScreen.show(general)
        onScreen.hide(channel)

        assertEquals("its thread is still in front", "general", onScreen.channelIn("acme"))
    }
}
