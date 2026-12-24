package dev.shynewt.shyspace.ui

import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.material3.BasicAlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.window.DialogProperties

/**
 * Something that already happened and that the person should know before going on: what it was, what it means for
 * them, and one button. Back presses it too; a tap outside does nothing, so the news isn't lost to a stray one.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NoticeDialog(title: String, doneLabel: String, onDone: () -> Unit, body: @Composable ColumnScope.() -> Unit) {
    BasicAlertDialog(onDismissRequest = onDone, properties = DialogProperties(dismissOnClickOutside = false, usePlatformDefaultWidth = false)) {
        NoticeDialogContent(title, doneLabel, onDone, Modifier.withinSideMargins(), body)
    }
}

/** [NoticeDialog]'s panel, without its window. */
@Composable
fun NoticeDialogContent(title: String, doneLabel: String, onDone: () -> Unit, modifier: Modifier = Modifier, body: @Composable ColumnScope.() -> Unit) {
    DialogPanel(title, modifier, body) { PrimaryButton(doneLabel, ConfirmTone.PLAIN, onDone) }
}
