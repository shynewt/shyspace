package dev.shynewt.shyspace.features.channel

import androidx.compose.foundation.layout.Box
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import dev.shynewt.shyspace.R
import uniffi.shy_core.NotifyLevel

/** The bell in a channel's top bar: which new messages there alert you, and a menu to change it. */
@Composable
fun NotifyLevelButton(level: NotifyLevel, onChoose: (NotifyLevel) -> Unit) {
    var isOpen by remember { mutableStateOf(false) }
    val current = CHOICES.first { it.level == level }
    Box {
        IconButton(onClick = { isOpen = true }) {
            Icon(painterResource(current.icon), contentDescription = stringResource(R.string.notify_level, stringResource(current.label)))
        }
        DropdownMenu(expanded = isOpen, onDismissRequest = { isOpen = false }) {
            CHOICES.forEach { choice ->
                val isChosen = choice.level == level
                DropdownMenuItem(
                    text = { Text(stringResource(choice.label)) },
                    leadingIcon = { Icon(painterResource(choice.icon), contentDescription = null) },
                    trailingIcon = if (isChosen) ({ Icon(painterResource(R.drawable.ic_check), contentDescription = null) }) else null,
                    onClick = {
                        isOpen = false
                        onChoose(choice.level)
                    },
                    modifier = Modifier.semantics { selected = isChosen },
                )
            }
        }
    }
}

private class LevelChoice(val level: NotifyLevel, val label: Int, val icon: Int)

private val CHOICES = listOf(
    LevelChoice(NotifyLevel.ALL, R.string.notify_all, R.drawable.ic_notifications),
    LevelChoice(NotifyLevel.MENTIONS, R.string.notify_mentions, R.drawable.ic_mention),
    LevelChoice(NotifyLevel.NOTHING, R.string.notify_nothing, R.drawable.ic_notifications_off),
)
