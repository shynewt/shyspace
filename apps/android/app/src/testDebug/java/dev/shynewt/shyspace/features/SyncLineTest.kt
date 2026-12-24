package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.features.sync.LASTING_PROBLEM_MS
import dev.shynewt.shyspace.features.sync.SyncLine
import dev.shynewt.shyspace.features.sync.syncLine
import dev.shynewt.shyspace.sampleMember
import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.shy_ffi.SyncProblems

class SyncLineTest {
    private val syncing = SyncProblems(
        error = null,
        failingSinceMs = null,
        lastFailedMs = null,
        needsUpdate = false,
        needsUpdateFrom = emptyList(),
        signedAsThisDevice = false,
        waitingForPass = false,
    )

    @Test
    fun aWorkspaceThatSyncsSaysNothing() {
        assertEquals(null, syncLine(syncing, members = emptyList(), removal = null))
    }

    @Test
    fun aFailedSyncSaysWhy() {
        val failed = syncing.copy(error = "The bucket can't be reached.")

        assertEquals(SyncLine.Problem("The bucket can't be reached."), syncLine(failed, members = emptyList(), removal = null))
    }

    @Test
    fun aFailedSyncLastsOnceItsFailedPassesSpanTwoMinutes() {
        val failed = syncing.copy(error = "The bucket can't be reached.", failingSinceMs = 1_000, lastFailedMs = 1_000 + LASTING_PROBLEM_MS - 1)
        val lasting = failed.copy(lastFailedMs = 1_000 + LASTING_PROBLEM_MS)

        assertEquals(SyncLine.Problem("The bucket can't be reached."), syncLine(failed, members = emptyList(), removal = null))
        assertEquals(SyncLine.Problem("The bucket can't be reached.", isLasting = true), syncLine(lasting, members = emptyList(), removal = null))
    }

    @Test
    fun oneFailedPassIsABlipHoweverLongAgo() {
        // The last pass before the phone went idle failed, and the app opens 20 minutes later.
        val twentyMinutesAgo = System.currentTimeMillis() - 20 * 60_000
        val failed = syncing.copy(error = "The bucket can't be reached.", failingSinceMs = twentyMinutesAgo, lastFailedMs = twentyMinutesAgo)

        assertEquals(SyncLine.Problem("The bucket can't be reached."), syncLine(failed, members = emptyList(), removal = null))
    }

    @Test
    fun aFailedSyncComesBeforeAnUpdate() {
        val both = syncing.copy(error = "The bucket can't be reached.", needsUpdate = true, needsUpdateFrom = listOf("grace"))

        assertEquals(SyncLine.Problem("The bucket can't be reached."), syncLine(both, members = emptyList(), removal = null))
    }

    @Test
    fun aWarningThatSomeoneSignedAsThisDeviceShowsWhileSyncingWorks() {
        val warned = syncing.copy(signedAsThisDevice = true)

        assertEquals(SyncLine.SignedAsThisDevice, syncLine(warned, members = emptyList(), removal = null))
    }

    @Test
    fun aFailedSyncAndAnUpdateComeBeforeTheWarningThatStaysForGood() {
        val warned = syncing.copy(signedAsThisDevice = true)
        val failed = warned.copy(error = "The bucket can't be reached.")
        val update = warned.copy(needsUpdate = true, needsUpdateFrom = listOf("grace"))

        assertEquals(SyncLine.Problem("The bucket can't be reached."), syncLine(failed, members = emptyList(), removal = null))
        assertEquals(SyncLine.UpdateNeeded(emptyList()), syncLine(update, members = emptyList(), removal = null))
    }

    @Test
    fun messagesThatWaitForTheAdminsAppShowBetweenProblemsAndTheWarningThatStaysForGood() {
        val waiting = syncing.copy(waitingForPass = true, signedAsThisDevice = true)
        val failed = waiting.copy(error = "The bucket can't be reached.")

        assertEquals(SyncLine.WaitingForTheAdmin, syncLine(waiting, members = emptyList(), removal = null))
        assertEquals(SyncLine.Problem("The bucket can't be reached."), syncLine(failed, members = emptyList(), removal = null))
    }

    @Test
    fun anUpdateNamesTheMembersWhoseAppsSentWhatThisOneCantRead() {
        val members = listOf(sampleMember("grace", "Grace"), sampleMember("linus0123", ""), sampleMember("ada", "Ada"))
        val update = syncing.copy(needsUpdate = true, needsUpdateFrom = listOf("grace", "stranger", "linus0123"))

        assertEquals(SyncLine.UpdateNeeded(listOf("Grace", "member linus0")), syncLine(update, members, removal = null))
    }

    @Test
    fun anUpdateFromNoKnownMemberNamesNoOne() {
        val update = syncing.copy(needsUpdate = true, needsUpdateFrom = listOf("stranger"))

        assertEquals(SyncLine.UpdateNeeded(emptyList()), syncLine(update, members = emptyList(), removal = null))
    }

    @Test
    fun aRemovalHasItsOwnLineSoItHidesTheSyncLine() {
        val refused = SyncProblems(
            error = "The workspace admin's device no longer accepts this device. Most likely it was removed.",
            failingSinceMs = 1_000,
            lastFailedMs = 1_000,
            needsUpdate = true,
            needsUpdateFrom = emptyList(),
            signedAsThisDevice = true,
            waitingForPass = true,
        )

        assertEquals(null, syncLine(refused, members = emptyList(), removal = Removal.PHONE_REMOVED))
        assertEquals(null, syncLine(refused, members = emptyList(), removal = Removal.YOU_REMOVED))
    }
}
