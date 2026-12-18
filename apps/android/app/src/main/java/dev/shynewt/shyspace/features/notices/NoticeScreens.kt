package dev.shynewt.shyspace.features.notices

import dev.shynewt.shyspace.notices.ConversationOnScreen
import dev.shynewt.shyspace.notices.OpenedConversation
import dev.shynewt.shyspace.notices.PushStatus
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow

/** What the screens show and do about notifications; the app wires it to the phone. */
class NoticeScreens(
    val status: StateFlow<PushStatus?>,
    val isNtfyCardPutAway: Flow<Boolean>,
    val onPutNtfyCardAway: () -> Unit,
    val onGetNtfy: () -> Unit,
    val onOpenNotificationSettings: () -> Unit,
    /** Asks Android to leave the app out of battery optimization, so the background check isn't held back. */
    val onGetSooner: () -> Unit,
    /** A workspace was added or linked: register it now rather than at the next start. */
    val onWorkspacesChanged: () -> Unit,
    /** The conversation a tapped notification asked to open, until it is opened. */
    val opening: StateFlow<OpenedConversation?>,
    val onOpeningHandled: () -> Unit,
    val onConversationOpened: (workspaceId: String, channelId: String) -> Unit,
    val onScreen: ConversationOnScreen,
)
