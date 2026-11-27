package dev.shynewt.shyspace.features.onboarding

/**
 * Linking this phone to a person's account, as the core offers it: one link at a time, one call
 * per step. Each call fails with the core's own words for the person (ShyException).
 */
interface PhoneLinking {
    /**
     * Whether [text] is a whole link code that hasn't run out, returning the name of the workspace
     * it links into. Reads nothing but the text, so it's fine on every keystroke.
     */
    fun readLinkCode(text: String): String

    /** Starts linking with the code the person's other device shows, and waits until that device opens the request. */
    suspend fun beginLink(code: String): LinkCheck

    /** Waits until the other device hands this phone what it needs; returns the workspace it can now read. */
    suspend fun waitForLinkHandover(): String

    /** Waits, for as long as it takes, until the workspace adds this phone; it can then send. */
    suspend fun waitUntilLinked()

    /** Stops the link for good, a running step too; nothing is kept. Not for closing the app. */
    suspend fun cancelLink(): StopOutcome

    /** A link a restart interrupted, after the workspaces opened; null if there is none. */
    suspend fun resumeLink(): PickedUpLink?

    /** Where a resumed link stands now, before its hand-over. */
    suspend fun recheckLink(): RestartCheck
}

/** How stopping a link ended. */
sealed interface StopOutcome {
    /** Stopped, and what it held wiped. */
    data object Stopped : StopOutcome

    /** The workspace had added this phone just before: [workspaceId] stays, joined. */
    data class AlreadyJoined(val workspaceId: String) : StopOutcome

    /** The app was closing: the link is kept for the next start. */
    data object PutAside : StopOutcome
}

/** Where a link picked up after a restart stands before its hand-over. */
sealed interface RestartCheck {
    /** The number to show; the person hasn't tapped it yet. */
    data class ShowNumber(val code: String) : RestartCheck

    /** The person confirmed: the hand-over is on its way. */
    data object Confirmed : RestartCheck

    /** The other device hasn't opened the request yet. */
    data object NotYet : RestartCheck

    /** The storage can't be reached right now. */
    data object Unreachable : RestartCheck
}

/** Where a link a restart interrupted stands. */
sealed interface PickedUpLink {
    /** Still waiting for the hand-over: the link screen picks it up. */
    data object Waiting : PickedUpLink

    /** Reading [workspaceId], and waiting to be added. */
    data class Reading(val workspaceId: String) : PickedUpLink
}

/** What the other device answered once it opened this phone's request. */
sealed interface LinkCheck {
    /** The person taps [code] on their other device. */
    data class ShowNumber(val code: String) : LinkCheck

    /** The person confirmed before this phone showed the number. */
    data object AlreadyConfirmed : LinkCheck
}
