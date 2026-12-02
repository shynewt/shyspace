package dev.shynewt.shyspace.features

import android.Manifest
import android.content.pm.PackageManager
import android.provider.Settings
import androidx.activity.compose.LocalActivityResultRegistryOwner
import androidx.activity.result.ActivityResultRegistry
import androidx.activity.result.ActivityResultRegistryOwner
import androidx.activity.result.contract.ActivityResultContract
import androidx.camera.core.CameraState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.hapticfeedback.HapticFeedback
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.core.app.ActivityOptionsCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.viewmodel.compose.LocalViewModelStoreOwner
import dev.shynewt.shyspace.features.onboarding.LinkScreen
import dev.shynewt.shyspace.features.onboarding.LinkStep
import dev.shynewt.shyspace.features.onboarding.RepeatedCodes
import dev.shynewt.shyspace.features.onboarding.Scanner
import dev.shynewt.shyspace.features.onboarding.codeToHandOn
import dev.shynewt.shyspace.features.onboarding.isCameraUnusable
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

/** The link screen's first step on a phone: the camera first, pasting the other way in. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class ScanCodeTest {
    @get:Rule
    val compose = createComposeRule()

    /** Android's permission dialog, answered at once with [isGranted]; counts how often it was asked. */
    private class PermissionAnswer(private val isGranted: Boolean?) : ActivityResultRegistryOwner {
        var asked = 0

        override val activityResultRegistry = object : ActivityResultRegistry() {
            override fun <I, O> onLaunch(requestCode: Int, contract: ActivityResultContract<I, O>, input: I, options: ActivityOptionsCompat?) {
                asked++
                // Null: Android is still asking.
                val answer = isGranted ?: return
                if (answer) shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.CAMERA)
                dispatchResult(requestCode, answer)
            }
        }
    }

    /** The screen's lifecycle, moved by hand to come back to it as from the system's settings. */
    private class ScreenLifecycle : LifecycleOwner {
        val registry = LifecycleRegistry.createUnsafe(this).apply { currentState = Lifecycle.State.RESUMED }
        override val lifecycle: Lifecycle = registry
    }

    /** The vibrations the screen asked for. */
    private class Vibrations : HapticFeedback {
        val performed = mutableListOf<HapticFeedbackType>()

        override fun performHapticFeedback(hapticFeedbackType: HapticFeedbackType) {
            performed += hapticFeedbackType
        }
    }

    /** The codes the screen handed in. */
    private val found = mutableListOf<String>()
    private val vibrations = Vibrations()
    private val screen = ScreenLifecycle()

    /** A camera that shows "camera" and does nothing else. */
    private val idleCamera: Scanner = { _, _, _, _ -> Text("camera") }

    @Before
    fun phoneHasACamera() = setHasCamera(true)

    private fun setHasCamera(hasCamera: Boolean) =
        shadowOf(RuntimeEnvironment.getApplication().packageManager).setSystemFeature(PackageManager.FEATURE_CAMERA, hasCamera)

    private fun grantCamera() = shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.CAMERA)

    private fun show(answer: PermissionAnswer, step: LinkStep.EnterCode = LinkStep.EnterCode(), scanner: Scanner = idleCamera) {
        compose.setContent { Screen(answer, scanner, step) }
    }

    /** The screen, its view models kept by [viewModels] when given, as an app's run keeps them. */
    @Composable
    private fun Screen(answer: PermissionAnswer, scanner: Scanner, step: LinkStep.EnterCode, viewModels: ViewModelStoreOwner? = null) {
        val owner = viewModels ?: checkNotNull(LocalViewModelStoreOwner.current) { "the test activity keeps view models" }
        CompositionLocalProvider(
            LocalActivityResultRegistryOwner provides answer,
            LocalHapticFeedback provides vibrations,
            LocalLifecycleOwner provides screen,
            LocalViewModelStoreOwner provides owner,
        ) {
            ShyTheme(isDark = false) {
                LinkScreen(
                    step = step,
                    isLinkCode = { it.startsWith("shy-link") },
                    onCodeChange = {},
                    onCodeSubmitted = { found += it },
                    onStartAgain = {},
                    onBack = {},
                    scanner = scanner,
                )
            }
        }
    }

    /** One run of the app's view models; a new one stands for the app started again by Android. */
    private class AppRun : ViewModelStoreOwner {
        override val viewModelStore = ViewModelStore()
    }

    @Test
    fun theCameraIsAskedForAsSoonAsTheScreenOpens() {
        val answer = PermissionAnswer(isGranted = true)

        show(answer)

        compose.onNodeWithText("camera").assertExists()
        assertEquals(1, answer.asked)
        compose.onNodeWithText("Scan the code on your computer").assertExists()
    }

    @Test
    fun anAllowedCameraOpensWithoutAsking() {
        grantCamera()
        val answer = PermissionAnswer(isGranted = true)

        show(answer)

        compose.onNodeWithText("camera").assertExists()
        assertEquals(0, answer.asked)
    }

    @Test
    fun theWayToTheCodeIsSpelledOutAndReadAsWords() {
        grantCamera()
        show(PermissionAnswer(isGranted = true))

        compose.onNodeWithContentDescription(
            "In shyspace on your computer, click your name at the bottom left, then Settings, Devices, and Link a device. If the sidebar is hidden, show it first.",
        ).assertExists()
    }

    @Test
    fun refusingTheCameraTurnsToPasteWithAWayToAllowIt() {
        show(PermissionAnswer(isGranted = false))

        compose.onNodeWithText("Camera access is off.").assert(isAnnounced)
        compose.onNodeWithText("Paste the code").assertExists()
        compose.onNodeWithText("Allow camera").assertExists()
        compose.onNodeWithText("camera").assertDoesNotExist()
    }

    @Test
    fun allowingTheCameraOnceAndroidStopsAskingOpensItsSettings() {
        val answer = PermissionAnswer(isGranted = false)
        show(answer)

        compose.onNodeWithText("Allow camera").performClick()

        assertEquals(1, answer.asked)
        assertEquals(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, shadowOf(RuntimeEnvironment.getApplication()).nextStartedActivity?.action)
    }

    @Test
    fun comingBackWithTheCameraAllowedScansAgain() {
        show(PermissionAnswer(isGranted = false))
        compose.onNodeWithText("Allow camera").assertExists()

        grantCamera()
        compose.runOnIdle {
            screen.registry.currentState = Lifecycle.State.STARTED
            screen.registry.currentState = Lifecycle.State.RESUMED
        }

        compose.onNodeWithText("camera").assertExists()
        compose.onNodeWithText("Allow camera").assertDoesNotExist()
    }

    @Test
    fun aPhoneWithNoBackCameraOpensOnPasteWithNothingToAllow() {
        setHasCamera(false)
        val answer = PermissionAnswer(isGranted = true)

        show(answer)

        compose.onNodeWithText("Paste the code from your computer").assertExists()
        compose.onNodeWithText("Allow camera").assertDoesNotExist()
        compose.onNodeWithText("Scan the code instead").assertDoesNotExist()
        assertEquals(0, answer.asked)
    }

    @Test
    fun aFoundCodeIsHandedInWithAConfirmingVibration() {
        grantCamera()
        show(PermissionAnswer(isGranted = true)) { _, onCode, _, _ -> LaunchedEffect(Unit) { onCode("shy-link-1234") } }
        compose.waitForIdle()

        assertEquals(listOf("shy-link-1234"), found)
        assertEquals(listOf(HapticFeedbackType.Confirm), vibrations.performed)
    }

    @Test
    fun aCodeThatWontDoIsHandedInWithoutAVibrationSoTheCoreCanSayWhy() {
        grantCamera()
        show(PermissionAnswer(isGranted = true)) { _, onCode, _, _ -> LaunchedEffect(Unit) { onCode("shyl1_ran-out") } }
        compose.waitForIdle()

        assertEquals(listOf("shyl1_ran-out"), found)
        assertEquals(emptyList<HapticFeedbackType>(), vibrations.performed)
    }

    @Test
    fun withTheCameraBusyOrFailingItTurnsToPaste() {
        grantCamera()
        show(PermissionAnswer(isGranted = true)) { _, _, onUnavailable, _ -> LaunchedEffect(Unit) { onUnavailable() } }

        compose.onNodeWithText("The camera is busy or unavailable.").assert(isAnnounced)
        compose.onNodeWithText("Paste the code").assertExists()
        compose.onNodeWithText("Scan the code instead").assertDoesNotExist()
        assertEquals(emptyList<String>(), found)
    }

    @Test
    fun pastingInsteadAndScanningAgainSwitchesTheWayIn() {
        grantCamera()
        show(PermissionAnswer(isGranted = true))

        compose.onNodeWithText("Paste the code instead").performClick()
        compose.onNodeWithText("Paste the code").assertExists()
        compose.onNodeWithText("camera").assertDoesNotExist()

        compose.onNodeWithText("Scan the code instead").performClick()
        compose.onNodeWithText("camera").assertExists()
    }

    @Test
    fun aLinkCodeAmongAFramesCodesGoesOnFirst() {
        val isLinkCode = { text: String -> text.startsWith("shy-link") }

        assertEquals("shy-link-1234", codeToHandOn(listOf(null, "", "https://example.com", "shy-link-1234"), isLinkCode))
    }

    @Test
    fun anyOtherCodeGoesOnForTheCoreToSayWhyItWontDo() {
        val isLinkCode = { text: String -> text.startsWith("shy-link") }

        // A code that has run out isn't a whole link code, so the core's reason must reach the screen.
        assertEquals("shyl1_ran-out", codeToHandOn(listOf(null, " ", "shyl1_ran-out"), isLinkCode))
        assertEquals(null, codeToHandOn(listOf(null, "", " "), isLinkCode))
    }

    @Test
    fun theSameCodeFrameAfterFrameGoesOnOnce() {
        val repeats = RepeatedCodes()

        assertEquals(listOf(true, false, true, true), listOf("a", "a", "b", "a").map(repeats::isNew))
    }

    @Test
    fun aCameraAnotherAppHoldsOrThatFailedIsUnusable() {
        assertEquals(false, isCameraUnusable(CameraState.create(CameraState.Type.OPEN)))
        assertEquals(true, isCameraUnusable(CameraState.create(CameraState.Type.PENDING_OPEN, CameraState.StateError.create(CameraState.ERROR_CAMERA_IN_USE))))
        assertEquals(true, isCameraUnusable(CameraState.create(CameraState.Type.CLOSED, CameraState.StateError.create(CameraState.ERROR_CAMERA_DISABLED))))
        assertEquals(true, isCameraUnusable(CameraState.create(CameraState.Type.CLOSED, CameraState.StateError.create(CameraState.ERROR_CAMERA_FATAL_ERROR))))
        assertEquals(false, isCameraUnusable(CameraState.create(CameraState.Type.OPENING, CameraState.StateError.create(CameraState.ERROR_OTHER_RECOVERABLE_ERROR))))
    }

    @Test
    fun whileAndroidAsksForTheCameraItsDarkWindowSaysWhatItIs() {
        show(PermissionAnswer(isGranted = null))

        compose.onNodeWithContentDescription("Camera. Hold the code inside the frame.").assertExists()
    }

    @Test
    fun aCodeThatWontDoSaysWhyWhileTheCameraGoesOnScanning() {
        grantCamera()

        show(PermissionAnswer(isGranted = true), step = LinkStep.EnterCode(problem = "This code has run out. Make a new one on your computer."))

        compose.onNodeWithText("This code has run out. Make a new one on your computer.").assert(isAnnounced)
        compose.onNodeWithText("camera").assertExists()
    }

    @Test
    fun aTurnedScreenDoesNotAskForTheCameraAgain() {
        val answer = PermissionAnswer(isGranted = true)
        val run = AppRun()
        val restoration = StateRestorationTester(compose)
        restoration.setContent { Screen(answer, idleCamera, LinkStep.EnterCode(), viewModels = run) }
        compose.onNodeWithText("camera").assertExists()

        restoration.emulateSavedInstanceStateRestore()

        compose.onNodeWithText("camera").assertExists()
        assertEquals(1, answer.asked)
    }

    @Test
    fun aScreenBroughtBackAfterCameraAccessWasTakenAwayAsksAgain() {
        val answer = PermissionAnswer(isGranted = true)
        var run = AppRun()
        val restoration = StateRestorationTester(compose)
        restoration.setContent { Screen(answer, idleCamera, LinkStep.EnterCode(), viewModels = run) }
        compose.onNodeWithText("camera").assertExists()

        // Taking camera access away in the system's settings ends the app; Android brings the
        // screen back from its saved state in a new run.
        shadowOf(RuntimeEnvironment.getApplication()).denyPermissions(Manifest.permission.CAMERA)
        run = AppRun()
        restoration.emulateSavedInstanceStateRestore()

        compose.waitForIdle()
        assertEquals(2, answer.asked)
        compose.onNodeWithText("camera").assertExists()
    }

    private val isAnnounced = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)
}
