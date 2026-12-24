package dev.shynewt.shyspace.notices

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Bundle
import android.os.SystemClock
import android.service.notification.StatusBarNotification
import androidx.core.app.NotificationCompat
import androidx.work.ForegroundInfo
import dev.shynewt.shyspace.MainActivity
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.core.detail
import dev.shynewt.shyspace.core.title
import dev.shynewt.shyspace.ui.displayName
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.filter
import uniffi.shy_core.AlertSubject
import uniffi.shy_core.MessageReceipt
import uniffi.shy_core.NotificationsAfterSync
import uniffi.shy_core.PendingAlert
import uniffi.shy_core.RemovalNote
import uniffi.shy_core.Shown
import uniffi.shy_core.ShownCheck
import uniffi.shy_core.ShownFrom
import uniffi.shy_core.ShownNotice

/** The workspace a notification belongs to: its id, and its name for its notification channel. */
data class NoticeWorkspace(val id: String, val name: String)

/** A notification showing a message or a page mention, and what it stands for when the core checks it. */
data class ShownNotification(val tag: String, val shown: Shown)

/** An update posted for [tag], to show [receipt]'s message as [notification]. */
private class PostedUpdate(val tag: String, val receipt: MessageReceipt, val notification: Notification)

/** Where a tapped notification opens. The screen looks the title up, so no intent can name it. */
data class OpenedConversation(val workspaceId: String, val channelId: String)

/** A message whose notification was swiped away in [workspaceId]. */
data class SwipedMessage(val workspaceId: String, val receipt: MessageReceipt)

/**
 * The phone's notifications: one per message or page mention, grouped by conversation under a
 * summary that never sounds, so a newer message never takes an older one's place. Each says who
 * and where, and what unless [hidesText]; the lock screen shows only "New message". All of a
 * workspace's go to its channel: a quiet one sits beside the rest and only doesn't sound.
 */
class ShyNotifications(
    private val context: Context,
    private val hidesText: StateFlow<Boolean>,
    private val claims: NoticeClaims,
    private val pacer: Pacer = Pacer(POST_GAP_MS),
) : NoticeNotifications {
    private val manager = context.getSystemService(NotificationManager::class.java)

    /** Cancelled here, by tag and id, and maybe still listed by Android. */
    private val cancelled = mutableSetOf<Pair<String, Int>>()

    override suspend fun showNotice(workspace: NoticeWorkspace, notice: ShownNotice) {
        val subject = notice.subject as? AlertSubject.Message ?: error("a notice always shows a message")
        val builder = builder(workspace, subject, ShownFrom.NOTICE)
            .setWhen(notice.sentMs)
            .setTimeoutAfter(notice.removeAfterMs)
            .setDeleteIntent(swiping(workspace.id, subject, timesOutAtMs = SystemClock.elapsedRealtime() + notice.removeAfterMs))
            .setSubText(more(notice.more.toInt()))
            .setGroupAlertBehavior(alertBehavior(notice.shouldSound))
        claims.add(tagOf(workspace.id, subject))
        post(workspace, subject, builder.build())
    }

    suspend fun showAlert(workspace: NoticeWorkspace, alert: PendingAlert) {
        val builder = builder(workspace, alert.subject, ShownFrom.SAVED_ALERT)
            .setWhen(alert.receivedMs)
            .setSubText(more(alert.more.toInt()))
            .setGroupAlertBehavior(alertBehavior(alert.isLoud))
        post(workspace, alert.subject, builder.build())
    }

    /** The notifications of [workspaceId] that show a message or a page mention, for the check after a sync. */
    override fun shownIn(workspaceId: String): List<ShownNotification> = active(CHILD_ID)
        .filter { it.notification.extras.getString(EXTRA_WORKSPACE) == workspaceId }
        .map { child -> ShownNotification(child.tag, standsFor(child.notification.extras)) }

    /**
     * Does what the core said after a sync: updates or removes each of [shown] (checked in that
     * order), then shows the notices that waited and the saved alerts. Returns the messages whose
     * notifications now show them as stored, which Android doesn't promise for an update.
     */
    override suspend fun apply(
        workspace: NoticeWorkspace,
        shown: List<ShownNotification>,
        after: NotificationsAfterSync,
    ): List<MessageReceipt> {
        check(shown.size == after.shown.size) { "one check for each notification shown" }
        claims.keepOnly(active(CHILD_ID).map { it.tag })
        val updates = mutableListOf<PostedUpdate>()
        shown.zip(after.shown).forEach { (notification, check) ->
            when (check) {
                is ShownCheck.Update -> {
                    val updated = update(workspace, notification, check.subject)
                    val subject = check.subject
                    if (updated != null && subject is AlertSubject.Message) {
                        updates += PostedUpdate(notification.tag, MessageReceipt(subject.channel, subject.message), updated)
                    }
                }
                ShownCheck.Remove -> cancel(notification.tag, CHILD_ID)
                ShownCheck.NotYet -> Unit
            }
        }
        claims.remove(shown.zip(after.shown).filter { (_, check) -> check != ShownCheck.NotYet }.map { (notification, _) -> notification.tag })
        dropLoneSummaries()
        after.notices.forEach { showNotice(workspace, it) }
        after.alerts.alerts.forEach { showAlert(workspace, it) }
        return showingAsPosted(updates)
    }

    /**
     * Each time hiding the text turns on, and when this starts with it on, takes the text off the
     * notifications already showing, without sounding them again. Turning it off leaves them as
     * they are. Runs until cancelled.
     */
    suspend fun followTextHiding() {
        hidesText.filter { it }.collect { hideShownText() }
    }

    /**
     * Posts each notification that shows a text again, with "New message" in its place and the
     * rest kept. Each is read again in its posting slot, so one put away while this waited stays
     * away and an update made meanwhile isn't undone. Posting again starts a notice's timeout over,
     * so it can only show longer, and its timing out still never counts as a swipe.
     */
    private suspend fun hideShownText() {
        val newMessage = context.getString(R.string.new_message)
        val withText = active(CHILD_ID).filter { it.notification.extras.getCharSequence(Notification.EXTRA_TEXT)?.toString() != newMessage }
        withText.map { it.tag }.forEach { tag ->
            pacer.paced {
                val showing = active(CHILD_ID).find { it.tag == tag }?.notification ?: return@paced
                postNow(tag, CHILD_ID, Notification.Builder.recoverBuilder(context, showing).setContentText(newMessage).setOnlyAlertOnce(true).build())
            }
        }
    }

    /** Takes away the notifications of a conversation opened on the phone. */
    fun clearConversation(workspaceId: String, conversation: String) = clear { extras ->
        extras.getString(EXTRA_WORKSPACE) == workspaceId && extras.getString(EXTRA_CONVERSATION) == conversation
    }

    /** Every notification sits on its workspace's channel, so the channels say which workspaces have any. */
    override fun workspaces(): Set<String> = manager.notificationChannels
        .filter { it.id.startsWith(MESSAGES_CHANNEL_PREFIX) }
        .map { it.id.removePrefix(MESSAGES_CHANNEL_PREFIX) }
        .toSet()

    /** Takes away the notifications of a workspace that left the phone, and its channel, which bears its name. */
    override fun clearWorkspace(workspaceId: String) {
        clear { extras -> extras.getString(EXTRA_WORKSPACE) == workspaceId }
        manager.deleteNotificationChannel(MESSAGES_CHANNEL_PREFIX + workspaceId)
    }

    /**
     * Says that a workspace was deleted here after a removal, until it's tapped, swiped away or taken back by
     * [clearRemoval]. The lock screen shows none of it.
     */
    suspend fun showRemoval(note: RemovalNote) {
        ensureChannel(REMOVALS_CHANNEL, context.getString(R.string.removals_channel), NotificationManager.IMPORTANCE_DEFAULT)
        val text = context.getString(note.detail)
        val opening = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        val notification = NotificationCompat.Builder(context, REMOVALS_CHANNEL)
            .setSmallIcon(R.drawable.ic_status_bar_logo)
            .setContentTitle(context.getString(note.title, note.name))
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setAutoCancel(true)
            .setContentIntent(PendingIntent.getActivity(context, REMOVAL_ID, opening, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
            .build()
        notify(note.workspaceId, REMOVAL_ID, notification)
    }

    fun clearRemoval(workspaceId: String) = cancel(workspaceId, REMOVAL_ID)

    /** What a check shows while it runs, on Android versions that need a notification for it. */
    fun checkingInBackground(): ForegroundInfo {
        ensureChannel(CHECKS_CHANNEL, context.getString(R.string.checking_channel), NotificationManager.IMPORTANCE_MIN)
        val notification = NotificationCompat.Builder(context, CHECKS_CHANNEL)
            .setSmallIcon(R.drawable.ic_status_bar_logo)
            .setContentTitle(context.getString(R.string.checking_for_messages))
            .setSilent(true)
            .build()
        return ForegroundInfo(CHECKING_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
    }

    /**
     * Shows the message as stored now, quietly, where it was in the list, and returns what it
     * shows. A saved alert keeps its count of more; a notice's claimed count goes. One put away
     * since stays away. One already showing just this isn't posted again.
     */
    private suspend fun update(workspace: NoticeWorkspace, notification: ShownNotification, subject: AlertSubject): Notification? {
        val showing = active(CHILD_ID).find { it.tag == notification.tag }?.notification ?: return null
        val from = (notification.shown as? Shown.Message)?.from ?: ShownFrom.SAVED_ALERT
        val builder = builder(workspace, subject, from)
            .setWhen(showing.`when`)
            .setOnlyAlertOnce(true)
            .setGroupAlertBehavior(alertBehavior(isLoud = false))
        if (from == ShownFrom.SAVED_ALERT) builder.setSubText(showing.extras.getCharSequence(Notification.EXTRA_SUB_TEXT))
        val updated = builder.build()
        if (!showing.showsSameAs(updated)) notify(notification.tag, CHILD_ID, updated)
        return updated
    }

    /** Read a gap after the last post at the earliest: Android shows a post a moment after it's made. */
    private suspend fun showingAsPosted(updates: List<PostedUpdate>): List<MessageReceipt> {
        if (updates.isEmpty()) return emptyList()
        val showing = pacer.paced { active(CHILD_ID) }.associateBy { it.tag }
        return updates.filter { showing[it.tag]?.notification?.showsSameAs(it.notification) == true }.map { it.receipt }
    }

    private suspend fun post(workspace: NoticeWorkspace, subject: AlertSubject, notification: Notification) {
        val tag = tagOf(workspace.id, subject)
        val group = groupOf(workspace.id, subject)
        makeRoomFor(tag, group)
        notify(tag, CHILD_ID, notification)
        if (active(SUMMARY_ID).none { it.tag == group }) notify(group, SUMMARY_ID, summary(workspace, subject))
    }

    /** Android drops an app's updates while it posts more than 5 a second. */
    private suspend fun notify(tag: String, id: Int, notification: Notification) = pacer.paced { postNow(tag, id, notification) }

    /** Only in a [pacer] slot. */
    private fun postNow(tag: String, id: Int, notification: Notification) {
        synchronized(cancelled) { cancelled -= tag to id }
        manager.notify(tag, id, notification)
    }

    private fun cancel(tag: String, id: Int) {
        synchronized(cancelled) { cancelled += tag to id }
        manager.cancel(tag, id)
    }

    /** What shows, less what was cancelled here: Android takes a notification away a moment after. */
    private fun showing(): List<StatusBarNotification> {
        val listed = manager.activeNotifications.toList()
        synchronized(cancelled) {
            cancelled.retainAll(listed.map { it.tag to it.id }.toSet())
            return listed.filter { (it.tag to it.id) !in cancelled }
        }
    }

    /**
     * Android shows an app at most 50 notifications and drops any posted past that. Before a new
     * one, the member whose notifications hold the most loses one, so a flood, claimed or real,
     * pushes out only its author's own: first their oldest notice no sync has checked, then their
     * oldest. Ties go against whoever's was posted last.
     */
    private suspend fun makeRoomFor(tag: String, group: String) {
        if (active(CHILD_ID).any { it.tag == tag }) return
        val claimed = claims.tags()
        while (true) {
            val all = showing()
            val needed = if (all.any { it.id == SUMMARY_ID && it.tag == group }) 1 else 2
            if (all.size + needed <= ROOM) return
            val authors = all.filter { it.id == CHILD_ID }.groupBy { it.notification.extras.getString(EXTRA_AUTHOR) }.values
            val most = authors.maxWithOrNull(compareBy({ it.size }, { theirs -> theirs.maxOf { it.postTime } })) ?: return
            val going = most.minWith(compareBy({ it.tag !in claimed }, { it.notification.`when` }))
            cancel(going.tag, CHILD_ID)
            dropLoneSummaries()
        }
    }

    /** A summary whose notifications all went would otherwise stay on its own. */
    private fun dropLoneSummaries() {
        val groups = active(CHILD_ID).map { it.notification.group }.toSet()
        active(SUMMARY_ID).filter { it.notification.group !in groups }.forEach { cancel(it.tag, SUMMARY_ID) }
    }

    private fun clear(matches: (Bundle) -> Boolean) {
        (active(CHILD_ID) + active(SUMMARY_ID)).filter { matches(it.notification.extras) }.forEach { cancel(it.tag, it.id) }
    }

    private fun active(id: Int): List<StatusBarNotification> = showing().filter { it.id == id }

    private fun builder(workspace: NoticeWorkspace, subject: AlertSubject, from: ShownFrom): NotificationCompat.Builder {
        val (title, text) = when (subject) {
            is AlertSubject.Message -> messageTitle(subject) to subject.preview
            is AlertSubject.PageMention -> context.getString(
                R.string.mentioned_you_in_page,
                displayName(subject.authorName, subject.author),
                pageTitle(subject),
            ) to subject.preview
        }
        val extras = placeOf(workspace.id, subject)
        when (subject) {
            is AlertSubject.Message -> {
                extras.putString(EXTRA_AUTHOR, subject.author)
                extras.putString(EXTRA_MESSAGE, subject.message)
                extras.putString(EXTRA_FROM, from.name)
            }
            is AlertSubject.PageMention -> extras.putString(EXTRA_AUTHOR, subject.author)
        }
        val builder = privateBuilder(workspace)
            .setContentTitle(title)
            .setContentText(text.takeUnless { hidesText.value }.orEmpty().ifEmpty { context.getString(R.string.new_message) })
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setGroup(groupOf(workspace.id, subject))
            .setContentIntent(opening(workspace.id, subject, tagOf(workspace.id, subject)))
            .addExtras(extras)
        if (subject is AlertSubject.Message) builder.setDeleteIntent(swiping(workspace.id, subject, timesOutAtMs = null))
        return builder
    }

    /** The silent head of a conversation's group, titled by the place alone. */
    private fun summary(workspace: NoticeWorkspace, subject: AlertSubject): Notification = privateBuilder(workspace)
        .setContentTitle(
            when (subject) {
                is AlertSubject.Message -> if (subject.channelName.isEmpty()) displayName(subject.authorName, subject.author) else "#${subject.channelName}"
                is AlertSubject.PageMention -> pageTitle(subject)
            },
        )
        .setGroup(groupOf(workspace.id, subject))
        .setGroupSummary(true)
        .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
        .setContentIntent(opening(workspace.id, subject, groupOf(workspace.id, subject)))
        .addExtras(placeOf(workspace.id, subject))
        .build()

    /** On the workspace's channel, and only "New message" on the lock screen. */
    private fun privateBuilder(workspace: NoticeWorkspace): NotificationCompat.Builder {
        val channel = ensureChannel(MESSAGES_CHANNEL_PREFIX + workspace.id, workspace.name, NotificationManager.IMPORTANCE_HIGH)
        val lockScreen = NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_status_bar_logo)
            .setContentTitle(context.getString(R.string.new_message))
            .build()
        return NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_status_bar_logo)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(lockScreen)
            .setAutoCancel(true)
    }

    /** "Grace in #plans"; for a DM, or a conversation not known here yet, only who wrote. */
    private fun messageTitle(subject: AlertSubject.Message): String {
        val name = displayName(subject.authorName, subject.author)
        return if (subject.channelName.isEmpty()) name else context.getString(R.string.name_in_channel, name, subject.channelName)
    }

    private fun pageTitle(subject: AlertSubject.PageMention) = subject.pageTitle.ifEmpty { context.getString(R.string.untitled_page) }

    private fun opening(workspaceId: String, subject: AlertSubject, key: String): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        if (subject is AlertSubject.Message) intent.putExtra(EXTRA_WORKSPACE, workspaceId).putExtra(EXTRA_CHANNEL, subject.channel)
        return PendingIntent.getActivity(context, key.hashCode(), intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    /**
     * What Android sends when the notification goes other than by this app or a tap: swiped away,
     * cleared with the rest, or timed out after [timesOutAtMs]. One per notification, so a newer
     * one never changes what an older one's says.
     */
    private fun swiping(workspaceId: String, subject: AlertSubject.Message, timesOutAtMs: Long?): PendingIntent {
        val intent = Intent(context, NotificationSwipes::class.java)
            .setIdentifier(tagOf(workspaceId, subject))
            .putExtra(EXTRA_WORKSPACE, workspaceId)
            .putExtra(EXTRA_CHANNEL, subject.channel)
            .putExtra(EXTRA_MESSAGE, subject.message)
            // Always set, so a checked notice's never keeps the deadline its unchecked one had.
            .putExtra(EXTRA_TIMES_OUT_AT, timesOutAtMs ?: Long.MAX_VALUE)
        return PendingIntent.getBroadcast(context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    private fun more(count: Int): String? = if (count > 0) context.resources.getQuantityString(R.plurals.more_messages, count, count) else null

    private fun ensureChannel(id: String, name: String, importance: Int): String {
        val existing = manager.getNotificationChannel(id)
        if (existing == null || existing.name != name) manager.createNotificationChannel(NotificationChannel(id, name, importance))
        return id
    }

    companion object {
        private const val CHILD_ID = 1
        private const val CHECKING_ID = 2
        private const val SUMMARY_ID = 3
        private const val REMOVAL_ID = 4

        /** Android's limit of 50 notifications, less one for a check's own and one to spare. */
        private const val ROOM = 48

        /** Keeps this app's posts under Android's 5 a second, past which it drops updates. */
        private const val POST_GAP_MS = 250L
        private const val MESSAGES_CHANNEL_PREFIX = "messages-"
        private const val CHECKS_CHANNEL = "checks"
        private const val REMOVALS_CHANNEL = "removals"
        private const val EXTRA_WORKSPACE = "dev.shynewt.shyspace.workspace"
        private const val EXTRA_CHANNEL = "dev.shynewt.shyspace.channel"
        private const val EXTRA_CONVERSATION = "dev.shynewt.shyspace.conversation"
        private const val EXTRA_MESSAGE = "dev.shynewt.shyspace.message"
        private const val EXTRA_FROM = "dev.shynewt.shyspace.from"
        private const val EXTRA_AUTHOR = "dev.shynewt.shyspace.author"

        /** When a notice no sync checked times out, by [android.os.SystemClock.elapsedRealtime]. */
        private const val EXTRA_TIMES_OUT_AT = "dev.shynewt.shyspace.times_out_at"

        /** The extras every notification here has: its workspace and conversation. */
        private fun placeOf(workspaceId: String, subject: AlertSubject) = Bundle().apply {
            putString(EXTRA_WORKSPACE, workspaceId)
            putString(EXTRA_CONVERSATION, conversationOf(subject))
        }

        private fun conversationOf(subject: AlertSubject) = when (subject) {
            is AlertSubject.Message -> subject.channel
            is AlertSubject.PageMention -> subject.page
        }

        /** As the core keeps them: a page's mentions by one member, so no member's takes another's place. */
        private fun tagOf(workspaceId: String, subject: AlertSubject) = when (subject) {
            is AlertSubject.Message -> "$workspaceId/message:${subject.message}"
            is AlertSubject.PageMention -> "$workspaceId/page:${subject.page}/by:${subject.author}"
        }

        private fun groupOf(workspaceId: String, subject: AlertSubject) = "$workspaceId/${conversationOf(subject)}"

        private fun alertBehavior(isLoud: Boolean) =
            if (isLoud) NotificationCompat.GROUP_ALERT_ALL else NotificationCompat.GROUP_ALERT_SUMMARY

        private fun standsFor(extras: Bundle): Shown {
            val message = extras.getString(EXTRA_MESSAGE)
            if (message != null) return Shown.Message(message, ShownFrom.valueOf(required(extras, EXTRA_FROM)))
            return Shown.PageMention(required(extras, EXTRA_CONVERSATION), required(extras, EXTRA_AUTHOR))
        }

        private fun required(extras: Bundle, key: String) = checkNotNull(extras.getString(key)) { "every notification here has $key" }

        /** Shows the same, and goes at the same time: a checked notice no longer times out. */
        private fun Notification.showsSameAs(other: Notification) = timeoutAfter == other.timeoutAfter &&
            listOf(Notification.EXTRA_TITLE, Notification.EXTRA_TEXT, Notification.EXTRA_SUB_TEXT).all { key ->
                extras.getCharSequence(key)?.toString() == other.extras.getCharSequence(key)?.toString()
            }

        /**
         * The message whose notification [intent] says went at [nowMs], by
         * [android.os.SystemClock.elapsedRealtime]. None for a notice that timed out, which Android
         * reports the same way: it went unchecked, so the message's saved alert may still show it.
         */
        fun swipedBy(intent: Intent, nowMs: Long): SwipedMessage? {
            if (nowMs >= intent.getLongExtra(EXTRA_TIMES_OUT_AT, Long.MAX_VALUE)) return null
            val receipt = MessageReceipt(requiredExtra(intent, EXTRA_CHANNEL), requiredExtra(intent, EXTRA_MESSAGE))
            return SwipedMessage(requiredExtra(intent, EXTRA_WORKSPACE), receipt)
        }

        private fun requiredExtra(intent: Intent, key: String) = checkNotNull(intent.getStringExtra(key)) { "every swipe names its $key" }

        /** The conversation a tapped notification opens, if [intent] came from one. */
        fun openedBy(intent: Intent): OpenedConversation? {
            val workspaceId = intent.getStringExtra(EXTRA_WORKSPACE) ?: return null
            val channelId = intent.getStringExtra(EXTRA_CHANNEL) ?: return null
            return OpenedConversation(workspaceId, channelId)
        }
    }
}
