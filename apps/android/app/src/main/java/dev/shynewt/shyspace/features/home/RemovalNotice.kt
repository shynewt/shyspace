package dev.shynewt.shyspace.features.home

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.res.stringResource
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.core.detail
import dev.shynewt.shyspace.core.title
import dev.shynewt.shyspace.ui.NoticeDialog
import uniffi.shy_core.RemovalNote

/** Says that a workspace was deleted from this phone, and why, over whatever shows. */
@Composable
internal fun RemovalNotice(note: RemovalNote, onDismiss: () -> Unit) {
    NoticeDialog(title = stringResource(note.title, note.name), doneLabel = stringResource(R.string.ok), onDone = onDismiss) {
        Text(stringResource(note.detail))
    }
}
