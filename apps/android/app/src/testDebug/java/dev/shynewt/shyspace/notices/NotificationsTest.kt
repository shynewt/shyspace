package dev.shynewt.shyspace.notices

import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.os.SystemClock
import android.service.notification.StatusBarNotification
import dev.shynewt.shyspace.R
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.Implementation
import org.robolectric.annotation.Implements
import org.robolectric.shadow.api.Shadow
import org.robolectric.shadows.ShadowNotificationManager
import uniffi.shy_core.AlertKind
import uniffi.shy_core.AlertReceipt
import uniffi.shy_core.AlertSubject
import uniffi.shy_core.MessageReceipt
import uniffi.shy_core.NotificationsAfterSync
import uniffi.shy_core.PendingAlert
import uniffi.shy_core.PendingAlerts
import uniffi.shy_core.RemovalNote
import uniffi.shy_core.Shown
import uniffi.shy_core.ShownCheck
import uniffi.shy_core.ShownFrom
import uniffi.shy_core.ShownNotice

/** Android's manager, which drops an app's updates while it posts more than 5 a second. */
@Implements(NotificationManager::class)
class ShadowDroppingUpdates : ShadowNotificationManager() {
    var isDroppingUpdates = false

    @Implementation
    override fun notify(tag: String?, id: Int, notification: Notification) {
        if (isDroppingUpdates && getNotification(tag, id) != null) return
        super.notify(tag, id, notification)
    }
}

/**
 * Android's manager, which takes a cancelled notification away a moment later: here once it's
 * asked again, or once [catchUp] says the moment has passed.
 */
@Implements(NotificationManager::class)
class ShadowLateCancels : ShadowNotificationManager() {
    var isLate = false
    private val asked = mutableListOf<Pair<String?, Int>>()

    val askedTwice get() = asked.groupingBy { it }.eachCount().filterValues { it > 1 }.keys

    @Implementation
    override fun cancel(tag: String?, id: Int) {
        asked += tag to id
        if (!isLate || asked.count { it == tag to id } > 1) super.cancel(tag, id)
    }

    fun catchUp() = asked.distinct().forEach { (tag, id) -> super.cancel(tag, id) }
}

/** Android's manager, counting the app's posts. */
@Implements(NotificationManager::class)
class ShadowCountingPosts : ShadowNotificationManager() {
    var posts = 0

    @Implementation
    override fun notify(tag: String?, id: Int, notification: Notification) {
        posts++
        super.notify(tag, id, notification)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
@OptIn(ExperimentalCoroutinesApi::class)
class NotificationsTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val context: Context = RuntimeEnvironment.getApplication()
    private val manager = context.getSystemService(NotificationManager::class.java)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val claims by lazy { NoticeClaims(folder.root.resolve("notice-claims.preferences_pb"), scope) }
    private val notifications by lazy { ShyNotifications(context, hidesText = MutableStateFlow(false), claims) }
    private val acme = NoticeWorkspace("a1b2c3d4e5f60718", "Acme")

    @After
    fun closeClaims() = scope.cancel()

    private fun message(channel: String, channelName: String, message: String, preview: String, author: String = "grace-id") = AlertSubject.Message(
        channel = channel, channelName = channelName, message = message, author = author, authorName = "Grace", preview = preview,
    )

    private fun notice(subject: AlertSubject, more: Int = 0, shouldSound: Boolean = true, isPlaceUnknown: Boolean = false, sentMs: Long = 1_000) =
        ShownNotice(
            subject = subject, more = more.toUShort(), shouldSound = shouldSound, sentMs = sentMs,
            isPlaceUnknown = isPlaceUnknown, removeAfterMs = 86_400_000,
        )

    private fun alert(subject: AlertSubject.Message, more: Int = 0, isLoud: Boolean = true, receivedMs: Long = 1_000) = PendingAlert(
        subject, more.toUInt(), isLoud = isLoud, receivedMs = receivedMs,
        receipt = AlertReceipt(AlertKind.MESSAGE, subject.channel, receivedMs, isLoud, emptyList()),
    )

    private fun active(): List<StatusBarNotification> = manager.activeNotifications.toList()

    private fun shown(tag: String): Notification = active().single { it.tag == tag }.notification

    private fun summaries() = active().filter { it.notification.flags and Notification.FLAG_GROUP_SUMMARY != 0 }

    private fun children() = active().filter { it.notification.flags and Notification.FLAG_GROUP_SUMMARY == 0 }

    private fun Notification.title() = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()

    private fun Notification.text() = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString()

    private fun Notification.subText() = extras.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString()

    /** Every group has its summary, and every summary a child. */
    private fun assertGroupsWhole() {
        assertEquals(children().map { it.notification.group }.toSet(), summaries().map { it.notification.group }.toSet())
    }

    @Test
    fun aNoticeSaysWhoAndWhereAndTheLockScreenOnlyThatAMessageCame() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?"), more = 2))

        val shown = shown("${acme.id}/message:m1")
        assertEquals("Grace in #plans", shown.title())
        assertEquals("lunch?", shown.text())
        assertEquals("+2 more", shown.subText())
        assertEquals(Notification.VISIBILITY_PRIVATE, shown.visibility)
        assertEquals("New message", shown.publicVersion.title())
        assertNull(shown.publicVersion.text())
        assertEquals("messages-${acme.id}", shown.channelId)
        assertEquals(86_400_000L, shown.timeoutAfter)
        val summary = summaries().single().notification
        assertEquals(Notification.VISIBILITY_PRIVATE, summary.visibility)
        assertEquals("New message", summary.publicVersion.title())
    }

    @Test
    fun everyNotificationShowsTheStatusBarIcon() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))

        val message = shown("${acme.id}/message:m1")
        val summary = summaries().single().notification
        val check = notifications.checkingInBackground().notification
        val icons = listOf(message, message.publicVersion, summary, summary.publicVersion, check).map { it.smallIcon.resId }
        assertEquals(List(icons.size) { R.drawable.ic_status_bar_logo }, icons)
    }

    @Test
    fun withTextHiddenANotificationSaysOnlyWhoAndWhere() = runTest {
        val hiding = ShyNotifications(context, hidesText = MutableStateFlow(true), claims)
        val mention = AlertSubject.PageMention(
            page = "page-id", pageTitle = "Plan", author = "grace-id", authorName = "Grace", preview = "see here", position = byteArrayOf(),
        )
        hiding.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        hiding.showAlert(acme, alert(message("ops-id", "ops", "m2", "deploy now")))
        hiding.showAlert(acme, PendingAlert(mention, 0u, isLoud = true, receivedMs = 1, receipt = AlertReceipt(AlertKind.PAGE_MENTION, "page-id", 1, true, emptyList())))
        val update = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Update(message("ops-id", "ops", "m2", "deploy later"))),
            alerts = PendingAlerts(emptyList(), 0u),
        )
        hiding.apply(acme, hiding.shownIn(acme.id).filter { it.tag.endsWith("m2") }, update)

        assertEquals("Grace in #plans", shown("${acme.id}/message:m1").title())
        assertEquals("Grace mentioned you in Plan", shown("${acme.id}/page:page-id/by:grace-id").title())
        assertTrue(children().all { it.notification.text() == "New message" })
        val everything = active().flatMap { notification ->
            val extras = notification.notification.extras
            extras.keySet().mapNotNull { key -> extras.getCharSequence(key)?.toString() }
        }
        assertTrue(everything.none { it.contains("lunch") || it.contains("deploy") || it.contains("see here") })
    }

    @Test
    fun turningTextHidingOnTakesTheTextOffNotificationsAlreadyShowingQuietly() = runTest {
        val hidesText = MutableStateFlow(false)
        val following = ShyNotifications(context, hidesText, claims)
        val mention = AlertSubject.PageMention(
            page = "page-id", pageTitle = "Plan", author = "grace-id", authorName = "Grace", preview = "see here", position = byteArrayOf(),
        )
        following.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?"), more = 2))
        following.showAlert(acme, alert(message("ops-id", "ops", "m2", "deploy now")))
        following.showAlert(acme, PendingAlert(mention, 0u, isLoud = true, receivedMs = 1, receipt = AlertReceipt(AlertKind.PAGE_MENTION, "page-id", 1, true, emptyList())))
        val follower = launch { following.followTextHiding() }
        advanceUntilIdle()
        assertEquals("while hiding is off, the text stays", "lunch?", shown("${acme.id}/message:m1").text())

        hidesText.value = true
        advanceUntilIdle()

        assertTrue(children().all { it.notification.text() == "New message" })
        val everything = active().flatMap { notification ->
            val extras = notification.notification.extras
            extras.keySet().mapNotNull { key -> extras.getCharSequence(key)?.toString() }
        }
        assertTrue(everything.none { it.contains("lunch") || it.contains("deploy") || it.contains("see here") })
        val notice = shown("${acme.id}/message:m1")
        assertEquals("Grace in #plans", notice.title())
        assertEquals("+2 more", notice.subText())
        assertEquals(86_400_000L, notice.timeoutAfter)
        assertTrue("taking the text off doesn't sound again", children().all { it.notification.flags and Notification.FLAG_ONLY_ALERT_ONCE != 0 })
        val swiped = ShyNotifications.swipedBy(shadowOf(notice.deleteIntent).savedIntent, SystemClock.elapsedRealtime())
        assertEquals(MessageReceipt("plans-id", "m1"), swiped?.receipt)
        assertEquals(Shown.Message("m1", ShownFrom.NOTICE), following.shownIn(acme.id).single { it.tag == "${acme.id}/message:m1" }.shown)
        assertGroupsWhole()
        follower.cancel()
    }

    @Test
    fun turningTextHidingOffLeavesThoseShowingWithoutText() = runTest {
        val hidesText = MutableStateFlow(false)
        val following = ShyNotifications(context, hidesText, claims)
        following.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val follower = launch { following.followTextHiding() }
        advanceUntilIdle()
        hidesText.value = true
        advanceUntilIdle()

        hidesText.value = false
        advanceUntilIdle()
        following.showNotice(acme, notice(message("ops-id", "ops", "m2", "deploy now")))

        assertEquals("New message", shown("${acme.id}/message:m1").text())
        assertEquals("deploy now", shown("${acme.id}/message:m2").text())
        follower.cancel()
    }

    @Test
    fun aNotificationPutAwayWhileHidingWaitsToPostStaysAway() = runTest {
        val hidesText = MutableStateFlow(false)
        val following = ShyNotifications(context, hidesText, claims)
        following.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val follower = launch { following.followTextHiding() }
        advanceUntilIdle()
        hidesText.value = true
        runCurrent()

        manager.cancel("${acme.id}/message:m1", 1)
        advanceUntilIdle()

        assertTrue("put away, it doesn't come back to sound again", children().isEmpty())
        follower.cancel()
    }

    @Test
    @Config(shadows = [ShadowCountingPosts::class])
    fun followingWithTextAlreadyHiddenDoesntPostTheNotificationsAgain() = runTest {
        val following = ShyNotifications(context, MutableStateFlow(true), claims)
        following.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val counting = Shadow.extract<ShadowCountingPosts>(manager)
        val postsBefore = counting.posts

        val follower = launch { following.followTextHiding() }
        advanceUntilIdle()

        assertEquals("each time the app opens it would post them all again", postsBefore, counting.posts)
        follower.cancel()
    }

    @Test
    fun aDirectMessageIsTitledByWhoWroteAndAnUnknownPlaceShowsNoText() = runTest {
        notifications.showNotice(acme, notice(message("dm-id", "", "m1", ""), isPlaceUnknown = true))

        val shown = shown("${acme.id}/message:m1")
        assertEquals("Grace", shown.title())
        assertEquals("New message", shown.text())
    }

    @Test
    fun aQuietMessageStaysBesideTheOthersAndOnlyDoesntSound() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m2", "at noon"), shouldSound = false))
        notifications.showAlert(acme, alert(message("plans-id", "plans", "m3", "or later"), isLoud = false))

        assertTrue(children().all { it.notification.channelId == "messages-${acme.id}" })
        assertEquals(NotificationManager.IMPORTANCE_HIGH, manager.getNotificationChannel("messages-${acme.id}").importance)
        assertEquals(Notification.GROUP_ALERT_ALL, shown("${acme.id}/message:m1").groupAlertBehavior)
        assertEquals(Notification.GROUP_ALERT_SUMMARY, shown("${acme.id}/message:m2").groupAlertBehavior)
        assertEquals(Notification.GROUP_ALERT_SUMMARY, shown("${acme.id}/message:m3").groupAlertBehavior)
        assertEquals("the summary never sounds", Notification.GROUP_ALERT_CHILDREN, summaries().single().notification.groupAlertBehavior)
        assertEquals(1, manager.notificationChannels.size)
    }

    @Test
    fun eachMessageShowsOnItsOwnGroupedByConversation() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m2", "at noon"), sentMs = 2_000))
        notifications.showAlert(acme, alert(message("plans-id", "plans", "m1", "lunch?"), receivedMs = 1_000))
        notifications.showNotice(acme, notice(message("ops-id", "ops", "m3", "deploy?")))

        assertEquals("an older saved alert doesn't take a newer notice's place", "at noon", shown("${acme.id}/message:m2").text())
        assertEquals("lunch?", shown("${acme.id}/message:m1").text())
        assertEquals(shown("${acme.id}/message:m1").group, shown("${acme.id}/message:m2").group)
        assertEquals(2, summaries().size)
        assertGroupsWhole()
        assertEquals(
            setOf(Shown.Message("m1", ShownFrom.SAVED_ALERT), Shown.Message("m2", ShownFrom.NOTICE), Shown.Message("m3", ShownFrom.NOTICE)),
            notifications.shownIn(acme.id).map { it.shown }.toSet(),
        )
        assertTrue(notifications.shownIn("ffff000011112222").isEmpty())
    }

    @Test
    fun aTappedNotificationOpensItsConversation() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))

        val opened = shadowOf(shown("${acme.id}/message:m1").contentIntent).savedIntent

        assertEquals(OpenedConversation(acme.id, "plans-id"), ShyNotifications.openedBy(opened))
    }

    @Test
    fun aSwipedNoticeDoesntComeBackAsItsSavedAlert() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val swiping = shadowOf(shown("${acme.id}/message:m1").deleteIntent).savedIntent

        val swiped = ShyNotifications.swipedBy(swiping, SystemClock.elapsedRealtime())

        assertEquals("the core confirms the message, so no alert shows it again", SwipedMessage(acme.id, MessageReceipt("plans-id", "m1")), swiped)
        val receiver = context.packageManager.queryBroadcastReceivers(swiping, 0).single().activityInfo
        assertEquals(NotificationSwipes::class.java.name, receiver.name)
        assertFalse("no other app can report a swipe", receiver.exported)
    }

    @Test
    fun eachNotificationsSwipeNamesItsOwnMessage() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showAlert(acme, alert(message("ops-id", "ops", "m2", "deploy?")))

        val swiped = listOf("m1", "m2").map { id ->
            ShyNotifications.swipedBy(shadowOf(shown("${acme.id}/message:$id").deleteIntent).savedIntent, SystemClock.elapsedRealtime())
        }

        assertEquals(listOf(MessageReceipt("plans-id", "m1"), MessageReceipt("ops-id", "m2")), swiped.map { it?.receipt })
    }

    @Test
    fun aNoticeThatTimesOutUncheckedIsntTakenForASwipe() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val going = shadowOf(shown("${acme.id}/message:m1").deleteIntent).savedIntent
        val timesOutAt = SystemClock.elapsedRealtime() + 86_400_000

        assertNotNull(ShyNotifications.swipedBy(going, timesOutAt - 1))
        assertNull(ShyNotifications.swipedBy(going, timesOutAt))
    }

    @Test
    fun aCheckedNoticeNoLongerTimesOutSoItsSwipeCountsAfterADay() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Update(message("plans-id", "plans", "m1", "lunch at noon?"))),
            alerts = PendingAlerts(emptyList(), 0u),
        )
        notifications.apply(acme, notifications.shownIn(acme.id), after)
        val swiping = shadowOf(shown("${acme.id}/message:m1").deleteIntent).savedIntent

        val swiped = ShyNotifications.swipedBy(swiping, SystemClock.elapsedRealtime() + 2 * 86_400_000L)

        assertEquals(SwipedMessage(acme.id, MessageReceipt("plans-id", "m1")), swiped)
    }

    @Test
    fun aPageMentionSaysWhereAndIsCheckedAfterASync() = runTest {
        val mention = AlertSubject.PageMention(
            page = "page-id", pageTitle = "Plan", author = "grace-id", authorName = "Grace", preview = "see here", position = byteArrayOf(),
        )
        val alert = PendingAlert(mention, 0u, isLoud = true, receivedMs = 1, receipt = AlertReceipt(AlertKind.PAGE_MENTION, "page-id", 1, true, emptyList()))

        notifications.showAlert(acme, alert)

        assertEquals("Grace mentioned you in Plan", shown("${acme.id}/page:page-id/by:grace-id").title())
        assertEquals(listOf(Shown.PageMention("page-id", "grace-id")), notifications.shownIn(acme.id).map { it.shown })
    }

    @Test
    fun eachMembersMentionInAPageShowsOnItsOwn() = runTest {
        val byGrace = AlertSubject.PageMention(
            page = "page-id", pageTitle = "Plan", author = "grace-id", authorName = "Grace", preview = "see here", position = byteArrayOf(),
        )
        val byMallory = byGrace.copy(author = "mallory-id", authorName = "Mallory", preview = "look here")

        for ((index, mention) in listOf(byGrace, byMallory).withIndex()) {
            val receipt = AlertReceipt(AlertKind.PAGE_MENTION, "page-id", index.toLong(), true, emptyList())
            notifications.showAlert(acme, PendingAlert(mention, 0u, isLoud = true, receivedMs = index.toLong(), receipt = receipt))
        }

        assertEquals(
            setOf(Shown.PageMention("page-id", "grace-id"), Shown.PageMention("page-id", "mallory-id")),
            notifications.shownIn(acme.id).map { it.shown }.toSet(),
        )
        assertEquals("Grace mentioned you in Plan", shown("${acme.id}/page:page-id/by:grace-id").title())
        assertGroupsWhole()
    }

    @Test
    fun afterASyncNotificationsAreUpdatedRemovedOrLeftAndWhatWaitedShows() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "words never written"), more = 2, sentMs = 5_000))
        notifications.showNotice(acme, notice(message("dm-id", "", "m2", "claimed")))
        notifications.showNotice(acme, notice(message("ops-id", "ops", "m3", "not synced yet")))
        notifications.showAlert(acme, alert(message("random-id", "random", "m4", "hello"), more = 3, receivedMs = 7_000))
        val shown = notifications.shownIn(acme.id).sortedBy { (it.shown as Shown.Message).message }
        val waited = alert(message("random-id", "random", "m5", "again"), isLoud = false)
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(
                ShownCheck.Update(message("plans-id", "plans", "m1", "what was written")),
                ShownCheck.Remove,
                ShownCheck.NotYet,
                ShownCheck.Update(message("random-id", "random", "m4", "hello, edited")),
            ),
            alerts = PendingAlerts(listOf(waited), 0u),
        )

        notifications.apply(acme, shown, after)

        val updated = shown("${acme.id}/message:m1")
        assertEquals("what was written", updated.text())
        assertNull("the stored message stands for itself, not the claimed count", updated.subText())
        assertEquals("it stays where it was in the list", 5_000L, updated.`when`)
        assertEquals("checked, it no longer times out", 0L, updated.timeoutAfter)
        assertTrue("an update doesn't sound again", updated.flags and Notification.FLAG_ONLY_ALERT_ONCE != 0)
        assertEquals("hello, edited", shown("${acme.id}/message:m4").text())
        assertEquals("a saved alert keeps its count", "+3 more", shown("${acme.id}/message:m4").subText())
        assertEquals(7_000L, shown("${acme.id}/message:m4").`when`)
        assertTrue(active().none { it.tag == "${acme.id}/message:m2" })
        assertEquals("not synced yet", shown("${acme.id}/message:m3").text())
        assertEquals("again", shown("${acme.id}/message:m5").text())
        assertEquals(Shown.Message("m5", ShownFrom.SAVED_ALERT), notifications.shownIn(acme.id).single { it.tag.endsWith("m5") }.shown)
        assertGroupsWhole()
    }

    @Test
    fun aCheckedNotificationThatWouldShowTheSameIsntPostedAgain() = runTest {
        notifications.showAlert(acme, alert(message("plans-id", "plans", "m1", "lunch?"), more = 1))
        val before = shown("${acme.id}/message:m1")
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Update(message("plans-id", "plans", "m1", "lunch?"))),
            alerts = PendingAlerts(emptyList(), 0u),
        )

        notifications.apply(acme, notifications.shownIn(acme.id), after)

        assertSame("Android drops updates past a few a second", before, shown("${acme.id}/message:m1"))
    }

    @Test
    fun aNotificationPutAwayBeforeItsCheckStaysAway() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        val shown = notifications.shownIn(acme.id)
        manager.cancel("${acme.id}/message:m1", 1)
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Update(message("plans-id", "plans", "m1", "lunch?"))),
            alerts = PendingAlerts(emptyList(), 0u),
        )

        notifications.apply(acme, shown, after)

        assertTrue(children().isEmpty())
        assertGroupsWhole()
    }

    @Test
    fun openingAConversationTakesItsNotificationsAway() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m2", "at noon")))
        notifications.showNotice(acme, notice(message("ops-id", "ops", "m3", "deploy?")))

        notifications.clearConversation(acme.id, "plans-id")

        assertEquals(listOf("${acme.id}/message:m3"), children().map { it.tag })
        assertGroupsWhole()
    }

    @Test
    fun aWorkspaceThatLeftThePhoneTakesItsNotificationsAndChannelAlong() = runTest {
        val other = NoticeWorkspace("ffff000011112222", "Other")
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showNotice(other, notice(message("ops-id", "ops", "m2", "deploy?")))

        assertEquals(setOf(acme.id, other.id), notifications.workspaces())

        notifications.clearWorkspace(acme.id)

        assertEquals(setOf(other.id), notifications.workspaces())
        assertEquals(listOf("${other.id}/message:m2"), children().map { it.tag })
        assertGroupsWhole()
        assertEquals(listOf("messages-${other.id}"), manager.notificationChannels.map { it.id })
    }

    @Test
    fun aCheckSaysWhichMessagesItsNotificationsNowShowAsStored() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m2", "claimed")))
        notifications.showNotice(acme, notice(message("ops-id", "ops", "m3", "not synced yet")))
        notifications.showAlert(acme, alert(message("random-id", "random", "m4", "hello")))
        val shown = notifications.shownIn(acme.id).sortedBy { (it.shown as Shown.Message).message }
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(
                ShownCheck.Update(message("plans-id", "plans", "m1", "lunch at noon?")),
                ShownCheck.Remove,
                ShownCheck.NotYet,
                ShownCheck.Update(message("random-id", "random", "m4", "hello")),
            ),
            alerts = PendingAlerts(emptyList(), 0u),
        )

        val shownAsStored = notifications.apply(acme, shown, after)

        assertEquals(listOf(MessageReceipt("plans-id", "m1"), MessageReceipt("random-id", "m4")), shownAsStored)
    }

    @Test
    @Config(shadows = [ShadowDroppingUpdates::class])
    fun aConfirmedNoticeWhoseUpdateWasDroppedIsntEvictedAsAClaim() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?"), sentMs = 1))
        val checked = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Update(message("plans-id", "plans", "m1", "lunch?"))),
            alerts = PendingAlerts(emptyList(), 0u),
        )
        val android = Shadow.extract<ShadowDroppingUpdates>(manager)
        android.isDroppingUpdates = true
        val shownAsStored = notifications.apply(acme, notifications.shownIn(acme.id), checked)
        android.isDroppingUpdates = false

        repeat(47) { index ->
            notifications.showNotice(acme, notice(message("busy-id", "busy", "claim$index", "claimed"), sentMs = 100L + index))
        }

        assertTrue("the update didn't show, so the core keeps its alert", shownAsStored.isEmpty())
        assertTrue(active().any { it.tag == "${acme.id}/message:m1" })
        assertGroupsWhole()
    }

    @Test
    fun aCheckForgetsWhichNotificationsWereUncheckedNoticesOnceTheyGo() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m2", "at noon")))
        manager.cancel("${acme.id}/message:m1", 1)
        val nothingShown = NotificationsAfterSync(emptyList(), emptyList(), PendingAlerts(emptyList(), 0u))

        notifications.apply(acme, emptyList(), nothingShown)

        assertEquals(setOf("${acme.id}/message:m2"), claims.tags())
    }

    @Test
    fun postsAreSpacedSoAndroidDoesntDropUpdates() = runTest {
        val paced = ShyNotifications(context, hidesText = MutableStateFlow(false), claims, Pacer(250, clock = { testScheduler.currentTime }))
        repeat(3) { index -> paced.showNotice(acme, notice(message("plans-id", "plans", "m$index", "lunch?"))) }
        assertEquals("three messages and their summary", 750L, testScheduler.currentTime)
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Update(message("plans-id", "plans", "m0", "lunch at noon?"))),
            alerts = PendingAlerts(emptyList(), 0u),
        )

        paced.apply(acme, paced.shownIn(acme.id).filter { it.tag.endsWith("m0") }, after)

        assertEquals("the update, then a look at what shows", 1_250L, testScheduler.currentTime)
    }

    @Test
    fun pastAndroidsLimitTheOldestUncheckedNoticeMakesRoomFirst() = runTest {
        repeat(20) { index ->
            notifications.showAlert(acme, alert(message("c$index", "c$index", "alert$index", "checked"), receivedMs = index.toLong()))
        }
        repeat(12) { index ->
            notifications.showNotice(acme, notice(message("busy-id", "busy", "claim$index", "claimed"), sentMs = 100L + index))
        }

        assertEquals(48, active().size)
        assertEquals("every checked message still shows", 20, children().count { it.tag.contains("alert") })
        assertEquals((5 until 12).map { "${acme.id}/message:claim$it" }.toSet(), children().filter { it.tag.contains("claim") }.map { it.tag }.toSet())
        assertGroupsWhole()
    }

    @Test
    fun withNoUncheckedNoticeTheOldestNotificationMakesRoomAndTakesItsSummaryAlong() = runTest {
        repeat(26) { index ->
            notifications.showAlert(acme, alert(message("c$index", "c$index", "alert$index", "checked"), receivedMs = index.toLong()))
        }

        assertEquals(48, active().size)
        assertEquals((2 until 26).map { "${acme.id}/message:alert$it" }.toSet(), children().map { it.tag }.toSet())
        assertGroupsWhole()
    }

    @Test
    fun pastAndroidsLimitOneMembersFloodPushesOutOnlyTheirOwn() = runTest {
        repeat(5) { index ->
            notifications.showAlert(acme, alert(message("c$index", "c$index", "alice$index", "real", author = "alice-id"), receivedMs = index.toLong()))
        }
        repeat(60) { index ->
            notifications.showAlert(acme, alert(message("flood-id", "flood", "flood$index", "spam", author = "mallory-id"), receivedMs = 100L + index))
        }
        notifications.showNotice(acme, notice(message("flood-id", "flood", "claim", "spam", author = "mallory-id"), sentMs = 1))

        assertEquals(48, active().size)
        assertEquals("everyone else's still show", 5, children().count { it.tag.contains("alice") })
        assertTrue("the flooder's newest shows", active().any { it.tag.endsWith("flood59") })
        assertGroupsWhole()
    }

    @Test
    @Config(shadows = [ShadowLateCancels::class])
    fun makingRoomCountsWhatItCancelledBeforeAndroidCatchesUp() = runTest {
        repeat(24) { index ->
            notifications.showAlert(acme, alert(message("c$index", "c$index", "alert$index", "checked"), receivedMs = index.toLong()))
        }
        val android = Shadow.extract<ShadowLateCancels>(manager)
        android.isLate = true

        notifications.showAlert(acme, alert(message("new-id", "new", "newest", "checked"), receivedMs = 100))
        android.catchUp()

        assertEquals("nothing cancelled twice", emptySet<Pair<String?, Int>>(), android.askedTwice)
        assertEquals((1 until 24).map { "${acme.id}/message:alert$it" }.toSet() + "${acme.id}/message:newest", children().map { it.tag }.toSet())
        assertGroupsWhole()
    }

    @Test
    @Config(shadows = [ShadowLateCancels::class])
    fun aNoticeRemovedAndShownAgainAsItsSavedAlertShowsBeforeAndroidCatchesUp() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "claimed")))
        Shadow.extract<ShadowLateCancels>(manager).isLate = true
        val after = NotificationsAfterSync(
            notices = emptyList(),
            shown = listOf(ShownCheck.Remove),
            alerts = PendingAlerts(listOf(alert(message("plans-id", "plans", "m1", "what was written"))), 0u),
        )

        notifications.apply(acme, notifications.shownIn(acme.id), after)

        assertEquals(listOf(Shown.Message("m1", ShownFrom.SAVED_ALERT)), notifications.shownIn(acme.id).map { it.shown })
        assertGroupsWhole()
    }

    @Test
    @Config(shadows = [ShadowLateCancels::class])
    fun aSummaryLeftAloneByACheckGoesBeforeAndroidCatchesUp() = runTest {
        notifications.showNotice(acme, notice(message("plans-id", "plans", "m1", "lunch?")))
        notifications.showNotice(acme, notice(message("ops-id", "ops", "m2", "deploy?")))
        val android = Shadow.extract<ShadowLateCancels>(manager)
        android.isLate = true
        val removed = NotificationsAfterSync(emptyList(), listOf(ShownCheck.Remove), PendingAlerts(emptyList(), 0u))

        notifications.apply(acme, notifications.shownIn(acme.id).filter { it.tag.endsWith("m1") }, removed)
        android.catchUp()

        assertEquals(listOf("${acme.id}/message:m2"), children().map { it.tag })
        assertGroupsWhole()
    }

    @Test
    fun aRemovalSaysWhichWorkspaceIsGoneUntilItsReadAndNothingOnTheLockScreen() = runTest {
        notifications.showRemoval(RemovalNote(acme.id, "Acme", isOnlyThisDevice = false))
        notifications.showRemoval(RemovalNote("beta-id", "Beta", isOnlyThisDevice = true))

        val removed = shown(acme.id)
        assertEquals("You were removed from Acme", removed.title())
        assertEquals("shyspace deleted the workspace from this phone.", removed.text())
        assertEquals(Notification.VISIBILITY_PRIVATE, removed.visibility)
        assertNull("it opens the app, not a conversation", ShyNotifications.openedBy(shadowOf(removed.contentIntent).savedIntent))
        val phoneRemoved = shown("beta-id")
        assertEquals("This phone was removed from Beta", phoneRemoved.title())
        assertEquals("shyspace deleted the workspace from this phone. Your other devices still have it.", phoneRemoved.text())

        // Letting go of the deleted workspace's messages leaves the news of it.
        notifications.clearWorkspace(acme.id)
        assertEquals(2, active().size)
        notifications.clearRemoval(acme.id)

        assertEquals(listOf("beta-id"), active().map { it.tag })
        assertEquals(emptySet<String>(), notifications.workspaces())
    }
}
