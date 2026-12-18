package dev.shynewt.shyspace.features

import uniffi.shy_core.Member
import uniffi.shy_core.Channel
import androidx.compose.runtime.setValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.getValue
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.semantics.SemanticsProperties
import uniffi.shy_core.ChannelKind
import uniffi.shy_core.NotifyLevel
import androidx.compose.ui.test.performClick
import dev.shynewt.shyspace.MainTab
import dev.shynewt.shyspace.MainTabBar
import dev.shynewt.shyspace.sampleChannel
import dev.shynewt.shyspace.sampleMember
import dev.shynewt.shyspace.features.home.HomeScreen
import dev.shynewt.shyspace.features.home.HomeState
import dev.shynewt.shyspace.features.home.Removable
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import dev.shynewt.shyspace.R
import dev.shynewt.shyspace.features.home.privateAccessLine
import dev.shynewt.shyspace.core.Removal
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isFocused
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.onAllNodesWithText
import dev.shynewt.shyspace.ui.pressBackOnDialog
import dev.shynewt.shyspace.ui.tapBesideDialog
import uniffi.shy_core.PrivateAccess
import androidx.compose.ui.semantics.LiveRegionMode
import dev.shynewt.shyspace.features.sync.SyncLine
import androidx.compose.ui.test.getBoundsInRoot
import dev.shynewt.shyspace.features.notices.GetNtfyCard

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class HomeScreenTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun theYouTabIsOneTapAway() {
        val chosen = mutableListOf<MainTab>()
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = HomeState.Ready("w1", "Acme", channels = emptyList(), openFailures = emptyList()),
                    onOpenChannel = { _, _ -> },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = {},
                    bottomBar = { MainTabBar(MainTab.HOME, activityCount = 0, onSelect = { chosen += it }) },
                    noWorkspaceContent = {},
                )
            }
        }

        compose.onNodeWithText("You").performClick()

        assertEquals(listOf(MainTab.YOU), chosen)
    }

    @Test
    fun aChannelShowsItsMentionsAndOpensOnATap() {
        val opened = mutableListOf<String>()
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = HomeState.Ready("w1", "Acme", channels = listOf(sampleChannel("design", unread = 3u, mentions = 2u)), openFailures = emptyList()),
                    onOpenChannel = { _, title -> opened += title },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = {},
                    bottomBar = {},
                    noWorkspaceContent = {},
                )
            }
        }

        compose.onNodeWithContentDescription("2 mentions").assertExists()
        compose.onNodeWithText("design").performClick()

        assertEquals(listOf("#design"), opened)
    }

    @Test
    fun workspacesThatWontOpenCanBeTriedAgain() {
        var retries = 0
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = HomeState.Failed("the bucket didn't answer"),
                    onOpenChannel = { _, _ -> },
                    onRetry = { retries++ },
                    onTryAgain = {},
                    onRemoveFromDevice = {},
                    bottomBar = {},
                    noWorkspaceContent = {},
                )
            }
        }

        compose.onNodeWithText("Try again").performClick()

        assertEquals(1, retries)
    }

    @Test
    fun aWorkspaceThatWontOpenIsDeletedFromThePhoneOnlyAfterAConfirm() {
        val deleted = mutableListOf<String>()
        showFailed(listOf(Removable("acme-id", "Acme")), onRemove = { deleted += it })

        compose.onNodeWithText("Delete from this phone").performClick()
        compose.onNode(inDialog("Delete Acme from this phone?")).assertIsDisplayed()
        compose.onNode(inDialog("Cancel")).performClick()
        assertEquals(emptyList<String>(), deleted)

        compose.onNodeWithText("Delete from this phone").performClick()
        compose.onNode(inDialog("Delete from this phone")).performClick()
        assertEquals(listOf("acme-id"), deleted)
    }

    @Test
    fun theDeleteQuestionForAWorkspaceThatWontOpenIsADialogThatBackAndATapBesideItCancel() {
        val deleted = mutableListOf<String>()
        showFailed(listOf(Removable("acme-id", "Acme")), onRemove = { deleted += it })

        for (leave in listOf({ compose.pressBackOnDialog() }, { compose.tapBesideDialog() })) {
            compose.onNodeWithText("Delete from this phone").performClick()
            compose.onNode(inDialog("Delete Acme from this phone?")).assert(isHeading())
            compose.onAllNodes(isFocused() and hasAnyAncestor(isDialog())).assertCountEquals(0)
            leave()
            compose.onNodeWithText("Delete Acme from this phone?").assertDoesNotExist()
        }

        assertEquals(emptyList<String>(), deleted)
    }

    @Test
    fun severalWorkspacesThatWontOpenAreEachNamed() {
        showFailed(listOf(Removable("acme-id", "Acme"), Removable("beta-id", "Beta")), onRemove = {})

        compose.onNodeWithText("Delete Acme from this phone").assertIsDisplayed()
        compose.onNodeWithText("Delete Beta from this phone").assertIsDisplayed()
    }

    private fun showFailed(removable: List<Removable>, onRemove: (String) -> Unit) {
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = HomeState.Failed("no device key", removable),
                    onOpenChannel = { _, _ -> },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = onRemove,
                    bottomBar = {},
                    noWorkspaceContent = {},
                )
            }
        }
    }

    private fun showHome(vararg channels: uniffi.shy_core.Channel) {
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = HomeState.Ready("w1", "Acme", channels = channels.toList(), openFailures = emptyList()),
                    onOpenChannel = { _, _ -> },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = {},
                    bottomBar = {},
                    noWorkspaceContent = {},
                )
            }
        }
    }

    @Test
    fun onlyChannelsYouAreInShowAndADirectMessageIsNamedForItsPerson() {
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = HomeState.Ready(
                        "w1",
                        "Acme",
                        channels = listOf(
                            sampleChannel("general"),
                            sampleChannel("archive").copy(isMember = false),
                            sampleChannel("dm-1", kind = ChannelKind.DM, dmMembers = listOf("grace-id")),
                            sampleChannel("dm-2", kind = ChannelKind.DM, dmMembers = listOf("f00dfeedcafe")),
                        ),
                        openFailures = emptyList(),
                        members = listOf(sampleMember("grace-id", "Grace")),
                    ),
                    onOpenChannel = { _, _ -> },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = {},
                    bottomBar = {},
                    noWorkspaceContent = {},
                )
            }
        }

        compose.onNodeWithText("general").assertExists()
        compose.onNodeWithText("archive").assertDoesNotExist()
        compose.onNodeWithText("Direct messages").assertExists()
        compose.onNodeWithText("Grace").assertExists()
        compose.onNodeWithText("member f00dfe").assertExists()
        compose.onNodeWithText("dm-1").assertDoesNotExist()
    }

    @Test
    fun aRowSaysWhetherItsUnreadMutedOrPrivate() {
        showHome(
            sampleChannel("design", unread = 2u),
            sampleChannel("watercooler", unread = 5u).copy(notify = NotifyLevel.NOTHING),
            sampleChannel("leads", kind = ChannelKind.PRIVATE),
            sampleChannel("notes", kind = ChannelKind.NOTES),
        )

        compose.onNode(hasText("design")).assertStateDescriptionEquals("Unread")
        compose.onNode(hasText("watercooler")).assertStateDescriptionEquals("Muted")
        compose.onNodeWithContentDescription("Private").assertExists()
        compose.onNodeWithText("Notes").assertExists()
        compose.onNodeWithText("notes").assertDoesNotExist()
    }

    private var shown by mutableStateOf<HomeState>(HomeState.Loading)

    private var keptReading by mutableStateOf(emptyMap<String, Removal>())
    private val keptReadingChanges = mutableListOf<Pair<String, Removal?>>()

    private fun showHomeWith(channels: List<Channel>, members: List<Member>, onRemove: (String) -> Unit = {}) {
        shown = HomeState.Ready("w1", "Acme", channels = channels, members = members, openFailures = emptyList())
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = shown,
                    onOpenChannel = { _, _ -> },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = onRemove,
                    bottomBar = {},
                    noWorkspaceContent = {},
                    keptReading = keptReading,
                    onKeptReadingChange = { workspaceId, removal ->
                        keptReadingChanges += workspaceId to removal
                        keptReading = if (removal == null) keptReading - workspaceId else keptReading + (workspaceId to removal)
                    },
                )
            }
        }
    }

    @Test
    fun homeSaysPrivateChannelsAreComingUntilThisPhoneHasThem() {
        showHomeWith(listOf(sampleChannel("general")), emptyList())
        compose.onNodeWithText("Private channels and DMs", substring = true).assertDoesNotExist()

        shown = (shown as HomeState.Ready).copy(privateAccess = PrivateAccess.AWAITING_SECRETS)

        compose.onNodeWithText("Private channels and DMs arrive shortly.").assertExists()
    }

    private fun inDialog(text: String) = hasText(text) and hasAnyAncestor(isDialog())

    private fun showRemoved(removal: Removal, onRemove: (String) -> Unit = {}) {
        showHomeWith(listOf(sampleChannel("general")), emptyList(), onRemove)
        compose.onNodeWithText("Delete from this phone").assertDoesNotExist()
        val access = if (removal == Removal.LIKELY_REMOVED) PrivateAccess.READY else PrivateAccess.REMOVED
        shown = (shown as HomeState.Ready).copy(privateAccess = access, removal = removal)
    }

    @Test
    fun aRemovedPhoneIsAskedOnceAndDeletesTheWorkspaceInOneTap() {
        val deleted = mutableListOf<String>()
        showRemoved(Removal.PHONE_REMOVED, onRemove = { deleted += it })

        compose.onNode(inDialog("This phone was removed")).assertIsDisplayed()
        compose.onAllNodesWithText("Delete from this phone").assertCountEquals(1)
        compose.onNode(inDialog("Delete from this phone")).performClick()

        assertEquals(listOf("w1"), deleted)
        compose.onNodeWithText("This phone was removed").assertDoesNotExist()
    }

    @Test
    fun keepReadingLeavesOneCardThatAsksTheSameQuestionAgain() {
        val deleted = mutableListOf<String>()
        showRemoved(Removal.PHONE_REMOVED, onRemove = { deleted += it })

        compose.onNodeWithText("Keep reading").performClick()
        compose.onNodeWithText("This phone was removed").assertDoesNotExist()
        compose.onNodeWithText("This phone was removed from Acme. You're still in it on your other devices.").assertIsDisplayed()
        compose.onNodeWithText("This phone was removed from the workspace.").assertDoesNotExist()
        compose.onAllNodesWithText("Delete from this phone").assertCountEquals(1)

        compose.onNodeWithText("Delete from this phone").performClick()
        compose.onNode(inDialog("This phone was removed")).assertIsDisplayed()
        compose.onAllNodesWithText("Delete from this phone").assertCountEquals(1)
        compose.onNode(inDialog("Delete from this phone")).performClick()

        assertEquals(listOf("w1"), deleted)
    }

    @Test
    fun backAndATapBesideTheRemovalQuestionKeepReading() {
        val deleted = mutableListOf<String>()
        showRemoved(Removal.YOU_REMOVED, onRemove = { deleted += it })

        for (leave in listOf({ compose.pressBackOnDialog() }, { compose.tapBesideDialog() })) {
            compose.onNode(inDialog("You were removed from Acme")).assert(isHeading())
            compose.onAllNodes(isFocused() and hasAnyAncestor(isDialog())).assertCountEquals(0)
            leave()
            compose.onNodeWithText("You were removed from Acme").assertDoesNotExist()
            compose.onNodeWithText("You were removed from Acme. This phone keeps what it had.").assertIsDisplayed()
            compose.onNodeWithText("Delete from this phone").performClick()
        }

        assertEquals(emptyList<String>(), deleted)
    }

    private data class RemovalCopy(val title: String, val detail: String, val wayBack: String, val card: String)

    @Test
    fun eachRemovalSaysWhoseItWasAndHowToComeBack() {
        showHomeWith(listOf(sampleChannel("general")), emptyList())
        val copies = mapOf(
            Removal.PHONE_REMOVED to RemovalCopy(
                title = "This phone was removed",
                detail = "You're still in Acme on your other devices. This phone keeps what it had but gets nothing new.",
                wayBack = "To use Acme here again, delete it from this phone, then link the phone again. Only this phone's copy is deleted.",
                card = "This phone was removed from Acme. You're still in it on your other devices.",
            ),
            Removal.YOU_REMOVED to RemovalCopy(
                title = "You were removed from Acme",
                detail = "This phone keeps what it had but gets nothing new.",
                wayBack = "To come back, delete Acme from this phone, then join with a new invite. Only this phone's copy is deleted.",
                card = "You were removed from Acme. This phone keeps what it had.",
            ),
            Removal.LIKELY_REMOVED to RemovalCopy(
                title = "This phone may have been removed",
                detail = "The admin's device no longer accepts this phone, so it stopped syncing. It keeps what it had.",
                wayBack = "To use Acme here again, delete it from this phone, then link the phone again or join with a new invite. " +
                    "Only this phone's copy is deleted.",
                card = "This phone may have been removed from Acme, so it stopped syncing.",
            ),
        )

        for ((removal, copy) in copies) {
            shown = (shown as HomeState.Ready).copy(removal = removal)
            compose.onNode(inDialog(copy.title)).assertIsDisplayed()
            compose.onNode(inDialog(copy.detail)).assertIsDisplayed()
            compose.onNode(inDialog(copy.wayBack)).assertIsDisplayed()
            compose.onNodeWithText("Keep reading").performClick()
            compose.onNodeWithText(copy.card).assertIsDisplayed()
        }
    }

    @Test
    fun keepReadingIsKeptForThatWorkspaceAndRemoval() {
        showRemoved(Removal.LIKELY_REMOVED)

        compose.onNodeWithText("Keep reading").performClick()

        assertEquals(listOf("w1" to Removal.LIKELY_REMOVED), keptReadingChanges)
        compose.onNodeWithText("This phone may have been removed").assertDoesNotExist()
    }

    @Test
    fun aRemovalYouKeptReadingUnderIsntAskedAgainButItsCardAsks() {
        keptReading = mapOf("w1" to Removal.PHONE_REMOVED)
        showRemoved(Removal.PHONE_REMOVED)

        compose.onNodeWithText("This phone was removed").assertDoesNotExist()
        compose.onNodeWithText("This phone was removed from Acme. You're still in it on your other devices.").assertIsDisplayed()
        compose.onNodeWithText("Delete from this phone").performClick()
        compose.onNode(inDialog("This phone was removed")).assertIsDisplayed()
    }

    @Test
    fun aRemovalOtherThanTheOneKeptIsAsked() {
        keptReading = mapOf("w1" to Removal.LIKELY_REMOVED, "w2" to Removal.PHONE_REMOVED)
        showRemoved(Removal.PHONE_REMOVED)

        compose.onNode(inDialog("This phone was removed")).assertIsDisplayed()
    }

    @Test
    fun aLikelyRemovalKeptStaysKeptThroughAStartThatHasntBeenTurnedAwayYet() {
        keptReading = mapOf("w1" to Removal.LIKELY_REMOVED)
        showHomeWith(listOf(sampleChannel("general")), emptyList())
        compose.waitForIdle()

        shown = (shown as HomeState.Ready).copy(removal = Removal.LIKELY_REMOVED)

        compose.onNode(inDialog("This phone may have been removed")).assertDoesNotExist()
        compose.onNodeWithText("Delete from this phone").assertIsDisplayed()
        assertEquals(emptyList<Pair<String, Removal?>>(), keptReadingChanges)
    }

    @Test
    fun theSyncAndRemovalCardsLineUpWithTheNtfyCardAndTheQuietLineWithTheLabels() {
        shown = HomeState.Ready("w1", "Acme", channels = listOf(sampleChannel("general")), openFailures = emptyList())
        compose.setContent {
            ShyTheme(isDark = false) {
                HomeScreen(
                    state = shown,
                    onOpenChannel = { _, _ -> },
                    onRetry = {},
                    onTryAgain = {},
                    onRemoveFromDevice = {},
                    bottomBar = {},
                    noWorkspaceContent = {},
                    notice = { GetNtfyCard(onGetNtfy = {}, onNotNow = {}) },
                )
            }
        }
        fun leftOf(text: String) = compose.onNodeWithText(text, useUnmergedTree = true).getBoundsInRoot().left.value
        val ntfy = leftOf("Get notified right away")

        shown = (shown as HomeState.Ready).copy(syncLine = SyncLine.Problem("The bucket can't be reached.", isLasting = true))
        assertEquals(ntfy, leftOf("New messages may not arrive until this is fixed."), 0.5f)

        shown = (shown as HomeState.Ready).copy(syncLine = null, removal = Removal.YOU_REMOVED)
        compose.onNodeWithText("Keep reading").performClick()
        assertEquals(ntfy, leftOf("You were removed from Acme. This phone keeps what it had."), 0.5f)

        shown = (shown as HomeState.Ready).copy(syncLine = SyncLine.Problem("The bucket can't be reached.", isLasting = false), removal = null)
        assertEquals(leftOf("Channels"), leftOf("Sync problem"), 0.5f)
    }

    @Test
    fun theRemovalQuestionShowsOnceForEachRemoval() {
        showRemoved(Removal.LIKELY_REMOVED)
        compose.onNodeWithText("Keep reading").performClick()

        shown = (shown as HomeState.Ready).copy(channels = listOf(sampleChannel("general"), sampleChannel("design")))
        compose.onNodeWithText("design").assertIsDisplayed()
        compose.onNodeWithText("This phone may have been removed").assertDoesNotExist()

        shown = (shown as HomeState.Ready).copy(privateAccess = PrivateAccess.REMOVED, removal = Removal.PHONE_REMOVED)
        compose.onNode(inDialog("This phone was removed")).assertIsDisplayed()
    }

    private val announcedPolitely = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)

    @Test
    fun aSyncProblemSaysWhyInOneLineAScreenReaderAnnounces() {
        showHomeWith(listOf(sampleChannel("general")), emptyList())
        compose.onNodeWithText("Sync problem").assertDoesNotExist()

        shown = (shown as HomeState.Ready).copy(syncLine = SyncLine.Problem("The bucket can't be reached."))

        compose.onNode(hasText("Sync problem") and hasText("The bucket can't be reached.")).assertIsDisplayed().assert(announcedPolitely)
        compose.onNodeWithText("general").assertIsDisplayed()
    }

    @Test
    fun anUpdateSaysWhoseAppsSentWhatThisOneCantReadAndWhomToAsk() {
        showHomeWith(listOf(sampleChannel("general")), emptyList())
        val sent = "sent something this version can't read. Updating shyspace usually fixes it; if it doesn't,"
        val notices = mapOf(
            emptyList<String>() to "A teammate's app $sent ask an admin.",
            listOf("Grace") to "Grace's app $sent ask Grace or an admin.",
            listOf("Grace", "Linus") to "Grace's and Linus's apps $sent ask them or an admin.",
            listOf("Grace", "Linus", "Ada") to "Grace's, Linus's and Ada's apps $sent ask them or an admin.",
            listOf("Grace", "Linus", "Ada", "Alan") to "Grace's, Linus's and 2 others' apps $sent ask them or an admin.",
        )

        for ((names, notice) in notices) {
            shown = (shown as HomeState.Ready).copy(syncLine = SyncLine.UpdateNeeded(names))
            compose.onNode(hasText("Update shyspace") and hasText(notice)).assertIsDisplayed().assert(announcedPolitely)
        }
    }

    @Test
    fun aWarningThatSomeoneSignedAsThisDeviceSaysWhatToCheck() {
        showHomeWith(listOf(sampleChannel("general")), emptyList())

        shown = (shown as HomeState.Ready).copy(syncLine = SyncLine.SignedAsThisDevice)

        val detail = "Someone signed a change as this device that it never made. Messages you sent may not have arrived: " +
            "check, and send again any that are missing. Membership and key changes are still safe."
        compose.onNode(hasText("Someone signed as this device") and hasText(detail)).assertIsDisplayed().assert(announcedPolitely)
    }

    @Test
    fun eachWaitSaysWhatItWaitsFor() {
        assertEquals(R.string.private_arrive_once_added, privateAccessLine(PrivateAccess.NOT_ADDED))
        assertEquals(R.string.private_arrive_shortly, privateAccessLine(PrivateAccess.AWAITING_SECRETS))
        assertEquals(null, privateAccessLine(PrivateAccess.REMOVED))
        assertEquals(null, privateAccessLine(PrivateAccess.READY))
    }

    @Test
    fun aGroupDirectMessageIsNamedForEveryoneInIt() {
        val group = sampleChannel("dm-group", kind = ChannelKind.DM, dmMembers = listOf("grace", "linus"))
        showHomeWith(listOf(group), listOf(sampleMember("grace", "Grace Hopper"), sampleMember("linus", "Linus")))

        compose.onNodeWithText("Grace Hopper, Linus").assertExists()
    }

    @Test
    fun aDirectMessageWithAnAgentSaysSo() {
        val dm = sampleChannel("dm-helper", kind = ChannelKind.DM, dmMembers = listOf("helper"))
        showHomeWith(listOf(dm), listOf(sampleMember("helper", "Helper", isBot = true)))

        compose.onNode(hasText("Helper")).assertStateDescriptionEquals("Agent")
    }

    @Test
    fun aGroupWithAnAgentInItIsNotCalledAnAgent() {
        val group = sampleChannel("dm-group", kind = ChannelKind.DM, dmMembers = listOf("helper", "grace"))
        showHomeWith(listOf(group), listOf(sampleMember("helper", "Helper", isBot = true), sampleMember("grace", "Grace")))

        compose.onNode(hasText("Helper, Grace")).assert(SemanticsMatcher.keyNotDefined(SemanticsProperties.StateDescription))
    }

    @Test
    fun aRenamedPersonsDirectMessageTakesTheNewName() {
        val dm = sampleChannel("dm-grace", kind = ChannelKind.DM, dmMembers = listOf("grace"))
        showHomeWith(listOf(dm), listOf(sampleMember("grace", "Grace")))
        compose.onNodeWithText("Grace").assertExists()

        shown = (shown as HomeState.Ready).copy(members = listOf(sampleMember("grace", "Grace Hopper")))

        compose.onNodeWithText("Grace Hopper").assertExists()
        compose.onNodeWithText("Grace").assertDoesNotExist()
    }

    @Test
    fun aDirectMessageWithNobodyElseStillHasAName() {
        showHomeWith(listOf(sampleChannel("dm-empty", kind = ChannelKind.DM, dmMembers = emptyList())), emptyList())

        compose.onNodeWithText("Direct message").assertExists()
    }

    @Test
    fun withNoDirectMessagesTheirLabelIsHidden() {
        showHomeWith(listOf(sampleChannel("general")), emptyList())

        compose.onNodeWithText("general").assertExists()
        compose.onNodeWithText("Direct messages").assertDoesNotExist()
    }
}

private fun androidx.compose.ui.test.SemanticsNodeInteraction.assertStateDescriptionEquals(expected: String) =
    assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, expected))
