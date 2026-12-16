package dev.shynewt.shyspace.notices

import android.util.Log
import dev.shynewt.shyspace.ShyspaceApplication
import dev.shynewt.shyspace.core.coreCall
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/**
 * Where the distributor delivers. Each call only hands over and returns: the connector holds the
 * phone awake for a few seconds, and the work it starts keeps it awake for the rest.
 */
class NoticeReceiver : PushService() {
    private val app get() = application as ShyspaceApplication

    override fun onMessage(message: PushMessage, instance: String) = handOver("a push") {
        app.noticeIntake.arrived(instance, message.content, message.decrypted)
    }

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) = handOver("a new endpoint") {
        app.pushSetup.onNewEndpoint(instance, endpoint.url, endpoint.pubKeySet?.pubKey, endpoint.pubKeySet?.auth)
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) = handOver("a refused registration") {
        app.pushSetup.onFailed(instance)
    }

    override fun onUnregistered(instance: String) = handOver("an ended registration") { app.pushSetup.onFailed(instance) }

    /** A failure in the core is logged; uncaught in the app's background scope, it would end the app. */
    private fun handOver(what: String, work: suspend () -> Unit) {
        app.background.launch { coreCall({ reason -> Log.w(NOTICES_LOG_TAG, "handling $what failed: $reason") }) { work() } }
    }
}
