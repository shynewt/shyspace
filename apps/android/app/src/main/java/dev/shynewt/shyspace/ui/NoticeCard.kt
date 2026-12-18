package dev.shynewt.shyspace.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.PlainTooltip
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TooltipAnchorPosition
import androidx.compose.material3.TooltipBox
import androidx.compose.material3.TooltipDefaults
import androidx.compose.material3.rememberTooltipState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.layout.AlignmentLine
import androidx.compose.ui.layout.HorizontalAlignmentLine
import androidx.compose.ui.layout.layout
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import dev.shynewt.shyspace.ui.theme.ShyMotion
import kotlin.math.max

enum class NoticeTone {
    /** Something to know, on the quiet surface. */
    INFO,

    /** Something that keeps the app from working until it's fixed, on a warm tint, never red. */
    WARNING,
}

/**
 * A notice inside a screen that stays until what it's about changes: one filled surface with no border, a sentence,
 * an optional [detail] cut to two lines until tapped, and its action: an [iconAction] ([NoticeIconAction]) at the end,
 * centred on the text, where an icon can say it, or else [actions] ([NoticeAction]s) under the text. A button's touch
 * height reaches into the card's padding rather than adding to it. The tone tints the surface and nothing else; the
 * words say what's wrong, so colour is never the only cue. It fades in where it appears and goes at once. TalkBack
 * reads the sentence and the detail as one item, announced politely when the card appears, then each action by name.
 */
@Composable
fun NoticeCard(
    message: String,
    tone: NoticeTone,
    modifier: Modifier = Modifier,
    detail: String? = null,
    iconAction: (@Composable () -> Unit)? = null,
    actions: (@Composable RowScope.() -> Unit)? = null,
) {
    val palette = LocalShyColors.current.palette
    val fill = when (tone) {
        NoticeTone.INFO -> palette.surface2
        NoticeTone.WARNING -> palette.warning.copy(alpha = WARNING_FILL_ALPHA)
    }
    // Only where it appears: a card that changes, as Try again turning to its spinner, stays as it is.
    val opacity = remember { Animatable(0f) }
    LaunchedEffect(Unit) { opacity.animateTo(1f, tween(ShyMotion.baseMillis, easing = ShyMotion.easeOut)) }
    Column(
        modifier
            .fillMaxWidth()
            .graphicsLayer { alpha = opacity.value }
            .clip(MaterialTheme.shapes.medium)
            .background(fill)
            // The buttons' own padding lines their labels and icon up with the text's end.
            .padding(start = 16.dp, top = EDGE, end = 4.dp, bottom = if (actions == null) EDGE else 0.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            NoticeText(message, detail, Modifier.weight(1f).padding(end = if (iconAction == null) 12.dp else 0.dp))
            if (iconAction != null) Box(Modifier.centredWithoutHeight()) { iconAction() }
        }
        if (actions != null) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.End),
                modifier = Modifier.fillMaxWidth().endingAnEdgeBelowTheLabels(),
                content = actions,
            )
        }
    }
}

/** Centres the content on the row and adds nothing to its height, so an icon button's touch height reaches into the padding. */
private fun Modifier.centredWithoutHeight() = layout { measurable, constraints ->
    val content = measurable.measure(constraints.copy(minHeight = 0, maxHeight = Constraints.Infinity))
    layout(content.width, 0) { content.place(0, -content.height / 2) }
}

/**
 * Ends the row [EDGE] below its labels' bottom, however much of the buttons' touch height lies under them, so the gap
 * under a label matches the one above the sentence at any font size.
 */
private fun Modifier.endingAnEdgeBelowTheLabels() = layout { measurable, constraints ->
    val row = measurable.measure(constraints)
    val labelBottom = row[LabelBottom]
    check(labelBottom != AlignmentLine.Unspecified) { "a NoticeCard's actions are NoticeActions" }
    layout(row.width, labelBottom + EDGE.roundToPx()) { row.place(0, 0) }
}

/** Where a [NoticeAction]'s label ends. */
private val LabelBottom = HorizontalAlignmentLine { first, second -> max(first, second) }

/** The sentence over its detail. A detail past two lines ends in an ellipsis, and the whole shows it in full on a tap. */
@Composable
private fun NoticeText(message: String, detail: String?, modifier: Modifier) {
    val palette = LocalShyColors.current.palette
    var isExpanded by remember(detail) { mutableStateOf(false) }
    var isCut by remember(detail) { mutableStateOf(false) }
    val canToggle = isCut || isExpanded
    val toggleLabel = stringResource(if (isExpanded) R.string.show_less else R.string.show_more)
    val toggle = if (canToggle) Modifier.clickable(onClickLabel = toggleLabel, role = Role.Button) { isExpanded = !isExpanded } else Modifier
    Column(
        verticalArrangement = Arrangement.spacedBy(4.dp),
        modifier = modifier.fillMaxWidth().then(toggle).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
    ) {
        Text(message, style = MaterialTheme.typography.bodyMedium, color = palette.text)
        if (detail != null) {
            Text(
                detail,
                color = palette.textMuted,
                style = MaterialTheme.typography.bodySmall,
                maxLines = if (isExpanded) Int.MAX_VALUE else SHORT_DETAIL_LINES,
                overflow = TextOverflow.Ellipsis,
                onTextLayout = { layout -> if (!isExpanded) isCut = layout.hasVisualOverflow },
            )
        }
        if (canToggle) {
            // TalkBack hears this as the button's action, so it isn't read as part of the notice too.
            Text(toggleLabel, Modifier.clearAndSetSemantics {}, color = palette.textMuted, style = MaterialTheme.typography.labelMedium)
        }
    }
}

/** One of a [NoticeCard]'s actions; a destructive one is in the danger text colour. */
@Composable
fun NoticeAction(label: String, onClick: () -> Unit, enabled: Boolean = true, isDestructive: Boolean = false) {
    val palette = LocalShyColors.current.palette
    TextButton(
        onClick = onClick,
        enabled = enabled,
        modifier = Modifier.heightIn(min = 48.dp),
        colors = ButtonDefaults.textButtonColors(
            contentColor = if (isDestructive) palette.dangerText else palette.text,
            disabledContentColor = palette.textMuted,
        ),
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelLarge,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.layout { measurable, constraints ->
                val text = measurable.measure(constraints)
                layout(text.width, text.height, mapOf(LabelBottom to text.height)) { text.place(0, 0) }
            },
        )
    }
}

/**
 * A [NoticeCard]'s action that an icon can say: one round button named by [label], which a long press (or hovering)
 * shows. While [isWorking], a spinner of the icon's size takes its place and the button waits.
 */
@Composable
fun NoticeIconAction(label: String, icon: Painter, onClick: () -> Unit, isWorking: Boolean = false) {
    val palette = LocalShyColors.current.palette
    TooltipBox(
        positionProvider = TooltipDefaults.rememberTooltipPositionProvider(TooltipAnchorPosition.Above),
        tooltip = { PlainTooltip { Text(label) } },
        state = rememberTooltipState(),
    ) {
        IconButton(
            onClick = onClick,
            enabled = !isWorking,
            modifier = Modifier.semantics { contentDescription = label },
            colors = IconButtonDefaults.iconButtonColors(contentColor = palette.text, disabledContentColor = palette.textMuted),
        ) {
            if (isWorking) {
                // As wide as the icon's drawn ring, which leaves a margin inside its 24 dp box.
                CircularProgressIndicator(Modifier.size(18.dp), color = palette.textMuted, strokeWidth = 2.dp)
            } else {
                Icon(icon, contentDescription = null, modifier = Modifier.size(24.dp))
            }
        }
    }
}

private val EDGE = 14.dp
private const val SHORT_DETAIL_LINES = 2
private const val WARNING_FILL_ALPHA = 0.14f
