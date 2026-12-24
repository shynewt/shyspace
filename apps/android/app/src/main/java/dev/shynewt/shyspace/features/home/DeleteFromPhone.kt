package dev.shynewt.shyspace.features.home

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.res.stringResource
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.ui.ConfirmDialog
import dev.shynewt.shyspace.ui.ConfirmTone

/** Asks before deleting [workspaceName] from this phone. */
@Composable
internal fun DeleteFromPhoneDialog(workspaceName: String, onDelete: () -> Unit, onCancel: () -> Unit) {
    ConfirmDialog(
        title = stringResource(R.string.delete_from_phone_title, workspaceName),
        confirmLabel = stringResource(R.string.delete_from_phone),
        onConfirm = onDelete,
        cancelLabel = stringResource(R.string.cancel),
        onCancel = onCancel,
        tone = ConfirmTone.DANGER,
    ) {
        Text(stringResource(R.string.delete_from_phone_detail))
    }
}
