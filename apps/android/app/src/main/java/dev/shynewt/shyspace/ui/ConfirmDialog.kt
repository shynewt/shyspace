package dev.shynewt.shyspace.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.BasicAlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.layout
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import dev.shynewt.shyspace.ui.theme.LocalShyColors

enum class ConfirmTone {
    /** The confirm button in the accent colour. */
    PLAIN,

    /** The confirm button filled in the danger colour, for what can't be undone. */
    DANGER,
}

/** A choice beside the confirm one, as "Also remove the devices it linked". */
data class OtherChoice(val label: String, val onClick: () -> Unit)

/**
 * A question that needs an answer before going on: a short title that states the choice, what it does, then
 * full-width buttons stacked with the confirm one first and the way out last, so long labels never wrap or swap
 * sides. Back and a tap outside choose [cancelLabel]; focus starts on the title, never on a destructive button.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ConfirmDialog(
    title: String,
    confirmLabel: String,
    onConfirm: () -> Unit,
    cancelLabel: String,
    onCancel: () -> Unit,
    tone: ConfirmTone,
    other: OtherChoice? = null,
    body: @Composable ColumnScope.() -> Unit,
) {
    BasicAlertDialog(onDismissRequest = onCancel, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        ConfirmDialogContent(title, confirmLabel, onConfirm, cancelLabel, onCancel, tone, Modifier.withinSideMargins(), other, body)
    }
}

/** [ConfirmDialog]'s panel, without its window. */
@Composable
fun ConfirmDialogContent(
    title: String,
    confirmLabel: String,
    onConfirm: () -> Unit,
    cancelLabel: String,
    onCancel: () -> Unit,
    tone: ConfirmTone,
    modifier: Modifier = Modifier,
    other: OtherChoice? = null,
    body: @Composable ColumnScope.() -> Unit,
) {
    val palette = LocalShyColors.current.palette
    DialogPanel(title, modifier, body) {
        PrimaryButton(confirmLabel, tone, onConfirm)
        other?.let { choice ->
            OutlinedButton(onClick = choice.onClick, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                Text(
                    choice.label,
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                    color = if (tone == ConfirmTone.DANGER) palette.dangerText else palette.text,
                )
            }
        }
        TextButton(
            onClick = onCancel,
            colors = ButtonDefaults.textButtonColors(contentColor = palette.text),
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
        ) {
            Text(cancelLabel, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
        }
    }
}

/** A dialog's panel: a title, its [body], then its [buttons], stacked. */
@Composable
internal fun DialogPanel(title: String, modifier: Modifier, body: @Composable ColumnScope.() -> Unit, buttons: @Composable ColumnScope.() -> Unit) {
    val palette = LocalShyColors.current.palette
    Surface(shape = MaterialTheme.shapes.large, color = palette.surface, modifier = modifier.widthIn(max = 400.dp)) {
        Column(Modifier.padding(start = 24.dp, top = 24.dp, end = 24.dp, bottom = 16.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
                color = palette.text,
                modifier = Modifier.semantics { heading() },
            )
            Column(verticalArrangement = Arrangement.spacedBy(12.dp), modifier = Modifier.padding(top = 8.dp)) {
                CompositionLocalProvider(
                    LocalTextStyle provides MaterialTheme.typography.bodyMedium,
                    LocalContentColor provides palette.textMuted,
                ) { body() }
            }
            Column(verticalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.padding(top = 24.dp), content = buttons)
        }
    }
}

@Composable
internal fun PrimaryButton(label: String, tone: ConfirmTone, onClick: () -> Unit) {
    val palette = LocalShyColors.current.palette
    val accent = LocalShyColors.current.accent
    val colors = when (tone) {
        ConfirmTone.PLAIN -> ButtonDefaults.buttonColors(containerColor = accent.accent, contentColor = accent.onAccent)
        ConfirmTone.DANGER -> ButtonDefaults.buttonColors(containerColor = palette.danger, contentColor = Color.White)
    }
    Button(onClick = onClick, colors = colors, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
        Text(label, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
    }
}

/**
 * Keeps the panel 24 dp from each side of the window yet sized to the panel alone: a dialog counts a tap as outside
 * only beyond its content's bounds, so padding there would turn the margins into dead space.
 */
internal fun Modifier.withinSideMargins() = layout { measurable, constraints ->
    val margins = (SIDE_MARGIN * 2).roundToPx()
    val placeable = measurable.measure(constraints.copy(minWidth = 0, maxWidth = (constraints.maxWidth - margins).coerceAtLeast(0)))
    layout(placeable.width, placeable.height) { placeable.place(0, 0) }
}

private val SIDE_MARGIN = 24.dp
