package dev.shynewt.shyspace.features.notices

import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.Column
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.shynewt.shyspace.notices.PushStatus
import dev.shynewt.shyspace.ui.theme.ShyTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class NotificationsSectionTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()

    private fun section(
        status: PushStatus,
        onGetNtfy: () -> Unit = {},
        onOpenSettings: () -> Unit = {},
        hidesText: Boolean = false,
        onHidesTextChange: (Boolean) -> Unit = {},
        isExemptFromBatteryOptimization: Boolean = false,
        onGetSooner: () -> Unit = {},
    ) = compose.setContent {
        ShyTheme(isDark = false) {
            Column {
                NotificationsSection(
                    status,
                    onGetNtfy = onGetNtfy,
                    onOpenSettings = onOpenSettings,
                    hidesText = hidesText,
                    onHidesTextChange = onHidesTextChange,
                    isExemptFromBatteryOptimization = isExemptFromBatteryOptimization,
                    onGetSooner = onGetSooner,
                )
            }
        }
    }

    @Test
    fun messageTextShowsUntilHiddenWithOneTap() {
        val changes = mutableListOf<Boolean>()
        section(PushStatus.WORKING, onHidesTextChange = { changes += it })

        compose.onNodeWithText("Notifications say who wrote and where, not what.").assertExists()
        compose.onNodeWithText("Hide message text").assertIsOff().performClick()

        assertEquals(listOf(true), changes)
    }

    @Test
    fun withNoWayToPushTheLineSaysSoAndOffersNtfy() {
        var asked = 0
        section(PushStatus.NO_WAY_TO_PUSH, onGetNtfy = { asked++ })

        compose.onNodeWithText("Notifications can be hours late while your phone is idle.").assertExists()
        compose.onNodeWithText("Not now").assertDoesNotExist()
        compose.onNodeWithText("Get ntfy").performClick()

        assertEquals(1, asked)
    }

    @Test
    fun whenItWorksTheLineSaysSoAndOffersNothing() {
        section(PushStatus.WORKING)

        compose.onNodeWithText("Notifications usually arrive within seconds.").assertExists()
        compose.onNodeWithText("Get ntfy").assertDoesNotExist()
    }

    @Test
    fun untilNoticesAreSentTheLineSaysTheyCanBeHoursLateAndOffersNothing() {
        section(PushStatus.CHECKS_ONLY)

        compose.onNodeWithText("Notifications can be hours late while your phone is idle.").assertExists()
        compose.onNodeWithText("Get ntfy").assertDoesNotExist()
    }

    @Test
    fun withOnlyChecksItOffersToGetThemSooner() = assertOffersToGetThemSooner(PushStatus.CHECKS_ONLY)

    @Test
    fun withNoWayToPushItOffersToGetThemSoonerToo() = assertOffersToGetThemSooner(PushStatus.NO_WAY_TO_PUSH)

    private fun assertOffersToGetThemSooner(status: PushStatus) {
        var asked = 0
        section(status, onGetSooner = { asked++ })

        compose.onNodeWithText("Notifications can be hours late while your phone is idle.").assertExists()
        compose.onNodeWithText("Get them sooner").performClick()

        assertEquals(1, asked)
    }

    @Test
    fun theLateLineIsANoticeWithItsButtonBesideIt() {
        section(PushStatus.CHECKS_ONLY)

        compose.onNodeWithText("Notifications can be hours late while your phone is idle.")
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite))
        compose.onNode(hasText("Get them sooner") and hasClickAction())
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))
    }

    @Test
    fun theLateLineLinesUpWithTheCardBelowIt() {
        section(PushStatus.CHECKS_ONLY)

        val late = compose.onNodeWithText("Notifications can be hours late while your phone is idle.", useUnmergedTree = true)
        val hideText = compose.onNodeWithText("Hide message text", useUnmergedTree = true)

        assertEquals(hideText.getBoundsInRoot().left.value, late.getBoundsInRoot().left.value, 0.5f)
    }

    @Test
    fun onceLeftOutOfBatteryOptimizationTheLineSaysAbout15MinutesAndOffersNothingMore() =
        assertSaysAbout15MinutesOnceExempt(PushStatus.CHECKS_ONLY)

    @Test
    fun withNoWayToPushOnceLeftOutTheLineSaysAbout15MinutesToo() =
        assertSaysAbout15MinutesOnceExempt(PushStatus.NO_WAY_TO_PUSH)

    private fun assertSaysAbout15MinutesOnceExempt(status: PushStatus) {
        section(status, isExemptFromBatteryOptimization = true)

        compose.onNodeWithText("Notifications arrive within about 15 minutes.").assertExists()
        compose.onNodeWithText("Notifications can be hours late while your phone is idle.").assertDoesNotExist()
        compose.onNodeWithText("Get them sooner").assertDoesNotExist()
    }

    @Test
    fun withPushWorkingThereIsNothingToGetSooner() {
        section(PushStatus.WORKING)

        compose.onNodeWithText("Get them sooner").assertDoesNotExist()
    }

    @Test
    fun whileThePhoneIsBeingAddedTheLineSaysWhenNotificationsStart() {
        section(PushStatus.BEING_ADDED)

        compose.onNodeWithText("Notifications start once this phone is fully added to the workspace.").assertExists()
    }

    @Test
    fun turnedOffInAndroidTheLineLeadsToItsSettings() {
        var opened = 0
        section(PushStatus.OFF, onOpenSettings = { opened++ })

        compose.onNodeWithText("Notifications are off for shyspace in Android settings.").assertExists()
        compose.onNodeWithText("Open settings").performClick()

        assertEquals(1, opened)
    }

    @Test
    fun theCardOfferedUnaskedCanBePutAway() {
        var putAway = 0
        compose.setContent {
            ShyTheme(isDark = false) { GetNtfyCard(onGetNtfy = {}, onNotNow = { putAway++ }) }
        }

        compose.onNodeWithText("Get notified right away").assertExists()
        compose.onNodeWithText("Not now").performClick()

        assertEquals(1, putAway)
    }
}
