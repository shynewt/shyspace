package dev.shynewt.shyspace.notices

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class NoticeInboxTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val acme = "a1b2c3d4e5f60718"
    private val other = "0f1e2d3c4b5a6978"

    @Test
    fun noticesStayUntilRemovedOldestFirstAndApartPerWorkspace() {
        val inbox = NoticeInbox(folder.root)
        inbox.addArrived(acme, byteArrayOf(1))
        inbox.addArrived(acme, byteArrayOf(2))
        inbox.addArrived(other, byteArrayOf(3))
        inbox.addWaiting(acme, byteArrayOf(4))

        val arrived = inbox.arrived(acme)

        assertEquals(listOf(1, 2), arrived.map { it.wire.single().toInt() })
        assertEquals(listOf(4), inbox.waiting(acme).map { it.wire.single().toInt() })
        inbox.remove(arrived.take(1))
        assertEquals(listOf(2), NoticeInbox(folder.root).arrived(acme).map { it.wire.single().toInt() })
        assertEquals(listOf(3), inbox.arrived(other).map { it.wire.single().toInt() })
    }

    @Test
    fun aNoticeCutOffWhileWritingIsNeverRead() {
        val inbox = NoticeInbox(folder.root)
        inbox.addArrived(acme, byteArrayOf(1))
        folder.root.resolve("arrived/$acme/00000000000000000001-cut.partial").writeBytes(byteArrayOf(9))

        assertEquals(listOf(1), inbox.arrived(acme).map { it.wire.single().toInt() })
    }

    @Test
    fun anIdThatIsntAWorkspacesNeverNamesAFolder() {
        val inbox = NoticeInbox(folder.root)

        for (name in listOf("../escape", "", "A1")) {
            assertTrue(runCatching { inbox.addArrived(name, byteArrayOf(1)) }.isFailure)
        }
    }

    @Test
    fun aFolderKeepsOnlyItsNewestNotices() {
        val inbox = NoticeInbox(folder.root)

        repeat(NoticeInbox.MAX_KEPT + 1) { inbox.addArrived(acme, byteArrayOf(it.toByte())) }

        assertEquals((1..NoticeInbox.MAX_KEPT).toList(), inbox.arrived(acme).map { it.wire.single().toInt() })
    }

    @Test
    fun aNoticeKeptMoreThanADayIsLetGo() {
        var now = 1_000_000L
        val inbox = NoticeInbox(folder.root, clock = { now })
        inbox.addArrived(acme, byteArrayOf(1))
        inbox.addWaiting(acme, byteArrayOf(2))

        now += 24 * 60 * 60 * 1000L + 60_000
        inbox.addWaiting(acme, byteArrayOf(3))

        assertTrue(inbox.arrived(acme).isEmpty())
        assertEquals(listOf(3), inbox.waiting(acme).map { it.wire.single().toInt() })
        assertEquals(listOf("one file left"), folder.root.resolve("waiting/$acme").list()?.map { "one file left" })
    }

    @Test
    fun clearingAWorkspaceLetsGoOfAllItKeptAndNothingElse() {
        val inbox = NoticeInbox(folder.root)
        inbox.addArrived(acme, byteArrayOf(1))
        inbox.addWaiting(acme, byteArrayOf(2))
        inbox.addWaiting(other, byteArrayOf(3))
        assertEquals(setOf(acme, other), inbox.workspaces())

        inbox.clear(acme)

        assertTrue(inbox.arrived(acme).isEmpty() && inbox.waiting(acme).isEmpty())
        assertEquals(listOf(3), inbox.waiting(other).map { it.wire.single().toInt() })
        assertEquals(setOf(other), inbox.workspaces())
    }
}
