package dev.shynewt.shyspace

import dev.shynewt.shyspace.features.onboarding.LinkKeeper
import dev.shynewt.shyspace.features.onboarding.CorePhoneLinking
import android.app.Application
import android.util.Log
import dev.shynewt.shyspace.core.AndroidDeviceKeyStore
import androidx.core.app.NotificationManagerCompat
import androidx.work.WorkManager
import dev.shynewt.shyspace.core.KeystoreSealer
import dev.shynewt.shyspace.core.PlatformTls
import dev.shynewt.shyspace.core.RemovalEffects
import dev.shynewt.shyspace.core.Removals
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.core.coreCall
import dev.shynewt.shyspace.features.settings.AppSettings
import dev.shynewt.shyspace.notices.ARE_NOTICES_SENT
import dev.shynewt.shyspace.notices.AlertsAtOnce
import dev.shynewt.shyspace.notices.ConversationOnScreen
import dev.shynewt.shyspace.notices.NOTICES_LOG_TAG
import dev.shynewt.shyspace.notices.NoticeClaims
import dev.shynewt.shyspace.notices.NoticeHandling
import dev.shynewt.shyspace.notices.NoticeInbox
import dev.shynewt.shyspace.notices.NoticeIntake
import dev.shynewt.shyspace.notices.NoticeSettings
import dev.shynewt.shyspace.notices.NoticeWork
import dev.shynewt.shyspace.notices.PushSetup
import dev.shynewt.shyspace.notices.ShyNotifications
import dev.shynewt.shyspace.notices.UnifiedPushDistributors
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import uniffi.shy_core.Networking
import uniffi.shy_core.RemovalNote
import uniffi.shy_ffi.ShyApp

class ShyspaceApplication : Application() {
    val core: ShyCore by lazy {
        PlatformTls.usePhoneTrustStore(this)
        val keys = AndroidDeviceKeyStore(noBackupFilesDir.resolve(AppFiles.DEVICE_KEYS), KeystoreSealer())
        // Offline until the screens show: a push or a background check has seconds, and
        // shouldn't tell anyone the phone is around.
        ShyCore(ShyApp(noBackupFilesDir.resolve(AppFiles.WORKSPACES).path, keys, Networking.OFFLINE))
    }

    /** Linking this phone, beyond the link screen: the wait to be added, and resuming after a restart. */
    val linkKeeper: LinkKeeper by lazy {
        LinkKeeper(CorePhoneLinking(core.app), CoroutineScope(SupervisorJob() + Dispatchers.Main), onAdded = ::refreshNotices)
    }

    val settings: AppSettings by lazy {
        AppSettings(noBackupFilesDir.resolve(AppFiles.SETTINGS), CoroutineScope(SupervisorJob() + Dispatchers.IO))
    }

    /** Work that outlives the screen that started it, such as handing a push over. */
    val background = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    val notifications: ShyNotifications by lazy {
        ShyNotifications(
            this,
            hidesText = settings.hidesNotificationText,
            claims = NoticeClaims(noBackupFilesDir.resolve(AppFiles.NOTICE_CLAIMS), background),
        )
    }

    val noticeSettings: NoticeSettings by lazy { NoticeSettings(noBackupFilesDir.resolve(AppFiles.NOTICE_SETTINGS), background) }

    private val noticeInbox by lazy { NoticeInbox(noBackupFilesDir.resolve(AppFiles.NOTICE_INBOX)) }

    private val noticeWork by lazy { NoticeWork(WorkManager.getInstance(this)) }

    val noticeIntake: NoticeIntake by lazy { NoticeIntake(noticeSettings, noticeInbox, noticeWork) }

    val conversationOnScreen = ConversationOnScreen()

    val noticeHandling: NoticeHandling by lazy {
        NoticeHandling(
            core,
            noticeInbox,
            notifications,
            noticeWork,
            conversationOnScreen,
            updateRemovals = { removals.update() },
            log = { note -> Log.i(NOTICES_LOG_TAG, note) },
        )
    }

    private val alertsAtOnce by lazy {
        AlertsAtOnce(
            core,
            noticeHandling::showSavedAlerts,
            removals::update,
            background,
            onFailure = { reason -> Log.w(NOTICES_LOG_TAG, "following the workspaces' changes failed: $reason") },
        )
    }

    /** What a removal hides or deletes on this phone, for every screen and background check. */
    val removals: Removals by lazy {
        val effects = object : RemovalEffects {
            override suspend fun clearNotifications(workspaceId: String) = noticeHandling.forgetWorkspace(workspaceId)

            override suspend fun notify(note: RemovalNote) = notifications.showRemoval(note)

            override fun stopNotifying(workspaceId: String) = notifications.clearRemoval(workspaceId)

            override suspend fun forgetErased() = pushSetup.refresh()
        }
        Removals(core, effects, onFailure = { reason -> Log.e(LOG_TAG, "acting on a removal failed: $reason") })
    }

    val pushSetup: PushSetup by lazy {
        PushSetup(
            core,
            noticeSettings,
            UnifiedPushDistributors(this),
            noticeWork,
            noticeHandling,
            label = getString(R.string.app_name),
            areNotificationsEnabled = { NotificationManagerCompat.from(this).areNotificationsEnabled() },
            areNoticesSent = ARE_NOTICES_SENT,
        )
    }

    /** Brings the workspaces online, those open and those opened later. A failure is logged; the next time a screen shows tries again. */
    fun goOnline() {
        background.launch {
            coreCall({ reason -> Log.e(LOG_TAG, "the workspaces couldn't go online: $reason") }) { core.app.goOnline() }
        }
    }

    /**
     * Registers for notices as the workspaces on the phone now need, and shows each one's alerts as
     * they come. A failure in the core is logged; uncaught here, it would end the app.
     */
    fun refreshNotices() {
        background.launch {
            coreCall({ reason -> Log.w(NOTICES_LOG_TAG, "registering for notices failed: $reason") }) { pushSetup.refresh() }
            coreCall({ reason -> Log.w(NOTICES_LOG_TAG, "following alerts failed: $reason") }) { alertsAtOnce.follow() }
        }
    }
}

/** Where the app keeps its data in `noBackupFilesDir`. Renaming one loses that data on every phone. */
internal object AppFiles {
    const val DEVICE_KEYS = "device-keys"
    const val WORKSPACES = "workspaces"
    const val SETTINGS = "settings.preferences_pb"
    const val NOTICE_SETTINGS = "notices.preferences_pb"
    const val NOTICE_INBOX = "notices"
    const val NOTICE_CLAIMS = "notice-claims.preferences_pb"
}

private const val LOG_TAG = "shyspace"
