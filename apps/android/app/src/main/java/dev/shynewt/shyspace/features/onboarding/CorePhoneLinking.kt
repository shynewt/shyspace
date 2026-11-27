package dev.shynewt.shyspace.features.onboarding

import uniffi.shy_core.CheckAfterRestart
import uniffi.shy_core.CheckOnNewDevice
import uniffi.shy_core.Platform
import uniffi.shy_ffi.LinkStopped
import uniffi.shy_ffi.ResumedLink
import uniffi.shy_ffi.ShyApp

/** [PhoneLinking] through the core's link calls. */
class CorePhoneLinking(private val app: ShyApp) : PhoneLinking {
    override fun readLinkCode(text: String): String = app.readLinkCode(text).workspaceName

    override suspend fun beginLink(code: String): LinkCheck = when (val check = app.beginLink(code, Platform.ANDROID)) {
        is CheckOnNewDevice.Code -> LinkCheck.ShowNumber(check.v1)
        CheckOnNewDevice.Confirmed -> LinkCheck.AlreadyConfirmed
        // The core ends such a link with its own words for the person instead.
        CheckOnNewDevice.SomeoneElse -> error("the core answered a link someone else used as a check")
    }

    override suspend fun waitForLinkHandover(): String = app.waitForLinkHandover().use { reading -> reading.workspaceId() }

    override suspend fun waitUntilLinked() {
        app.waitUntilLinked().close()
    }

    override suspend fun cancelLink(): StopOutcome = when (val stopped = app.cancelLink()) {
        LinkStopped.Stopped -> StopOutcome.Stopped
        is LinkStopped.AlreadyJoined -> StopOutcome.AlreadyJoined(stopped.workspace.use { it.workspaceId() })
        LinkStopped.PutAside -> StopOutcome.PutAside
    }

    override suspend fun recheckLink(): RestartCheck = when (val check = app.recheckLink()) {
        is CheckAfterRestart.Code -> RestartCheck.ShowNumber(check.code)
        CheckAfterRestart.Confirmed -> RestartCheck.Confirmed
        CheckAfterRestart.NotYet -> RestartCheck.NotYet
        CheckAfterRestart.Unreachable -> RestartCheck.Unreachable
    }

    override suspend fun resumeLink(): PickedUpLink? = when (val resumed = app.resumeLink()) {
        null -> null
        is ResumedLink.Waiting -> PickedUpLink.Waiting
        is ResumedLink.Reading -> PickedUpLink.Reading(resumed.workspace.use { it.workspaceId() })
    }
}
