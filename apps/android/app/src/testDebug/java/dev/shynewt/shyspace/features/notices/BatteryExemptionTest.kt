package dev.shynewt.shyspace.features.notices

import android.Manifest
import android.app.Application
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.pm.ResolveInfo
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.core.net.toUri
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.compose.LocalLifecycleOwner
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class BatteryExemptionTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()

    private val app: Application = RuntimeEnvironment.getApplication()

    private class Screen : LifecycleOwner {
        val registry = LifecycleRegistry.createUnsafe(this).apply { currentState = Lifecycle.State.RESUMED }
        override val lifecycle: Lifecycle get() = registry
    }

    private fun setExempt(isExempt: Boolean) =
        shadowOf(app.getSystemService(PowerManager::class.java)).setIgnoringBatteryOptimizations(app.packageName, isExempt)

    @Test
    fun gettingThemSoonerAsksAndroidToLeaveThisAppOutOfBatteryOptimization() {
        askForBatteryExemption(app)

        val asked = shadowOf(app).nextStartedActivity
        assertEquals(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, asked.action)
        assertEquals("package:${app.packageName}".toUri(), asked.data)
    }

    @Test
    fun onAPhoneWithoutThatQuestionItOpensTheListOfAppsToLeaveOut() {
        shadowOf(app).checkActivities(true)
        val appsToLeaveOut = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
        val settings = ResolveInfo().apply { activityInfo = ActivityInfo().apply { packageName = "com.android.settings" } }
        shadowOf(app.packageManager).addResolveInfoForIntent(appsToLeaveOut, settings)

        askForBatteryExemption(app)

        assertEquals(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS, shadowOf(app).nextStartedActivity.action)
    }

    @Test
    fun theAppMayAsk() {
        val requested = app.packageManager.getPackageInfo(app.packageName, PackageManager.GET_PERMISSIONS).requestedPermissions.orEmpty()

        assertTrue(requested.contains(Manifest.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS))
    }

    @Test
    fun theAnswerIsReadAgainWhenTheScreenComesBack() {
        setExempt(false)
        val screen = Screen()
        var isExempt: Boolean? = null
        compose.setContent {
            CompositionLocalProvider(LocalLifecycleOwner provides screen) { isExempt = rememberIsExemptFromBatteryOptimization() }
        }
        compose.waitForIdle()
        assertEquals(false, isExempt)

        compose.runOnIdle { screen.registry.currentState = Lifecycle.State.STARTED }
        setExempt(true)
        compose.runOnIdle { screen.registry.currentState = Lifecycle.State.RESUMED }
        compose.waitForIdle()

        assertEquals("allowed in Android's question", true, isExempt)
    }
}
