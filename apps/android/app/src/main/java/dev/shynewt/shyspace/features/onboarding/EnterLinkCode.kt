package dev.shynewt.shyspace.features.onboarding

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.fromHtml
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import kotlinx.coroutines.launch

/**
 * Whether the camera was asked for in this run of the app. A turned screen keeps it, so Android
 * doesn't ask twice; a screen brought back after the app was ended (as taking camera access away
 * does) asks again rather than wait dark.
 */
internal class CameraRequest : ViewModel() {
    var hasAsked = false
}

/** How the code comes in: through the camera, or pasted or typed. */
private enum class CodeWay { Scan, Paste }

/** Why the camera isn't the way in: access refused, or no back camera to use, or it's busy or failing. */
private enum class CameraProblem { Refused, Unavailable }

/**
 * The link code coming in. The camera opens straight away, asking for access the first time;
 * pasting is the quiet other way, and the only one when the camera can't be used. [problem] is
 * the core's reason the last code didn't work.
 */
@Composable
internal fun ColumnScope.EnterLinkCode(
    problem: String?,
    isLinkCode: (String) -> Boolean,
    onCodeChange: (String) -> Unit,
    onCodeSubmitted: (String) -> Unit,
    scanner: Scanner,
) {
    val context = LocalContext.current
    val activity = LocalActivity.current
    val haptics = LocalHapticFeedback.current
    val hasCamera = remember(context) { context.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA) }
    var way by rememberSaveable { mutableStateOf(if (hasCamera) CodeWay.Scan else CodeWay.Paste) }
    var cameraProblem by rememberSaveable { mutableStateOf(if (hasCamera) null else CameraProblem.Unavailable) }
    var isCameraAllowed by remember { mutableStateOf(isCameraGranted(context)) }
    val cameraRequest = viewModel { CameraRequest() }
    val askForCamera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { isGranted ->
        isCameraAllowed = isGranted
        if (isGranted) {
            cameraProblem = null
            way = CodeWay.Scan
        } else {
            cameraProblem = CameraProblem.Refused
            way = CodeWay.Paste
        }
    }
    // Back from the system's settings with the camera now allowed: scan again.
    LifecycleResumeEffect(Unit) {
        isCameraAllowed = isCameraGranted(context)
        if (isCameraAllowed && cameraProblem == CameraProblem.Refused) {
            cameraProblem = null
            way = CodeWay.Scan
        }
        onPauseOrDispose {}
    }
    LaunchedEffect(way, isCameraAllowed) {
        if (way != CodeWay.Scan || isCameraAllowed || cameraRequest.hasAsked) return@LaunchedEffect
        cameraRequest.hasAsked = true
        askForCamera.launch(Manifest.permission.CAMERA)
    }
    val allowCamera: () -> Unit = {
        // Android stops asking after a second refusal; then only its settings can allow it.
        if (activity?.shouldShowRequestPermissionRationale(Manifest.permission.CAMERA) == true) {
            askForCamera.launch(Manifest.permission.CAMERA)
        } else {
            openAppSettings(context)
        }
    }
    when (way) {
        CodeWay.Scan -> ScanWay(
            problem = problem,
            isCameraAllowed = isCameraAllowed,
            isLinkCode = isLinkCode,
            onCode = { code ->
                // Only a code that will do; the core's reason shows for any other.
                if (isLinkCode(code)) haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                onCodeSubmitted(code)
            },
            onUnavailable = {
                cameraProblem = CameraProblem.Unavailable
                way = CodeWay.Paste
            },
            onPasteInstead = { way = CodeWay.Paste },
            scanner = scanner,
        )
        CodeWay.Paste -> PasteWay(
            problem = problem,
            cameraProblem = cameraProblem,
            onCodeChange = onCodeChange,
            onCodeSubmitted = onCodeSubmitted,
            onAllowCamera = allowCamera,
            onScanInstead = { way = CodeWay.Scan },
        )
    }
}

@Composable
private fun ColumnScope.ScanWay(
    problem: String?,
    isCameraAllowed: Boolean,
    isLinkCode: (String) -> Boolean,
    onCode: (String) -> Unit,
    onUnavailable: () -> Unit,
    onPasteInstead: () -> Unit,
    scanner: Scanner,
) {
    StepTitle(stringResource(R.string.link_scan_title))
    WhereTheCodeIs()
    val window = Modifier.widthIn(max = VIEWFINDER_WIDTH).fillMaxWidth().aspectRatio(1f).align(Alignment.CenterHorizontally)
    // While Android asks for the camera, the window waits dark.
    if (isCameraAllowed) scanner(isLinkCode, onCode, onUnavailable, window) else Viewfinder(surfaceRequest = null, modifier = window)
    problem?.let { ProblemLine(it) }
    TextButton(onClick = onPasteInstead, modifier = Modifier.align(Alignment.CenterHorizontally)) {
        Text(stringResource(R.string.paste_instead))
    }
}

@Composable
private fun ColumnScope.PasteWay(
    problem: String?,
    cameraProblem: CameraProblem?,
    onCodeChange: (String) -> Unit,
    onCodeSubmitted: (String) -> Unit,
    onAllowCamera: () -> Unit,
    onScanInstead: () -> Unit,
) {
    // Kept in memory only, never in saved state: a half-typed or refused code mustn't be written
    // out with the activity's state.
    val code = remember { TextFieldState() }
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    // There's no Continue button: a whole code is taken as soon as the core reads it as one.
    LaunchedEffect(code) { snapshotFlow { code.text.toString() }.collect(onCodeChange) }
    StepTitle(stringResource(R.string.link_paste_title))
    WhereTheCodeIs()
    Button(
        onClick = {
            scope.launch {
                val pasted = clipboard.getClipEntry()?.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text ?: return@launch
                code.setTextAndPlaceCursorAtEnd(pasted.toString().trim())
                onCodeSubmitted(pasted.toString())
            }
        },
        modifier = Modifier.fillMaxWidth(),
    ) { Text(stringResource(R.string.paste_code)) }
    // A code, not words: no autocorrect, and nothing for the keyboard to learn. (A password type
    // would also stop suggestions, but TalkBack would read it as dots.)
    KeyboardWithoutLearning {
        OutlinedTextField(
            state = code,
            label = { Text(stringResource(R.string.link_code)) },
            lineLimits = TextFieldLineLimits.SingleLine,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii, autoCorrectEnabled = false, imeAction = ImeAction.Done),
            onKeyboardAction = { onCodeSubmitted(code.text.toString()) },
            modifier = Modifier.fillMaxWidth(),
        )
    }
    problem?.let { ProblemLine(it) }
    when (cameraProblem) {
        CameraProblem.Refused -> {
            QuietLine(stringResource(R.string.camera_refused))
            OutlinedButton(onClick = onAllowCamera, modifier = Modifier.align(Alignment.CenterHorizontally)) {
                Text(stringResource(R.string.allow_camera))
            }
        }
        CameraProblem.Unavailable -> QuietLine(stringResource(R.string.camera_unavailable))
        null -> TextButton(onClick = onScanInstead, modifier = Modifier.align(Alignment.CenterHorizontally)) {
            Text(stringResource(R.string.scan_instead))
        }
    }
}

/** Where to find the code on the computer, the menus named in bold; read out as words. */
@Composable
private fun WhereTheCodeIs() {
    val spoken = stringResource(R.string.link_where_spoken)
    Text(
        AnnotatedString.fromHtml(stringResource(R.string.link_where)),
        style = MaterialTheme.typography.bodyLarge,
        color = LocalShyColors.current.palette.textMuted,
        modifier = Modifier.semantics { contentDescription = spoken },
    )
}

@Composable
private fun ProblemLine(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.bodyMedium,
        color = LocalShyColors.current.palette.dangerText,
        modifier = Modifier.announcedWhenItAppears(),
    )
}

@Composable
private fun QuietLine(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.bodyMedium,
        color = LocalShyColors.current.palette.textMuted,
        modifier = Modifier.announcedWhenItAppears(),
    )
}

private fun isCameraGranted(context: Context): Boolean =
    ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

private fun openAppSettings(context: Context) {
    val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
    if (context !is Activity) intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    context.startActivity(intent)
}

/** Wide enough to aim easily, small enough that the words above stay in view on a tablet. */
private val VIEWFINDER_WIDTH = 360.dp
