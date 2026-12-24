package dev.shynewt.shyspace

import dev.shynewt.shyspace.ui.LastInput
import androidx.compose.runtime.Composable
import kotlinx.coroutines.launch
import dev.shynewt.shyspace.features.onboarding.PickUpInterruptedLink
import dev.shynewt.shyspace.features.onboarding.PickedUpLink
import dev.shynewt.shyspace.features.onboarding.StopOutcome
import dev.shynewt.shyspace.features.onboarding.LinkViewModel
import dev.shynewt.shyspace.features.onboarding.LinkStep
import dev.shynewt.shyspace.features.onboarding.LinkScreen
import dev.shynewt.shyspace.features.onboarding.LinkKeeper
import dev.shynewt.shyspace.features.onboarding.CorePhoneLinking
import androidx.compose.runtime.rememberCoroutineScope
import androidx.activity.compose.BackHandler
import uniffi.shy_core.InboxItem
import androidx.compose.ui.res.stringResource
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.snapshots.SnapshotStateList
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.navigation3.runtime.entryProvider
import dev.shynewt.shyspace.core.Removals
import dev.shynewt.shyspace.core.ShyCore
import dev.shynewt.shyspace.features.activity.ActivityScreen
import dev.shynewt.shyspace.features.activity.ActivityViewModel
import dev.shynewt.shyspace.features.channel.ChannelScreen
import dev.shynewt.shyspace.features.channel.ChannelViewModel
import dev.shynewt.shyspace.features.channel.ThreadScreen
import dev.shynewt.shyspace.features.channel.ThreadViewModel
import dev.shynewt.shyspace.features.home.HomeScreen
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.home.HomeViewModel
import dev.shynewt.shyspace.features.home.RemovalNotice
import dev.shynewt.shyspace.features.home.channelTitle
import dev.shynewt.shyspace.features.home.workspaceCreator
import dev.shynewt.shyspace.features.onboarding.WelcomeScreen
import dev.shynewt.shyspace.features.settings.AppSettings
import dev.shynewt.shyspace.features.settings.DevicesScreen
import dev.shynewt.shyspace.features.settings.DevicesViewModel
import dev.shynewt.shyspace.features.settings.YouScreen
import dev.shynewt.shyspace.features.notices.GetNtfyCard
import dev.shynewt.shyspace.features.notices.NoticeScreens
import dev.shynewt.shyspace.features.notices.NotificationsSection
import dev.shynewt.shyspace.features.notices.rememberIsExemptFromBatteryOptimization
import dev.shynewt.shyspace.notices.PushStatus
import androidx.navigation3.ui.NavDisplay.popTransitionSpec
import androidx.navigation3.ui.NavDisplay.predictivePopTransitionSpec
import androidx.navigation3.ui.NavDisplay.transitionSpec

sealed interface Route {
    /** The workspace whose content the screen shows; null for one that shows whichever Home does, or none. */
    val workspaceId: String? get() = null

    data object Home : Route

    data class Channel(override val workspaceId: String, val channelId: String, val title: String) : Route

    data class Thread(override val workspaceId: String, val channelId: String, val rootId: String, val channelTitle: String) : Route

    /** The Activity and You tabs sit on Home, so Back returns there, as Android's tabs do. */
    data object Activity : Route

    data object You : Route

    data class Devices(override val workspaceId: String) : Route

    /** Linking this phone; [isResuming] picks up a link a restart interrupted. */
    data class Link(val isResuming: Boolean = false) : Route
}

/** The back stack, kept across process death as plain strings. */
private val backStackSaver = listSaver<SnapshotStateList<Route>, List<String>>(
    save = { stack ->
        stack.map { route ->
            when (route) {
                Route.Home -> listOf("home")
                is Route.Channel -> listOf("channel", route.workspaceId, route.channelId, route.title)
                is Route.Thread -> listOf("thread", route.workspaceId, route.channelId, route.rootId, route.channelTitle)
                Route.Activity -> listOf("activity")
                Route.You -> listOf("you")
                is Route.Devices -> listOf("devices", route.workspaceId)
                is Route.Link -> listOf("link", route.isResuming.toString())
            }
        }
    },
    restore = { saved ->
        saved.map { parts ->
            when (parts.first()) {
                "channel" -> Route.Channel(parts[1], parts[2], parts[3])
                "thread" -> Route.Thread(parts[1], parts[2], parts[3], parts[4])
                "activity" -> Route.Activity
                "you" -> Route.You
                "devices" -> Route.Devices(parts[1])
                "link" -> Route.Link(parts[1].toBoolean())
                else -> Route.Home
            }
        }.toMutableStateList()
    },
)

private fun List<Route>.toMutableStateList() = mutableStateListOf<Route>().also { it.addAll(this) }

@Composable
fun ShyspaceNavigation(core: ShyCore, removals: Removals, settings: AppSettings, linkKeeper: LinkKeeper, notices: NoticeScreens) {
    val lastInput = remember { LastInput() }
    val backStack = rememberSaveable(saver = backStackSaver) { mutableStateListOf<Route>(Route.Home) }
    val tabs = Tabs(backStack)
    // Kept for the whole app, so Activity follows the workspace Home shows, on any tab.
    val home = viewModel { HomeViewModel(core, removals) }
    val homeState by home.state.collectAsStateWithLifecycle()
    val ready = homeState as? HomeState.Ready
    val activity = viewModel { ActivityViewModel(core) }
    val activityState by activity.state.collectAsStateWithLifecycle()
    val linkProblem by linkKeeper.problem.collectAsStateWithLifecycle()
    PickUpInterruptedLink(
        isReady = homeState !is HomeState.Loading,
        linkKeeper = linkKeeper,
        onWaitingForHandover = {
            if (backStack.lastOrNull() != Route.Link(isResuming = true)) {
                // Screens restored after Android ended the app may still hold a link screen that
                // knows nothing of the link.
                backStack.removeAll { it is Route.Link }
                backStack.add(Route.Link(isResuming = true))
            }
        },
        onReading = home::retry,
    )
    val noWorkspace = stringResource(R.string.no_workspace)
    val hiddenWorkspace = (homeState as? HomeState.Locked)?.let { stringResource(R.string.workspace_hidden, it.workspaceName) }.orEmpty()
    LaunchedEffect(homeState) {
        when (val state = homeState) {
            is HomeState.Ready -> activity.follow(state.workspaceId)
            is HomeState.NoWorkspace -> {
                activity.showUnavailable(noWorkspace)
                tabs.leaveForWelcome()
            }
            is HomeState.Locked -> activity.showUnavailable(hiddenWorkspace)
            is HomeState.Failed -> activity.showUnavailable(state.reason)
            HomeState.Loading -> Unit
        }
    }
    val hidden by removals.hidden.collectAsStateWithLifecycle()
    LaunchedEffect(hidden) { tabs.leave(hidden) }
    val opening by notices.opening.collectAsStateWithLifecycle()
    LaunchedEffect(opening) {
        val conversation = opening ?: return@LaunchedEffect
        // Home says why a hidden workspace doesn't open.
        if (conversation.workspaceId in hidden) {
            tabs.select(MainTab.HOME)
        } else {
            backStack.add(Route.Channel(conversation.workspaceId, conversation.channelId, title = ""))
        }
        notices.onOpeningHandled()
    }
    val pushStatus by notices.status.collectAsStateWithLifecycle()
    val isNtfyCardPutAway by notices.isNtfyCardPutAway.collectAsStateWithLifecycle(initialValue = true)
    val tabBar: @Composable (MainTab) -> Unit = { selected ->
        MainTabBar(selected, activityCount = activityState.attentionCount, onSelect = { tabs.select(it) })
    }
    ScreenHost(lastInput) {
        AppNavDisplay(
            backStack = backStack,
            lastInput = lastInput,
            onBack = tabs::back,
            onScreen = notices.onScreen,
            entryProvider = entryProvider {
                entry<Route.Home> {
                    val keptReading by settings.keptReading.collectAsStateWithLifecycle()
                    HomeScreen(
                        state = homeState,
                        onOpenChannel = { channel, title ->
                            ready?.let { backStack.add(Route.Channel(it.workspaceId, channel.id, title)) }
                        },
                        onRetry = home::retry,
                        onTryAgain = home::tryAgain,
                        onRemoveFromDevice = { workspaceId ->
                            activity.stopFollowing()
                            home.removeFromDevice(workspaceId) {
                                settings.setKeptReading(workspaceId, null)
                                notices.onWorkspacesChanged()
                            }
                        },
                        bottomBar = { tabBar(MainTab.HOME) },
                        notice = {
                            if (pushStatus == PushStatus.NO_WAY_TO_PUSH && !isNtfyCardPutAway) {
                                GetNtfyCard(onGetNtfy = notices.onGetNtfy, onNotNow = notices.onPutNtfyCardAway)
                            }
                        },
                        keptReading = keptReading,
                        onKeptReadingChange = settings::setKeptReading,
                        onCheckAgain = { home.checkAgain(onReopened = notices.onWorkspacesChanged) },
                        onOpenWorkspace = home::openWorkspace,
                        noWorkspaceContent = { noWorkspace ->
                            WelcomeScreen(
                                onLinkThisPhone = {
                                    linkKeeper.forgetProblem()
                                    backStack.add(Route.Link())
                                },
                                developerTools = workspaceCreator?.let { creator ->
                                    { creator(noWorkspace.isCreating, home::createWorkspace) }
                                },
                                createError = noWorkspace.createError ?: linkProblem,
                            )
                        },
                    )
                }
                entry<Route.Link> { route ->
                    val link = viewModel { LinkViewModel(CorePhoneLinking(core.app)) }
                    val step by link.step.collectAsStateWithLifecycle()
                    val scope = rememberCoroutineScope()
                    LaunchedEffect(route) {
                        if (route.isResuming && linkKeeper.interruptedLink() == PickedUpLink.Waiting) link.resume()
                    }
                    LaunchedEffect(step) {
                        if (step !is LinkStep.Reading) return@LaunchedEffect
                        // Reading now: the long wait to be added goes on outside this screen.
                        linkKeeper.waitUntilAdded()
                        tabs.select(MainTab.HOME)
                        home.retry()
                        notices.onWorkspacesChanged()
                    }
                    // Leaving part way stops the link, before the screen goes. If the workspace had
                    // added this phone just before, the joined workspace is what Home now shows.
                    val leave: () -> Unit = {
                        scope.launch {
                            if (link.stop() is StopOutcome.AlreadyJoined) {
                                tabs.select(MainTab.HOME)
                                home.retry()
                                notices.onWorkspacesChanged()
                            } else {
                                tabs.back()
                            }
                        }
                    }
                    BackHandler(onBack = leave)
                    LinkScreen(
                        step = step,
                        isLinkCode = link::isWholeCode,
                        onCodeChange = link::codeChanged,
                        onCodeSubmitted = link::codeSubmitted,
                        onStartAgain = link::startAgain,
                        onBack = leave,
                    )
                }
                entry<Route.Channel> { route ->
                    val channel = viewModel(key = "${route.workspaceId}/${route.channelId}") {
                        ChannelViewModel(core, route.workspaceId, route.channelId)
                    }
                    val state by channel.state.collectAsStateWithLifecycle()
                    LaunchedEffect(route) { notices.onConversationOpened(route.workspaceId, route.channelId) }
                    // Opened from a notification, the route has no title: the core's channel names it.
                    val title = route.title.ifEmpty { state.channel?.let { channelTitle(it, state.people) }.orEmpty() }
                    ChannelScreen(
                        title = title,
                        state = state,
                        onBack = tabs::back,
                        onSend = channel::send,
                        onSeen = channel::markSeen,
                        onEdit = channel::edit,
                        onReact = channel::react,
                        onDelete = channel::delete,
                        onLoadOlder = channel::loadOlder,
                        onOpenThread = { root -> backStack.add(Route.Thread(route.workspaceId, route.channelId, root.id, title)) },
                        onNotifyLevel = channel::setNotifyLevel,
                        onTryAgain = channel::tryAgain,
                    )
                }
                entry<Route.Thread> { route ->
                    val thread = viewModel(key = "${route.workspaceId}/${route.rootId}") {
                        ThreadViewModel(core, route.workspaceId, route.channelId, route.rootId)
                    }
                    val state by thread.state.collectAsStateWithLifecycle()
                    ThreadScreen(
                        channelTitle = route.channelTitle,
                        state = state,
                        onBack = tabs::back,
                        onReply = thread::reply,
                        onSeen = thread::markSeen,
                        onEdit = thread::edit,
                        onReact = thread::react,
                        onDelete = thread::delete,
                        onTryAgain = thread::tryAgain,
                    )
                }
                entry<Route.Activity>(metadata = switchesAtOnce) {
                    ActivityScreen(
                        state = activityState,
                        channels = ready?.channels.orEmpty(),
                        members = ready?.members.orEmpty(),
                        onOpenItem = { item, title ->
                            activityState.workspaceId?.let { backStack.add(routeTo(item, it, title)) }
                        },
                        onOpenChannel = { channel, title ->
                            activityState.workspaceId?.let { backStack.add(Route.Channel(it, channel.id, title)) }
                        },
                        onMarkRead = activity::markChannelRead,
                        bottomBar = { tabBar(MainTab.ACTIVITY) },
                    )
                }
                entry<Route.You>(metadata = switchesAtOnce) {
                    val hidesScreenContent by settings.hidesScreenContent.collectAsStateWithLifecycle()
                    val hidesNotificationText by settings.hidesNotificationText.collectAsStateWithLifecycle()
                    val saveFailed by settings.saveFailed.collectAsStateWithLifecycle()
                    YouScreen(
                        hidesScreenContent = hidesScreenContent,
                        onHidesScreenContentChange = settings::setHidesScreenContent,
                        saveFailed = saveFailed,
                        onOpenDevices = ready?.let { { backStack.add(Route.Devices(it.workspaceId)) } },
                        bottomBar = { tabBar(MainTab.YOU) },
                        notifications = {
                            pushStatus?.let { status ->
                                NotificationsSection(
                                    status,
                                    onGetNtfy = notices.onGetNtfy,
                                    onOpenSettings = notices.onOpenNotificationSettings,
                                    hidesText = hidesNotificationText,
                                    onHidesTextChange = settings::setHidesNotificationText,
                                    isExemptFromBatteryOptimization = rememberIsExemptFromBatteryOptimization(),
                                    onGetSooner = notices.onGetSooner,
                                )
                            }
                        },
                    )
                }
                entry<Route.Devices> { route ->
                    val devices = viewModel(key = "devices/${route.workspaceId}") { DevicesViewModel(core, route.workspaceId) }
                    val state by devices.state.collectAsStateWithLifecycle()
                    DevicesScreen(
                        state = state,
                        onRemove = devices::remove,
                        onRemoveWithItsLinks = devices::removeWithItsLinks,
                        onBack = tabs::back,
                    )
                }
            },
        )
    }
    val removalNotes by removals.notes.collectAsStateWithLifecycle()
    removalNotes.firstOrNull()?.let { note -> RemovalNotice(note, onDismiss = { home.dismissRemoval(note.workspaceId) }) }
}

/** Where an Activity item opens: its thread when it's in one, mentions in a thread too. */
internal fun routeTo(item: InboxItem, workspaceId: String, channelTitle: String): Route {
    val root = item.threadRoot ?: return Route.Channel(workspaceId, item.message.channel, channelTitle)
    return Route.Thread(workspaceId, item.message.channel, root, channelTitle)
}

/** Switching tabs replaces the screen at once; only going deeper moves (see NavMotion.kt). */
private val switchesAtOnce =
    transitionSpec { atOnce() } + popTransitionSpec { atOnce() } + predictivePopTransitionSpec { atOnce() }

/** Moving between screens: the tabs, and Back. */
internal class Tabs(private val backStack: SnapshotStateList<Route>) {
    /** Activity and You sit on Home, so Back from them returns Home, as Android's tabs do. */
    fun select(tab: MainTab) {
        backStack.clear()
        backStack.add(Route.Home)
        when (tab) {
            MainTab.HOME -> Unit
            MainTab.ACTIVITY -> backStack.add(Route.Activity)
            MainTab.YOU -> backStack.add(Route.You)
        }
    }

    fun back() {
        backStack.removeLastOrNull()
    }

    /** Leaves the screens that show something of [workspaces]. */
    fun leave(workspaces: Set<String>) {
        backStack.removeAll { it.workspaceId in workspaces }
    }

    /** With no workspace left there are no tabs, only the welcome screen. */
    fun leaveForWelcome() {
        backStack.removeAll { it == Route.Activity || it == Route.You }
    }
}
