package dev.shynewt.shyspace.notices

import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.createAcme
import dev.shynewt.shyspace.testCore
import java.util.Base64
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import uniffi.shy_ffi.ShyException

/** The distributors a test phone has, and what was asked of them. */
class FakeDistributors(var installed: List<String>) : PushDistributors {
    override val ownPackage = OWN_PACKAGE

    var savedDistributor: String? = null

    /** What registering throws, as a failure anywhere in a refresh would. */
    var registerFailure: Exception? = null
    val registered = mutableMapOf<String, String>()
    val labels = mutableListOf<String>()
    val unregistered = mutableListOf<String>()

    override fun available() = installed

    override fun saved() = savedDistributor

    override fun phoneDefault(): String? = null

    override fun save(distributor: String) {
        savedDistributor = distributor
    }

    override fun register(instance: String, label: String, vapidKey: String) {
        registerFailure?.let { throw it }
        registered[instance] = vapidKey
        labels += label
    }

    override fun unregister(instance: String) {
        unregistered += instance
        registered.remove(instance)
    }
}

class FakeChecks : BackgroundChecks {
    var everyMinutes: Long? = null

    override fun every(minutes: Long) {
        everyMinutes = minutes
    }

    override fun stop() {
        everyMinutes = null
    }
}

/** An RFC 8291 receiver key (the P-256 base point) and auth secret, base64url, as a push service reports them. */
val pushKey: String = Base64.getUrlEncoder().withoutPadding().encodeToString(
    (
        "04" +
            "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296" +
            "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
        ).chunked(2).map { it.toInt(16).toByte() }.toByteArray(),
)
val pushAuth: String = Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(16) { 7 })
const val ENDPOINT = "https://fcm.googleapis.com/fcm/send/abc:APA91b-token"
const val OWN_PACKAGE = "dev.shynewt.shyspace"

class PushSetupTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val settings by lazy { NoticeSettings(folder.root.resolve("notices.preferences_pb"), scope) }
    private val checks = FakeChecks()
    private val inbox by lazy { NoticeInbox(folder.root.resolve("notices")) }
    private val notifications = FakeNotifications()
    private val ntfy = "io.heckel.ntfy"
    private var areNotificationsEnabled = true

    private fun handling(core: ShyCore) = NoticeHandling(core, inbox, notifications, FakeQueue(), ConversationOnScreen(), updateRemovals = {}, log = {})

    private fun pushSetup(core: ShyCore, distributors: FakeDistributors, areNoticesSent: Boolean = true) = PushSetup(
        core,
        settings,
        distributors,
        checks,
        handling(core),
        label = "shyspace",
        areNotificationsEnabled = { areNotificationsEnabled },
        areNoticesSent = areNoticesSent,
    )

    @After
    fun closeSettings() = scope.cancel()

    @Test
    fun withPlayServicesEachWorkspaceRegistersThroughTheAppsOwnWayUnderARandomName() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        val setup = pushSetup(core, distributors)

        setup.refresh()

        assertEquals(OWN_PACKAGE, distributors.savedDistributor)
        val (instance, vapidKey) = distributors.registered.entries.single()
        assertNotEquals(acme.workspaceId(), instance)
        assertEquals(acme.workspaceId(), settings.workspaceOf(instance))
        assertEquals(acme.noticeVapidKey(), vapidKey)
        assertEquals("the distributor never learns a workspace's name", listOf("shyspace"), distributors.labels)
        assertEquals(PushStatus.WORKING, setup.status.value)
        assertEquals(60L, checks.everyMinutes)
    }

    @Test
    fun withNoWayToPushNothingIsRegisteredAndChecksComeOften() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(emptyList())
        val setup = pushSetup(core, distributors)

        setup.refresh()

        assertEquals(PushStatus.NO_WAY_TO_PUSH, setup.status.value)
        assertTrue(distributors.registered.isEmpty())
        assertNull(acme.noticeVapidKey())
        assertEquals(15L, checks.everyMinutes)
    }

    @Test
    fun untilNoticesAreSentAPhoneStillRegistersButSaysOnlyChecksBringThem() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        val setup = pushSetup(core, distributors, areNoticesSent = false)

        setup.refresh()
        setup.onNewEndpoint(settings.instanceOf(acme.workspaceId()), ENDPOINT, pushKey, pushAuth)

        assertEquals("ready the day notices are sent", acme.noticeVapidKey(), distributors.registered.values.single())
        assertEquals(PushStatus.CHECKS_ONLY, setup.status.value)
        assertEquals(15L, checks.everyMinutes)
    }

    @Test
    fun untilNoticesAreSentNoPhoneIsOfferedNtfy() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(emptyList())
        val setup = pushSetup(core, distributors, areNoticesSent = false)

        setup.refresh()
        assertEquals(PushStatus.CHECKS_ONLY, setup.status.value)

        distributors.installed = listOf(OWN_PACKAGE)
        setup.refresh()
        setup.onFailed(settings.instanceOf(acme.workspaceId()))
        assertEquals("a refused registration changes nothing either", PushStatus.CHECKS_ONLY, setup.status.value)
        assertEquals(15L, checks.everyMinutes)

        areNotificationsEnabled = false
        setup.refresh()
        assertEquals(PushStatus.OFF, setup.status.value)
        assertNull(checks.everyMinutes)
    }

    @Test
    fun aDistributorInstalledLaterTakesOverWithANewRegistration() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        val setup = pushSetup(core, distributors)
        setup.refresh()
        val first = checkNotNull(acme.noticeVapidKey())

        distributors.installed = listOf(OWN_PACKAGE, ntfy)
        setup.refresh()

        assertEquals(ntfy, distributors.savedDistributor)
        val second = checkNotNull(acme.noticeVapidKey())
        assertNotEquals(first, second)
        assertEquals(second, distributors.registered.values.single())
        setup.refresh()
        assertEquals(second, acme.noticeVapidKey())
    }

    @Test
    fun notificationsTurnedOffInAndroidWithdrawTheRegistrationAndStopChecks() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        val setup = pushSetup(core, distributors)
        setup.refresh()
        val instance = settings.instanceOf(acme.workspaceId())
        inbox.addWaiting(acme.workspaceId(), ByteArray(NOTICE_BYTES))

        areNotificationsEnabled = false
        setup.refresh()

        assertEquals(PushStatus.OFF, setup.status.value)
        assertEquals(listOf(instance), distributors.unregistered)
        assertNull(acme.noticeVapidKey())
        assertNull(checks.everyMinutes)
        assertNull("a push still on its way is let go", settings.workspaceOf(instance))
        assertTrue("no notice waits on keys that are gone", inbox.waiting(acme.workspaceId()).isEmpty())
    }

    @Test
    fun whatThePushServiceAnswersDecidesTheLine() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        val setup = pushSetup(core, distributors)
        setup.refresh()
        val instance = settings.instanceOf(acme.workspaceId())

        setup.onNewEndpoint(instance, ENDPOINT, pushKey, pushAuth)
        assertEquals(PushStatus.WORKING, setup.status.value)

        setup.onFailed(instance)
        assertEquals(PushStatus.NO_WAY_TO_PUSH, setup.status.value)
        assertNull(acme.noticeVapidKey())
        assertEquals(15L, checks.everyMinutes)

        setup.refresh()
        val again = settings.instanceOf(acme.workspaceId())
        assertNotEquals("registering again makes a new name", instance, again)
        setup.onNewEndpoint(instance, ENDPOINT, pushKey, pushAuth)
        assertEquals("the old name's answer no longer counts", PushStatus.NO_WAY_TO_PUSH, setup.status.value)
        setup.onNewEndpoint(again, ENDPOINT, pushKey, pushAuth)
        assertEquals(PushStatus.WORKING, setup.status.value)
        assertEquals(60L, checks.everyMinutes)
    }

    @Test
    fun anEndpointTheCoreRefusesCountsAsNoWayToPush() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val setup = pushSetup(core, FakeDistributors(listOf(OWN_PACKAGE)))
        setup.refresh()

        setup.onNewEndpoint(settings.instanceOf(acme.workspaceId()), "http://push.example/x", pushKey, pushAuth)

        assertEquals(PushStatus.NO_WAY_TO_PUSH, setup.status.value)
    }

    @Test
    fun withNoWorkspaceThereIsNoLineAndNoChecks() = runBlocking {
        val setup = pushSetup(testCore(folder.newFolder()), FakeDistributors(listOf(OWN_PACKAGE)))

        setup.refresh()

        assertNull(setup.status.value)
        assertNull(checks.everyMinutes)
    }

    @Test
    fun aRegistrationThePushServiceEndsLetsGoOfTheNoticesKeptForIt() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val setup = pushSetup(core, FakeDistributors(listOf(OWN_PACKAGE)))
        setup.refresh()
        val instance = settings.instanceOf(acme.workspaceId())
        inbox.addArrived(acme.workspaceId(), ByteArray(NOTICE_BYTES))
        inbox.addWaiting(acme.workspaceId(), ByteArray(NOTICE_BYTES))

        setup.onFailed(instance)

        assertNull(settings.workspaceOf(instance))
        assertTrue(inbox.workspaces().isEmpty())
        handling(core).syncAndCheck(acme.workspaceId(), 5_000)
        assertEquals("checks go on, and saved alerts still show", listOf(acme.workspaceId()), notifications.appliedIn)
    }

    @Test
    fun aWorkspaceRemovedFromThePhoneStopsItsPushesAndLeavesNothingBehind() = runBlocking {
        val core = testCore(folder.newFolder())
        val workspaceId = core.createAcme().use { it.workspaceId() }
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        val setup = pushSetup(core, distributors)
        setup.refresh()
        val instance = settings.instanceOf(workspaceId)
        inbox.addArrived(workspaceId, ByteArray(NOTICE_BYTES))
        notifications.withChannels += workspaceId

        core.app.leave(workspaceId)
        setup.refresh()

        assertEquals(listOf(instance), distributors.unregistered)
        assertNull(settings.workspaceOf(instance))
        assertTrue(settings.workspaces().isEmpty())
        assertTrue(inbox.workspaces().isEmpty())
        assertEquals(listOf(workspaceId), notifications.cleared)
        assertNull(setup.status.value)
    }

    @Test
    fun aRefreshThatFailsStillLeavesTheChecksToRun() = runBlocking {
        val core = testCore(folder.newFolder())
        val acme = core.createAcme()
        val distributors = FakeDistributors(listOf(OWN_PACKAGE))
        distributors.registerFailure = ShyException.Failed("registering failed")
        val failures = mutableListOf<String>()

        pushSetup(core, distributors).checkInBackground(5_000) { failures += it }

        assertEquals(listOf("registering failed"), failures)
        assertEquals(listOf(acme.workspaceId()), notifications.appliedIn)
    }
}
