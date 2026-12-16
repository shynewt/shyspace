package dev.shynewt.shyspace.notices

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.SystemClock
import android.util.Log
import dev.shynewt.shyspace.ShyspaceApplication
import dev.shynewt.shyspace.core.coreCall
import kotlinx.coroutines.launch

/** Hears that a message's notification was swiped away, so the core never shows that message again. */
class NotificationSwipes : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val swiped = ShyNotifications.swipedBy(intent, SystemClock.elapsedRealtime()) ?: return
        val app = context.applicationContext as ShyspaceApplication
        val pending = goAsync()
        app.background.launch {
            try {
                coreCall({ reason -> Log.w(NOTICES_LOG_TAG, "noting a swiped notification failed: $reason") }) {
                    app.noticeHandling.swiped(swiped)
                }
            } finally {
                pending.finish()
            }
        }
    }
}
