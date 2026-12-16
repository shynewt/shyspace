package dev.shynewt.shyspace.features.onboarding

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.focusTarget
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.Logo
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import dev.shynewt.shyspace.ui.theme.ShyMotion
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.runtime.remember
import androidx.compose.runtime.key
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.animation.core.tween
import androidx.compose.animation.core.Animatable

/** Readable line length for a phone held sideways or a tablet. */
private val CONTENT_WIDTH = 480.dp

/**
 * The first screen on a phone with no workspace. [onLinkThisPhone] is null until linking is
 * available; [developerTools] only development builds have.
 */
@Composable
fun WelcomeScreen(onLinkThisPhone: (() -> Unit)?, developerTools: (@Composable () -> Unit)?, createError: String?) {
    val colors = LocalShyColors.current.palette
    var isShowingTools by rememberSaveable { mutableStateOf(false) }
    Scaffold(containerColor = colors.bg, contentColor = colors.text) { padding ->
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 24.dp, vertical = 32.dp),
        ) {
            Spacer(modifier = Modifier.height(48.dp))
            Logo(size = 72.dp)
            Spacer(modifier = Modifier.height(20.dp))
            Text(
                stringResource(R.string.app_name),
                style = MaterialTheme.typography.headlineMedium,
                fontWeight = FontWeight.SemiBold,
                color = colors.text,
                modifier = Modifier.semantics { heading() },
            )
            Spacer(modifier = Modifier.height(8.dp))
            Text(
                stringResource(R.string.tagline),
                style = MaterialTheme.typography.bodyLarge,
                color = colors.textMuted,
                textAlign = TextAlign.Center,
                modifier = Modifier.widthIn(max = CONTENT_WIDTH),
            )
            Spacer(modifier = Modifier.height(40.dp))
            Column(
                verticalArrangement = Arrangement.spacedBy(8.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                modifier = Modifier.widthIn(max = CONTENT_WIDTH).fillMaxWidth(),
            ) {
                if (onLinkThisPhone != null) {
                    Button(onClick = onLinkThisPhone, modifier = Modifier.fillMaxWidth()) { Text(stringResource(R.string.already_use)) }
                    Text(
                        stringResource(R.string.already_use_detail),
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.textMuted,
                        textAlign = TextAlign.Center,
                    )
                } else {
                    Text(stringResource(R.string.no_workspace), style = MaterialTheme.typography.bodyMedium, color = colors.textMuted)
                }
                if (developerTools != null) {
                    Spacer(modifier = Modifier.height(24.dp))
                    TextButton(onClick = { isShowingTools = !isShowingTools }) { Text(stringResource(R.string.for_developers)) }
                    if (isShowingTools) developerTools()
                }
                createError?.let { error ->
                    Text(error, style = MaterialTheme.typography.bodyMedium, color = colors.dangerText)
                }
            }
        }
    }
}

/**
 * Linking this phone to an account: scan or paste the code, then the other device confirms.
 * [onCodeChange] gets every change to a typed code; [onCodeSubmitted] a code handed in at once
 * (scanned, pasted, or typed and Done). [scanner] is the camera.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun LinkScreen(
    step: LinkStep,
    isLinkCode: (String) -> Boolean,
    onCodeChange: (String) -> Unit,
    onCodeSubmitted: (String) -> Unit,
    onStartAgain: () -> Unit,
    onBack: () -> Unit,
    scanner: Scanner = cameraScanner,
) {
    val colors = LocalShyColors.current.palette
    Scaffold(
        containerColor = colors.bg,
        contentColor = colors.text,
        topBar = {
            TopAppBar(
                title = {},
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(painterResource(R.drawable.ic_arrow_back), contentDescription = stringResource(R.string.back))
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = colors.bg, scrolledContainerColor = colors.bg),
            )
        },
    ) { padding ->
        Box(modifier = Modifier.fillMaxSize().padding(padding).imePadding(), contentAlignment = Alignment.TopCenter) {
            // Each step replaces the last at once and fades in; a step's own changes don't.
            key(step::class) {
                FadingIn(
                    modifier = Modifier
                        .widthIn(max = CONTENT_WIDTH)
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 24.dp, vertical = 8.dp),
                ) {
                    when (step) {
                        is LinkStep.EnterCode -> EnterLinkCode(step.problem, isLinkCode, onCodeChange, onCodeSubmitted, scanner)
                        is LinkStep.Connecting -> Connecting(step.isTakingLong)
                        is LinkStep.Checking -> Checking(step.checkCode)
                        is LinkStep.Ended -> {
                            Note(step.reason)
                            Button(onClick = onStartAgain, modifier = Modifier.fillMaxWidth()) { Text(stringResource(R.string.start_again)) }
                        }
                        // The workspace opens from here; the screen leaves at once.
                        is LinkStep.Reading -> Unit
                    }
                }
            }
        }
    }
}

/**
 * A column of one step that fades in when it first shows; nothing waits for the one it replaced.
 * It takes the focus as it shows, holding nothing to press: when the step before had it (the field
 * a code was typed in), a hardware keyboard's focus would otherwise fall to Back, and the Enter
 * after the code would cancel the link.
 */
@Composable
private fun FadingIn(modifier: Modifier, content: @Composable ColumnScope.() -> Unit) {
    val opacity = remember { Animatable(0f) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) {
        focus.requestFocus()
        opacity.animateTo(1f, tween(ShyMotion.baseMillis, easing = ShyMotion.easeOut))
    }
    Column(
        verticalArrangement = Arrangement.spacedBy(16.dp),
        modifier = modifier.focusRequester(focus).focusTarget().graphicsLayer { alpha = opacity.value },
        content = content,
    )
}

/** A step's title: what to do now, as a heading. */
@Composable
internal fun StepTitle(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.headlineSmall,
        fontWeight = FontWeight.SemiBold,
        color = LocalShyColors.current.palette.text,
        modifier = Modifier.semantics { heading() }.announcedWhenItAppears(),
    )
}

@Composable
private fun Connecting(isTakingLong: Boolean) {
    StepTitle(stringResource(R.string.link_connecting_title))
    // The wait's line, replaced by what to check once it takes long.
    WaitingLine(stringResource(if (isTakingLong) R.string.link_taking_long else R.string.link_connecting))
}

@Composable
private fun Checking(checkCode: String) {
    val colors = LocalShyColors.current.palette
    // Read out as two groups, as people say it ("482, 917").
    // The core may space the number ("482 917"); group the digits alone.
    val groups = checkCode.filter(Char::isDigit).chunked(3)
    StepTitle(stringResource(R.string.link_tap_this))
    Text(
        groups.joinToString(" "),
        style = MaterialTheme.typography.displayMedium,
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.SemiBold,
        color = colors.text,
        textAlign = TextAlign.Center,
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 16.dp)
            .semantics { contentDescription = groups.joinToString(", ") }
            .announcedWhenItAppears(),
    )
    WaitingLine(stringResource(R.string.link_waiting))
    Text(stringResource(R.string.link_gets), style = MaterialTheme.typography.bodyMedium, color = colors.textMuted)
}

/** A wait for the other side, with the one spinner the link has; read out when it changes. */
@Composable
private fun WaitingLine(text: String) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        CircularProgressIndicator(modifier = Modifier.size(18.dp), strokeWidth = 2.dp)
        Text(
            text,
            style = MaterialTheme.typography.bodyMedium,
            color = LocalShyColors.current.palette.textMuted,
            modifier = Modifier.announcedWhenItAppears(),
        )
    }
}

/** A step's message, read out when it appears, since it comes on its own rather than from a tap. */
@Composable
private fun Note(text: String) {
    Text(text, style = MaterialTheme.typography.bodyLarge, color = LocalShyColors.current.palette.text, modifier = Modifier.announcedWhenItAppears())
}

/** A screen reader reads this when it appears, after what it's reading now. */
internal fun Modifier.announcedWhenItAppears(): Modifier = semantics { liveRegion = LiveRegionMode.Polite }
