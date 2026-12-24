package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.ui.Logo
import dev.shynewt.shyspace.features.onboarding.WelcomeScreen
import dev.shynewt.shyspace.features.onboarding.LinkStep
import dev.shynewt.shyspace.features.onboarding.LinkScreen
import dev.shynewt.shyspace.features.onboarding.Viewfinder
import org.robolectric.Shadows.shadowOf
import org.robolectric.RuntimeEnvironment
import android.content.pm.PackageManager
import android.Manifest
import androidx.compose.runtime.Composable
import android.provider.Settings
import com.github.takahirom.roborazzi.captureRoboImage
import dev.shynewt.shyspace.features.channel.ChannelScreen
import dev.shynewt.shyspace.features.activity.ActivityScreen
import dev.shynewt.shyspace.features.activity.ActivityState
import dev.shynewt.shyspace.features.channel.ChannelState
import dev.shynewt.shyspace.features.notices.NotificationsSection
import dev.shynewt.shyspace.notices.PushStatus
import uniffi.shy_core.InboxItem
import uniffi.shy_core.InboxReason
import dev.shynewt.shyspace.features.channel.ThreadScreen
import dev.shynewt.shyspace.features.channel.ThreadState
import dev.shynewt.shyspace.features.home.HomeScreen
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.home.LockCheck
import dev.shynewt.shyspace.features.home.RemovalNotice
import dev.shynewt.shyspace.features.home.Removable
import dev.shynewt.shyspace.features.home.DevelopmentWorkspaceTools
import dev.shynewt.shyspace.MainTab
import dev.shynewt.shyspace.MainTabBar
import dev.shynewt.shyspace.features.settings.DevicesScreen
import dev.shynewt.shyspace.features.settings.DevicesState
import dev.shynewt.shyspace.features.settings.YouScreen
import dev.shynewt.shyspace.features.settings.testDevice
import dev.shynewt.shyspace.ui.Avatar
import dev.shynewt.shyspace.ui.Badge
import dev.shynewt.shyspace.ui.BadgeTone
import dev.shynewt.shyspace.ui.CountBadge
import dev.shynewt.shyspace.ui.DayDivider
import dev.shynewt.shyspace.ui.SectionLabel
import dev.shynewt.shyspace.ui.ConfirmDialog
import dev.shynewt.shyspace.ui.ConfirmDialogContent
import dev.shynewt.shyspace.ui.ConfirmTone
import dev.shynewt.shyspace.ui.NoticeAction
import dev.shynewt.shyspace.ui.NoticeIconAction
import dev.shynewt.shyspace.ui.OtherChoice
import dev.shynewt.shyspace.ui.NoticeCard
import dev.shynewt.shyspace.ui.NoticeDialogContent
import dev.shynewt.shyspace.ui.NoticeTone
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.ui.Alignment
import androidx.compose.ui.res.painterResource
import dev.shynewt.shyspace.R
import androidx.compose.foundation.layout.padding
import androidx.compose.ui.Modifier
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.layout.Box
import androidx.compose.material3.MaterialTheme
import dev.shynewt.shyspace.ui.theme.LocalShyColors
import uniffi.shy_core.NotifyLevel
import dev.shynewt.shyspace.sampleChannel
import dev.shynewt.shyspace.sampleMember
import dev.shynewt.shyspace.sampleMessage
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import uniffi.shy_core.ChannelKind
import uniffi.shy_core.Reaction
import uniffi.shy_core.Platform
import uniffi.shy_core.PrivateAccess
import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.features.channel.WriteGate
import dev.shynewt.shyspace.features.sync.SyncLine
import uniffi.shy_core.Management
import uniffi.shy_core.PrivateMembers
import uniffi.shy_core.RemovalNote
import uniffi.shy_core.WorkspaceItem
import dev.shynewt.shyspace.features.channel.ChannelMembers
import dev.shynewt.shyspace.features.channel.PrivateMembersContent

/**
 * Every screen as a picture, light and dark, at a large phone's size. Renders only with
 * `make screens` (Roborazzi's record mode); in other test runs it draws nothing.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w412dp-h892dp-xxhdpi")
class ScreenImages {
    @Before
    fun turnAnimationsOff() {
        // As on a phone with animations off. Nothing else stops a spinner here: it turns until the heap runs out.
        Settings.Global.putFloat(RuntimeEnvironment.getApplication().contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 0f)
    }

    private fun capture(name: String, content: @Composable () -> Unit) {
        for (isDark in listOf(false, true)) {
            val theme = if (isDark) "dark" else "light"
            captureRoboImage("build/outputs/roborazzi/$name-$theme.png") {
                ShyTheme(isDark = isDark) {
                    // As in the app, where every screen sits on the theme's background.
                    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) { content() }
                }
            }
        }
    }

    private val minute = 60_000L
    private val MENTION_AND_LINK = "[@Linus](shy://member/linus) the jump is in the docs too: [the docs](https://example.com)"
    // This morning at 8, so the day reads "Today" as it would in use.
    private val start = java.time.LocalDate.now().atTime(8, 0).atZone(java.time.ZoneId.systemDefault()).toInstant().toEpochMilli()

    @Test
    fun home() = capture("home") {
        HomeScreen(
            state = HomeState.Ready(
                workspaceId = "w1",
                workspaceName = "Acme",
                channels = listOf(
                    sampleChannel("general", unread = 4u),
                    sampleChannel("design", unread = 2u, mentions = 1u),
                    sampleChannel("releases"),
                    sampleChannel("random"),
                    sampleChannel("leads", kind = ChannelKind.PRIVATE),
                    sampleChannel("watercooler", unread = 9u).copy(notify = NotifyLevel.NOTHING),
                    sampleChannel("notes", kind = ChannelKind.NOTES),
                    sampleChannel("dm-grace", unread = 1u, kind = ChannelKind.DM, dmMembers = listOf("grace")),
                    sampleChannel("dm-linus", kind = ChannelKind.DM, dmMembers = listOf("linus")),
                    sampleChannel("dm-helper", kind = ChannelKind.DM, dmMembers = listOf("helper")),
                ),
                openFailures = emptyList(),
                members = listOf(sampleMember("grace", "Grace Hopper"), sampleMember("linus", "Linus"), sampleMember("helper", "Helper", isBot = true)),
            ),
            onOpenChannel = { _, _ -> },
            onRetry = {},
            onTryAgain = {},
            onRemoveFromDevice = {},
            bottomBar = { MainTabBar(MainTab.HOME, activityCount = 2, onSelect = {}) },
            noWorkspaceContent = {},
        )
    }

    @Test
    fun activity() = capture("activity") {
        ActivityScreen(
            state = ActivityState(
                attention = listOf(
                    InboxItem(
                        sampleMessage("9", "Grace", "linking", start + 31 * minute).copy(channel = "general"),
                        channelName = "general",
                        threadRoot = null,
                        reason = InboxReason.MENTION,
                    ),
                    InboxItem(
                        sampleMessage("8", "Linus", "noon", start + 9 * minute).copy(channel = "design"),
                        channelName = "design",
                        threadRoot = "3",
                        reason = InboxReason.THREAD_REPLY,
                    ),
                ),
                previews = mapOf(
                    "9" to "@Ada can you check how the check code looks on your phone before the release?",
                    "8" to "Noon works for me.",
                ),
                unreadChannels = listOf(sampleChannel("random", unread = 3u), sampleChannel("design", unread = 4u, mentions = 1u)),
                isLoading = false,
            ),
            channels = listOf(sampleChannel("general"), sampleChannel("design"), sampleChannel("random")),
            members = emptyList(),
            onOpenItem = { _, _ -> },
            onOpenChannel = { _, _ -> },
            onMarkRead = {},
            bottomBar = { MainTabBar(MainTab.ACTIVITY, activityCount = 2, onSelect = {}) },
        )
    }

    @Test
    fun activityCaughtUp() = capture("activity-caught-up") {
        ActivityScreen(
            state = ActivityState(isLoading = false),
            channels = emptyList(),
            members = emptyList(),
            onOpenItem = { _, _ -> },
            onOpenChannel = { _, _ -> },
            onMarkRead = {},
            bottomBar = { MainTabBar(MainTab.ACTIVITY, activityCount = 0, onSelect = {}) },
        )
    }

    @Test
    fun channel() = capture("channel") { generalChannel() }

    @Test
    fun channelSyncCard() = capture("channel-sync-card") { generalChannel(syncLine = lastingProblem()) }

    @Composable
    private fun generalChannel(syncLine: SyncLine? = null) {
        val messages = listOf(
            sampleMessage("1", "Ada", "Morning! The new build is on the bucket.", start),
            sampleMessage("2", "Ada", "Can someone try linking a phone?", start + minute),
            sampleMessage("3", "Grace", "On it. Mine is a Pixel, I'll report back here.", start + 5 * minute, replyCount = 3u),
            sampleMessage(
                "4", "Linus", "Works on my tablet too, though the composer jumps when the keyboard opens.", start + 12 * minute,
                reactions = listOf(Reaction(emoji = "👍", count = 2u, mine = true)),
            ),
            sampleMessage("5", "Ada", "Thanks, I'll look at the keyboard jump.", start + 14 * minute),
            sampleMessage("6", "Grace", MENTION_AND_LINK, start + 20 * minute),
            sampleMessage("7", "Helper", "I summarised the thread above.", start + 21 * minute).copy(authorIsBot = true),
        )
        ChannelScreen(
            title = "#general",
            state = ChannelState(
                messages = messages.reversed(),
                plainTexts = mapOf("6" to "@Linus the jump is in the docs too: the docs"),
                isLoading = false,
                channel = sampleChannel("general"),
                syncLine = syncLine,
            ),
            onBack = {},
            onSend = { true },
            onSeen = {},
            onEdit = { _, _ -> true },
            onReact = { _, _, _ -> },
            onDelete = {},
            onLoadOlder = {},
            onOpenThread = {},
            onNotifyLevel = {},
            onTryAgain = {},
        )
    }

    @Test
    fun thread() = capture("thread") { pixelThread() }

    @Test
    fun threadSyncCard() = capture("thread-sync-card") { pixelThread(syncLine = lastingProblem()) }

    @Composable
    private fun pixelThread(syncLine: SyncLine? = null) {
        ThreadScreen(
            channelTitle = "#general",
            state = ThreadState(
                root = sampleMessage("3", "Grace", "On it. Mine is a Pixel, I'll report back here.", start + 5 * minute, replyCount = 2u),
                replies = listOf(
                    sampleMessage("9", "Grace", "Linking worked first time. The check code matched.", start + 31 * minute),
                    sampleMessage("8", "Ada", "Tell me how the check code looks on yours.", start + 9 * minute),
                ),
                isLoading = false,
                syncLine = syncLine,
            ),
            onBack = {}, onReply = { true }, onSeen = {}, onEdit = { _, _ -> true }, onReact = { _, _, _ -> }, onDelete = {}, onTryAgain = {},
        )
    }

    @Test
    fun homeSyncProblem() = capture("home-sync-problem") {
        homeWithSyncProblem(SyncLine.Problem("can't reach the workspace's storage: Connection refused"))
    }

    @Test
    fun homeSyncCard() = capture("home-sync-card") { homeWithSyncProblem(lastingProblem()) }

    @Test
    fun homeSyncCardTryingAgain() = capture("home-sync-card-trying") { homeWithSyncProblem(lastingProblem().copy(isTryingAgain = true)) }

    private fun lastingProblem() = SyncLine.Problem("can't reach the workspace's storage: Connection refused", isLasting = true)

    @Test
    fun homeLongSyncProblem() = capture("home-sync-problem-long") {
        homeWithSyncProblem(
            SyncLine.Problem(
                "Your admin key signed a change this device never made: another device is acting as admin, " +
                    "or this one was restored from an old recovery snapshot. Keep only one admin device.",
            ),
        )
    }

    @Composable
    private fun homeWithSyncProblem(problem: SyncLine.Problem) {
        HomeScreen(
            state = HomeState.Ready(
                workspaceId = "w1",
                workspaceName = "Acme",
                channels = listOf(sampleChannel("general", unread = 4u), sampleChannel("design"), sampleChannel("notes", kind = ChannelKind.NOTES)),
                openFailures = emptyList(),
                syncLine = problem,
            ),
            onOpenChannel = { _, _ -> },
            onRetry = {},
            onTryAgain = {},
            onRemoveFromDevice = {},
            bottomBar = { MainTabBar(MainTab.HOME, activityCount = 0, onSelect = {}) },
            noWorkspaceContent = {},
        )
    }

    @Test
    fun channelUpdateNeeded() = capture("channel-update-needed") {
        ChannelScreen(
            title = "#general",
            state = ChannelState(
                messages = listOf(
                    sampleMessage("2", "Grace", "Linking worked first time.", start + minute),
                    sampleMessage("1", "Ada", "Morning! The new build is on the bucket.", start),
                ),
                isLoading = false,
                syncLine = SyncLine.UpdateNeeded(listOf("Grace")),
            ),
            onBack = {},
            onSend = { true },
            onSeen = {},
            onEdit = { _, _ -> true },
            onReact = { _, _, _ -> },
            onDelete = {},
            onLoadOlder = {},
            onOpenThread = {},
            onNotifyLevel = {},
            onTryAgain = {},
        )
    }

    @Test
    fun emptyChannel() = capture("channel-empty") {
        ChannelScreen(title = "#releases", state = ChannelState(isLoading = false), onBack = {}, onSend = { true }, onSeen = {}, onEdit = { _, _ -> true }, onReact = { _, _, _ -> }, onDelete = {}, onLoadOlder = {}, onOpenThread = {}, onNotifyLevel = {}, onTryAgain = {})
    }

    @Test
    fun you() = capture("you") {
        YouScreen(
            hidesScreenContent = true,
            onHidesScreenContentChange = {},
            saveFailed = false,
            onOpenDevices = {},
            bottomBar = { MainTabBar(MainTab.YOU, activityCount = 0, onSelect = {}) },
            notifications = {
                NotificationsSection(
                    PushStatus.CHECKS_ONLY,
                    onGetNtfy = {},
                    onOpenSettings = {},
                    hidesText = false,
                    onHidesTextChange = {},
                    isExemptFromBatteryOptimization = false,
                    onGetSooner = {},
                )
            },
        )
    }

    @Test
    fun devices() = capture("devices") {
        val devices = listOf(
            testDevice("phone", isThisDevice = true, platform = Platform.ANDROID, mayRemove = false),
            testDevice("laptop", linkedMs = null, mayRemove = false, whyNotRemovable = "Remove this one from that device, or ask your admin."),
            testDevice("old", platform = Platform.LINUX, isRemoving = true, mayRemove = false),
            testDevice("tablet", platform = Platform.IOS),
        )
        DevicesScreen(DevicesState(devices = devices, isLoading = false), onRemove = {}, onRemoveWithItsLinks = {}, onBack = {})
    }

    /** The shared pieces in ui/, each in its variants. */
    @Test
    fun gallery() = capture("gallery") {
        Column(
            verticalArrangement = Arrangement.spacedBy(16.dp),
            modifier = Modifier.fillMaxSize().background(LocalShyColors.current.palette.surface).padding(16.dp),
        ) {
            SectionLabel("Avatar")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                listOf("Ada Lovelace", "Grace Hopper", "Linus", "Margaret Hamilton", "Alan Kay", "Barbara Liskov")
                    .forEach { Avatar(id = it.lowercase(), name = it) }
                Avatar(id = "helper", name = "Helper", isBot = true)
            }
            SectionLabel("Logo")
            Logo(size = 48.dp)
            SectionLabel("Badge")
            Badge("Agent")
            SectionLabel("CountBadge")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                CountBadge("3", BadgeTone.ACCENT, "3 new")
                CountBadge("@2", BadgeTone.DANGER, "2 mentions")
                CountBadge("1", BadgeTone.QUIET, "1 draft")
            }
            SectionLabel("DayDivider")
            DayDivider("Today")
            SectionLabel("Material controls in our colours")
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                Switch(checked = false, onCheckedChange = {})
                Switch(checked = true, onCheckedChange = {})
            }
            OutlinedTextField(value = "", onValueChange = {}, label = { Text("Bucket address") })
        }
    }

    /** The notice card in its tones and states. */
    @Test
    fun galleryNotices() = capture("gallery-notices") {
        Column(
            verticalArrangement = Arrangement.spacedBy(12.dp),
            modifier = Modifier.fillMaxSize().background(LocalShyColors.current.palette.bg).padding(16.dp),
        ) {
            SectionLabel("NoticeCard: WARNING, an icon action, a long detail cut")
            NoticeCard(
                message = "New messages may not arrive until this is fixed.",
                tone = NoticeTone.WARNING,
                detail = "can't reach the workspace's storage: Connection refused (os error 111), after asking at " +
                    "http://localhost:9000/shyspace/0123456789abcdef/heads/ for the third time in a row",
                iconAction = { NoticeIconAction("Try again", painterResource(R.drawable.ic_refresh), onClick = {}) },
            )
            SectionLabel("NoticeCard: WARNING, its icon action at work")
            NoticeCard(
                message = "New messages may not arrive until this is fixed.",
                tone = NoticeTone.WARNING,
                detail = "can't reach the workspace's storage: Connection refused",
                iconAction = { NoticeIconAction("Trying…", painterResource(R.drawable.ic_refresh), onClick = {}, isWorking = true) },
            )
            SectionLabel("NoticeCard: INFO, a destructive text action")
            NoticeCard(
                message = "This phone was removed from Acme. You're still in it on your other devices.",
                tone = NoticeTone.INFO,
                actions = { NoticeAction("Delete from this phone", onClick = {}, isDestructive = true) },
            )
            SectionLabel("NoticeCard: INFO, two text actions")
            NoticeCard(
                message = "Notifications can be hours late while your phone is idle.",
                tone = NoticeTone.INFO,
                actions = {
                    NoticeAction("Not now", onClick = {})
                    NoticeAction("Get them sooner", onClick = {})
                },
            )
        }
    }

    /** The confirm dialog's panel in its tones. */
    @Test
    fun galleryDialogs() = capture("gallery-dialogs") {
        Column(
            verticalArrangement = Arrangement.spacedBy(12.dp),
            modifier = Modifier.fillMaxSize().background(LocalShyColors.current.palette.bg).padding(vertical = 16.dp),
        ) {
            SectionLabel("ConfirmDialog: DANGER", Modifier.padding(horizontal = 16.dp))
            ConfirmDialogContent(
                title = "Delete this message?",
                confirmLabel = "Delete message",
                onConfirm = {},
                cancelLabel = "Cancel",
                onCancel = {},
                tone = ConfirmTone.DANGER,
                modifier = Modifier.padding(horizontal = 24.dp),
            ) {
                Text("It disappears for everyone, along with its reactions. This can't be undone.")
            }
            SectionLabel("ConfirmDialog: PLAIN", Modifier.padding(horizontal = 16.dp))
            ConfirmDialogContent(
                title = "Reach your network?",
                confirmLabel = "Continue",
                onConfirm = {},
                cancelLabel = "Not now",
                onCancel = {},
                tone = ConfirmTone.PLAIN,
                modifier = Modifier.padding(horizontal = 24.dp),
            ) {
                Text(
                    "This bucket is on your local network. Android calls this access \"Nearby devices\"; shyspace uses it only to " +
                        "connect to your bucket and to your devices on the same network.",
                )
            }
        }
    }

    /** The notice dialog's panel. */
    @Test
    fun galleryNoticeDialog() = capture("gallery-notice-dialog") {
        Column(
            verticalArrangement = Arrangement.spacedBy(12.dp),
            modifier = Modifier.fillMaxSize().background(LocalShyColors.current.palette.bg).padding(vertical = 16.dp),
        ) {
            SectionLabel("NoticeDialog", Modifier.padding(horizontal = 16.dp))
            NoticeDialogContent(title = "You were removed from Acme", doneLabel = "OK", onDone = {}, modifier = Modifier.padding(horizontal = 24.dp)) {
                Text("shyspace deleted the workspace from this phone.")
            }
        }
    }

    /** The confirm dialog in its window, with another choice. */
    @Test
    fun galleryDialogWindow() = capture("gallery-dialog-window") {
        ConfirmDialog(
            title = "Remove “Pixel 8”?",
            confirmLabel = "Remove this one",
            onConfirm = {},
            cancelLabel = "Cancel",
            onCancel = {},
            tone = ConfirmTone.DANGER,
            other = OtherChoice("Also remove the devices it linked") {},
        ) {
            Text("Once your workspace confirms, it can't send as you or get anything new.")
        }
    }

    @Test
    fun welcome() = capture("welcome") {
        WelcomeScreen(onLinkThisPhone = {}, developerTools = null, createError = null)
    }

    @Test
    fun welcomeBeforeLinking() = capture("welcome-before-linking") {
        WelcomeScreen(
            onLinkThisPhone = null,
            developerTools = { DevelopmentWorkspaceTools(isCreating = false, onCreate = { _, _, _ -> }) },
            createError = null,
        )
    }

    @Test
    fun linkScan() {
        setHasCamera(true)
        shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.CAMERA)
        capture("link-scan") {
            LinkScreen(
                isLinkCode = { false },
                step = LinkStep.EnterCode(),
                onCodeChange = {},
                onCodeSubmitted = {},
                onStartAgain = {},
                onBack = {},
                scanner = { _, _, _, window -> Viewfinder(surfaceRequest = null, modifier = window) },
            )
        }
    }

    @Test
    fun linkPaste() {
        setHasCamera(false)
        capture("link-paste") {
            LinkScreen(isLinkCode = { false }, step = LinkStep.EnterCode(problem = "This code has run out. Show a new one on your other device."), onCodeChange = {}, onCodeSubmitted = {}, onStartAgain = {}, onBack = {})
        }
    }

    @Test
    fun linkTakingLong() = capture("link-taking-long") {
        LinkScreen(isLinkCode = { false }, step = LinkStep.Connecting(isTakingLong = true), onCodeChange = {}, onCodeSubmitted = {}, onStartAgain = {}, onBack = {})
    }

    private fun setHasCamera(hasCamera: Boolean) =
        shadowOf(RuntimeEnvironment.getApplication().packageManager).setSystemFeature(PackageManager.FEATURE_CAMERA, hasCamera)

    @Test
    fun linkChecking() = capture("link-checking") {
        LinkScreen(isLinkCode = { false }, step = LinkStep.Checking("482917"), onCodeChange = {}, onCodeSubmitted = {}, onStartAgain = {}, onBack = {})
    }

    @Test
    fun linkStopped() = capture("link-stopped") {
        LinkScreen(isLinkCode = { false }, step = LinkStep.Ended("Your other device stopped the link. Nothing was shared."), onCodeChange = {}, onCodeSubmitted = {}, onStartAgain = {}, onBack = {})
    }

    @Test
    fun homeWaitingForPrivateChannels() = capture("home-waiting") {
        HomeScreen(
            state = HomeState.Ready(
                workspaceId = "w1",
                workspaceName = "Acme",
                channels = listOf(sampleChannel("general", unread = 4u), sampleChannel("design"), sampleChannel("random")),
                openFailures = emptyList(),
                privateAccess = PrivateAccess.NOT_ADDED,
            ),
            onOpenChannel = { _, _ -> },
            onRetry = {},
            onTryAgain = {},
            onRemoveFromDevice = {},
            bottomBar = { MainTabBar(MainTab.HOME, activityCount = 0, onSelect = {}) },
            noWorkspaceContent = {},
        )
    }

    @Test
    fun removalDialogPhone() = capture("removal-dialog-phone") { RemovedHome(Removal.PHONE_REMOVED) }

    @Test
    fun removalDialogYou() = capture("removal-dialog-you") { RemovedHome(Removal.YOU_REMOVED) }

    @Test
    fun removalNoticeYou() = capture("removal-notice-you") {
        WelcomeScreen(onLinkThisPhone = {}, developerTools = null, createError = null)
        RemovalNotice(RemovalNote("w1", "Acme", isOnlyThisDevice = false), onDismiss = {})
    }

    @Test
    fun removalNoticePhone() = capture("removal-notice-phone") {
        WelcomeScreen(onLinkThisPhone = {}, developerTools = null, createError = null)
        RemovalNotice(RemovalNote("w1", "Acme", isOnlyThisDevice = true), onDismiss = {})
    }

    @Test
    fun homeLocked() = capture("home-locked") { LockedHome(LockCheck.NotAsked) }

    @Test
    fun homeLockedChecking() = capture("home-locked-checking") { LockedHome(LockCheck.Running) }

    @Test
    fun homeLockedStillRefused() = capture("home-locked-still-refused") {
        LockedHome(LockCheck.StillRefused, others = listOf(WorkspaceItem("w2", "Beta", icon = null, isLive = true, isMuted = false, isReading = false)))
    }

    @Test
    fun homeLockedCheckFailed() = capture("home-locked-check-failed") {
        LockedHome(LockCheck.Failed("couldn't read the bucket: error sending request for url (https://storage.example.com/acme)"))
    }

    @Test
    fun channelMissingKey() = capture("channel-missing-key") {
        ChannelScreen(
            title = "#plans",
            state = ChannelState(
                messages = listOf(sampleMessage("1", "Grace", "The launch moves to Thursday.")),
                isLoading = false,
                writeGate = WriteGate.MISSING_KEY,
            ),
            onBack = {},
            onSend = { true },
            onSeen = {},
            onEdit = { _, _ -> true },
            onReact = { _, _, _ -> },
            onDelete = {},
            onLoadOlder = {},
            onOpenThread = {},
            onNotifyLevel = {},
            onTryAgain = {},
        )
    }

    @Test
    fun privateMembers() = capture("private-members") {
        PrivateMembersContent(
            title = "#plans",
            channel = ChannelMembers(
                members = PrivateMembers(
                    members = listOf("ada", "grace", "linus"),
                    invited = listOf("linus"),
                    owner = "ada",
                    isOwner = true,
                    management = Management.Elsewhere("laptop"),
                ),
                people = listOf(sampleMember("ada", "Ada Lovelace"), sampleMember("grace", "Grace Hopper"), sampleMember("linus", "Linus")),
                devices = listOf(testDevice("laptop", platform = Platform.LINUX).copy(isActiveNow = true)),
            ),
        )
    }

    @Test
    fun failed() = capture("failed") {
        HomeScreen(
            state = HomeState.Failed(
                "Acme: the workspace's data is in its folder, but its key is missing",
                removable = listOf(Removable("acme-id", "Acme")),
            ),
            onOpenChannel = { _, _ -> },
            onRetry = {},
            onTryAgain = {},
            onRemoveFromDevice = {},
            bottomBar = {},
            noWorkspaceContent = {},
        )
    }

    /** The status bar's icon at its size beside the clock, and ten times larger in its 24 dp box, the 22 dp live area inside. */
    @Test
    fun notificationIcon() = capture("notification-icon") {
        val icon = painterResource(R.drawable.ic_status_bar_logo)
        val palette = LocalShyColors.current.palette
        Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(24.dp)) {
            Row(Modifier.background(palette.surface3).padding(horizontal = 12.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("12:30", color = palette.text)
                Icon(icon, contentDescription = null, tint = palette.text, modifier = Modifier.padding(start = 8.dp).size(24.dp))
            }
            Box(Modifier.size(240.dp).border(1.dp, palette.textDecorative), contentAlignment = Alignment.Center) {
                Box(Modifier.size(220.dp).border(1.dp, palette.border))
                Icon(icon, contentDescription = null, tint = palette.text, modifier = Modifier.fillMaxSize())
            }
        }
    }
}

/** Home on a workspace this phone may have been removed from, after [check]. */
@Composable
private fun LockedHome(check: LockCheck, others: List<WorkspaceItem> = emptyList()) {
    HomeScreen(
        state = HomeState.Locked("w1", "Acme", check, others),
        onOpenChannel = { _, _ -> },
        onRetry = {},
        onTryAgain = {},
        onRemoveFromDevice = {},
        bottomBar = { MainTabBar(MainTab.HOME, activityCount = 0, onSelect = {}) },
        noWorkspaceContent = {},
    )
}

/** Home after [removal], asking about it first. */
@Composable
internal fun RemovedHome(removal: Removal) {
    HomeScreen(
        state = HomeState.Ready(
            workspaceId = "w1",
            workspaceName = "Acme",
            channels = listOf(sampleChannel("general"), sampleChannel("design")),
            openFailures = emptyList(),
            privateAccess = PrivateAccess.REMOVED,
            removal = removal,
        ),
        onOpenChannel = { _, _ -> },
        onRetry = {},
        onTryAgain = {},
        onRemoveFromDevice = {},
        bottomBar = { MainTabBar(MainTab.HOME, activityCount = 0, onSelect = {}) },
        noWorkspaceContent = {},
    )
}
