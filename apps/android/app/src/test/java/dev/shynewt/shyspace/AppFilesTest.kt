package dev.shynewt.shyspace

import org.junit.Assert.assertEquals
import org.junit.Test

class AppFilesTest {
    @Test
    fun theAppsFilesKeepTheirNames() {
        assertEquals("device-keys", AppFiles.DEVICE_KEYS)
        assertEquals("workspaces", AppFiles.WORKSPACES)
        assertEquals("settings.preferences_pb", AppFiles.SETTINGS)
        assertEquals("notices.preferences_pb", AppFiles.NOTICE_SETTINGS)
        assertEquals("notices", AppFiles.NOTICE_INBOX)
        assertEquals("notice-claims.preferences_pb", AppFiles.NOTICE_CLAIMS)
    }
}
