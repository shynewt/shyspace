package dev.shynewt.shyspace

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import dev.shynewt.shyspace.features.notices.NoticeScreens
import dev.shynewt.shyspace.features.notices.askForBatteryExemption
import dev.shynewt.shyspace.features.notices.openNotificationSettings
import dev.shynewt.shyspace.features.notices.openNtfyInstall
import dev.shynewt.shyspace.features.settings.HideScreenContent
import dev.shynewt.shyspace.notices.OpenedConversation
import dev.shynewt.shyspace.notices.ShyNotifications
import dev.shynewt.shyspace.ui.theme.ShyTheme
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val app get() = application as ShyspaceApplication

    private val opening = MutableStateFlow<OpenedConversation?>(null)

    private val askToNotify = registerForActivityResult(ActivityResultContracts.RequestPermission()) { app.refreshNotices() }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        lifecycle.addObserver(GoesOnlineWhenShown(app::goOnline))
        // Before the first frame too, not only once composition runs.
        if (app.settings.hidesScreenContent.value) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        // The switch only changes on a screen here, so following it while this lives is enough.
        lifecycleScope.launch { app.notifications.followTextHiding() }
        if (savedInstanceState == null) opening.value = ShyNotifications.openedBy(intent)
        val notices = NoticeScreens(
            status = app.pushSetup.status,
            isNtfyCardPutAway = app.noticeSettings.isNtfyCardPutAway,
            onPutNtfyCardAway = { app.background.launch { app.noticeSettings.putNtfyCardAway() } },
            onGetNtfy = { openNtfyInstall(this) },
            onOpenNotificationSettings = { openNotificationSettings(this) },
            onGetSooner = { askForBatteryExemption(this) },
            onWorkspacesChanged = app::refreshNotices,
            opening = opening,
            onOpeningHandled = { opening.value = null },
            onConversationOpened = app.notifications::clearConversation,
            onScreen = app.conversationOnScreen,
        )
        setContent {
            val hidesScreenContent by app.settings.hidesScreenContent.collectAsStateWithLifecycle()
            HideScreenContent(hidesScreenContent)
            ShyTheme {
                ShyspaceNavigation(core = app.core, removals = app.removals, settings = app.settings, linkKeeper = app.linkKeeper, notices = notices)
            }
        }
        askToNotifyOnceThereIsAWorkspace()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        ShyNotifications.openedBy(intent)?.let { opening.value = it }
    }

    /** At each start, and back from installing ntfy or changing Android's settings. */
    override fun onResume() {
        super.onResume()
        app.refreshNotices()
    }


    /** Android's question, once: right when there is someone who could write to this phone. */
    private fun askToNotifyOnceThereIsAWorkspace() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        lifecycleScope.launch {
            app.pushSetup.status.filterNotNull().first()
            val isAllowed = ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED
            if (isAllowed || app.noticeSettings.hasAskedToNotify()) return@launch
            app.noticeSettings.noteAskedToNotify()
            askToNotify.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }
}
