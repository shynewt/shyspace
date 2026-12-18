package dev.shynewt.shyspace.features.notices

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.SegmentedListItem
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.core.net.toUri
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.notices.PushStatus
import dev.shynewt.shyspace.ui.NoticeAction
import dev.shynewt.shyspace.ui.NoticeCard
import dev.shynewt.shyspace.ui.NoticeTone
import dev.shynewt.shyspace.ui.SectionLabel
import dev.shynewt.shyspace.ui.theme.LocalShyColors

/**
 * You › Notifications: how notices reach this phone, the steps that help when they can't (Get them sooner, while
 * battery optimization holds the background check back, and ntfy), and whether notifications leave out what messages
 * say.
 */
@Composable
fun NotificationsSection(
    status: PushStatus,
    onGetNtfy: () -> Unit,
    onOpenSettings: () -> Unit,
    hidesText: Boolean,
    onHidesTextChange: (Boolean) -> Unit,
    isExemptFromBatteryOptimization: Boolean,
    onGetSooner: () -> Unit,
) {
    val isByChecks = status == PushStatus.NO_WAY_TO_PUSH || status == PushStatus.CHECKS_ONLY
    SectionLabel(stringResource(R.string.notifications), modifier = Modifier.padding(start = 16.dp))
    if (isByChecks && !isExemptFromBatteryOptimization) {
        NoticeCard(
            message = stringResource(R.string.notifications_by_checks),
            tone = NoticeTone.INFO,
            modifier = Modifier.padding(vertical = 4.dp),
            actions = { NoticeAction(stringResource(R.string.get_them_sooner), onClick = onGetSooner) },
        )
    } else {
        Text(
            stringResource(
                when (status) {
                    PushStatus.OFF -> R.string.notifications_off
                    PushStatus.BEING_ADDED -> R.string.notifications_being_added
                    PushStatus.NO_WAY_TO_PUSH, PushStatus.CHECKS_ONLY -> R.string.notifications_by_exempt_checks
                    PushStatus.WORKING -> R.string.notifications_working
                },
            ),
            style = MaterialTheme.typography.bodyMedium,
            color = LocalShyColors.current.palette.textMuted,
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
        )
    }
    if (status == PushStatus.OFF) {
        OutlinedButton(onClick = onOpenSettings, modifier = Modifier.padding(horizontal = 16.dp)) {
            Text(stringResource(R.string.open_settings))
        }
    }
    if (status == PushStatus.NO_WAY_TO_PUSH) GetNtfyCard(onGetNtfy = onGetNtfy, onNotNow = null)
    // A setting, not a selection: only the switch shows its state, so the card stays plain.
    SegmentedListItem(
        shapes = ListItemDefaults.segmentedShapes(index = 0, count = 1),
        colors = ListItemDefaults.colors(containerColor = LocalShyColors.current.palette.surface),
        modifier = Modifier.padding(top = 8.dp).toggleable(value = hidesText, role = Role.Switch, onValueChange = onHidesTextChange),
        supportingContent = { Text(stringResource(R.string.hide_notification_text_detail)) },
        trailingContent = { Switch(checked = hidesText, onCheckedChange = null) },
    ) {
        Text(stringResource(R.string.hide_notification_text))
    }
}

/**
 * What to do when no app on the phone can deliver notices: install ntfy. [onNotNow] puts it away
 * where it was offered unasked; Settings keeps it without that button.
 */
@Composable
fun GetNtfyCard(onGetNtfy: () -> Unit, onNotNow: (() -> Unit)?) {
    val colors = LocalShyColors.current.palette
    Card(
        colors = CardDefaults.cardColors(containerColor = colors.surface),
        modifier = Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 8.dp),
    ) {
        Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                stringResource(R.string.get_ntfy_title),
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.semantics { heading() },
            )
            Text(stringResource(R.string.get_ntfy_detail), style = MaterialTheme.typography.bodyMedium, color = colors.textMuted)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = onGetNtfy) { Text(stringResource(R.string.get_ntfy)) }
                if (onNotNow != null) TextButton(onClick = onNotNow) { Text(stringResource(R.string.not_now)) }
            }
        }
    }
}

/** ntfy's page in the phone's app store (F-Droid and Play both answer it), else its site. */
fun openNtfyInstall(context: Context) {
    val store = Intent(Intent.ACTION_VIEW, "market://details?id=io.heckel.ntfy".toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    try {
        context.startActivity(store)
    } catch (noStore: ActivityNotFoundException) {
        context.startActivity(Intent(Intent.ACTION_VIEW, "https://ntfy.sh/".toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }
}

/** This app's page in Android's notification settings. */
fun openNotificationSettings(context: Context) {
    context.startActivity(
        Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
    )
}
