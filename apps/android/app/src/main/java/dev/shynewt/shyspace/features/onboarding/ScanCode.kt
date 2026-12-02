package dev.shynewt.shyspace.features.onboarding

import android.util.Log
import androidx.camera.compose.CameraXViewfinder
import androidx.camera.core.CameraSelector
import androidx.camera.core.CameraState
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.InitializationException
import androidx.camera.core.Preview
import androidx.camera.core.SurfaceRequest
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.lifecycle.awaitInstance
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Observer
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import dev.shynewt.shyspace.ui.theme.ShyTheme
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.awaitCancellation
import zxingcpp.BarcodeReader

/**
 * A camera reading QR codes in its `modifier`'s space, handing each new one to `onCode`: a link
 * code (`isLinkCode`) first if a frame holds several, but anything else too, so the core can say
 * why it won't do (run out, or not a link code). It goes on reading until it leaves the screen,
 * handing on the same text only once in a row. `onUnavailable` when there's no back camera to
 * use, or it's busy or failing. Shown only once camera access is granted.
 */
typealias Scanner = @Composable (
    isLinkCode: (String) -> Boolean,
    onCode: (String) -> Unit,
    onUnavailable: () -> Unit,
    modifier: Modifier,
) -> Unit

/** The phone's back camera as a [Scanner]. Frames are read on the phone and dropped. */
val cameraScanner: Scanner = { isLinkCode, onCode, onUnavailable, modifier -> CameraScanner(isLinkCode, onCode, onUnavailable, modifier) }

/** The text of a frame's QR codes to hand on: a link code if there is one, otherwise the first with text. */
internal fun codeToHandOn(texts: List<String?>, isLinkCode: (String) -> Boolean): String? {
    val readable = texts.filterNotNull().filter { it.isNotBlank() }
    return readable.firstOrNull(isLinkCode) ?: readable.firstOrNull()
}

/** The codes the camera reads frame after frame: each is new only when it differs from the last. */
internal class RepeatedCodes {
    private val last = AtomicReference<String?>(null)

    fun isNew(code: String): Boolean = last.getAndSet(code) != code
}

/**
 * Whether the camera, in [state], won't show a picture: another app has it, it's turned off, or
 * it failed. The camera's own short hiccups, which it recovers from, don't count.
 */
internal fun isCameraUnusable(state: CameraState): Boolean {
    val error = state.error ?: return false
    return error.type == CameraState.ErrorType.CRITICAL || error.code in UNUSABLE_CAMERA_ERRORS
}

private val UNUSABLE_CAMERA_ERRORS = setOf(
    CameraState.ERROR_CAMERA_IN_USE,
    CameraState.ERROR_MAX_CAMERAS_IN_USE,
    CameraState.ERROR_CAMERA_DISABLED,
    CameraState.ERROR_DO_NOT_DISTURB_MODE_ENABLED,
)

@Composable
private fun CameraScanner(isLinkCode: (String) -> Boolean, onCode: (String) -> Unit, onUnavailable: () -> Unit, modifier: Modifier) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    var surfaceRequest by remember { mutableStateOf<SurfaceRequest?>(null) }
    val currentOnCode by rememberUpdatedState(onCode)
    val currentIsLinkCode by rememberUpdatedState(isLinkCode)
    val currentOnUnavailable by rememberUpdatedState(onUnavailable)
    LaunchedEffect(lifecycleOwner) {
        val camera = try {
            ProcessCameraProvider.awaitInstance(context)
        } catch (failed: InitializationException) {
            // The phone's camera service didn't start.
            Log.w("CameraScanner", "the camera didn't start", failed)
            currentOnUnavailable()
            return@LaunchedEffect
        }
        val preview = Preview.Builder().build().apply { setSurfaceProvider { request -> surfaceRequest = request } }
        val reader = BarcodeReader(BarcodeReader.Options(formats = setOf(BarcodeReader.Format.QR_CODE)))
        val repeats = RepeatedCodes()
        val analyzing = Executors.newSingleThreadExecutor()
        val mainThread = ContextCompat.getMainExecutor(context)
        val analysis = ImageAnalysis.Builder()
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .build()
            .apply {
                setAnalyzer(analyzing) { frame ->
                    val code = frame.use { codeToHandOn(reader.read(it).map { result -> result.text }, currentIsLinkCode) }
                    if (code != null && repeats.isNew(code)) mainThread.execute { currentOnCode(code) }
                }
            }
        val bound = try {
            camera.bindToLifecycle(lifecycleOwner, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
        } catch (unavailable: IllegalArgumentException) {
            // No back camera, as on a tablet with only a front one.
            Log.w("CameraScanner", "no back camera to scan with", unavailable)
            analyzing.shutdown()
            currentOnUnavailable()
            return@LaunchedEffect
        }
        // A camera another app holds still binds; its trouble shows only in its state.
        val watchState = Observer<CameraState> { state -> if (isCameraUnusable(state)) currentOnUnavailable() }
        bound.cameraInfo.cameraState.observe(lifecycleOwner, watchState)
        try {
            awaitCancellation()
        } finally {
            bound.cameraInfo.cameraState.removeObserver(watchState)
            camera.unbind(preview, analysis)
            analyzing.shutdown()
        }
    }
    Viewfinder(surfaceRequest, modifier)
}

/**
 * The camera's picture in a rounded window, with a frame to hold the code in. Dark until the
 * picture comes, like the system's own camera.
 */
@Composable
internal fun Viewfinder(surfaceRequest: SurfaceRequest?, modifier: Modifier) {
    ShyTheme(isDark = true) {
        val colors = LocalShyColors.current.palette
        val shape = MaterialTheme.shapes.large
        val description = stringResource(R.string.camera_view)
        Box(
            contentAlignment = Alignment.Center,
            modifier = modifier.clip(shape).background(colors.bg).semantics { contentDescription = description },
        ) {
            surfaceRequest?.let { request -> CameraXViewfinder(surfaceRequest = request, modifier = Modifier.fillMaxSize()) }
            Box(modifier = Modifier.fillMaxSize(AIM_FRACTION).border(2.dp, colors.text, shape))
        }
    }
}

/** How much of the window the aiming frame takes: room around the code, so aiming needn't be exact. */
private const val AIM_FRACTION = 0.7f
