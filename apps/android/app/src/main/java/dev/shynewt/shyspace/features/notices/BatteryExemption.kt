package dev.shynewt.shyspace.features.notices

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.os.PowerManager
import android.provider.Settings
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.core.net.toUri
import androidx.lifecycle.compose.LifecycleResumeEffect

/**
 * Whether Android's battery optimization leaves this app out. Without push, Doze holds the background check back for
 * hours on an idle phone; an exempt app's jobs aren't deferred, so the check comes about every 15 minutes.
 */
fun isExemptFromBatteryOptimization(context: Context): Boolean =
    context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)

/** Android's own question for this app, else its list of apps to leave out where a phone lacks the question. */
fun askForBatteryExemption(context: Context) {
    val question = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, "package:${context.packageName}".toUri())
    try {
        context.startActivity(question.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    } catch (noQuestion: ActivityNotFoundException) {
        context.startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }
}

/** [isExemptFromBatteryOptimization], read again each time the screen comes back, as after Android's question. */
@Composable
fun rememberIsExemptFromBatteryOptimization(): Boolean {
    val context = LocalContext.current
    var isExempt by remember { mutableStateOf(isExemptFromBatteryOptimization(context)) }
    LifecycleResumeEffect(context) {
        isExempt = isExemptFromBatteryOptimization(context)
        onPauseOrDispose {}
    }
    return isExempt
}
