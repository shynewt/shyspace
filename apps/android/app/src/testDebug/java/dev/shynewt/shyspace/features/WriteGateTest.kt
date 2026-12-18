package dev.shynewt.shyspace.features

import dev.shynewt.shyspace.core.Removal
import dev.shynewt.shyspace.features.channel.WriteGate
import dev.shynewt.shyspace.features.channel.writeGate
import dev.shynewt.shyspace.sampleChannel
import dev.shynewt.shyspace.sampleMember
import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.shy_core.ChannelKind

class WriteGateTest {
    private val grace = sampleMember("grace", "Grace")

    @Test
    fun aChannelYouAreInIsOpen() {
        assertEquals(WriteGate.OPEN, writeGate(sampleChannel("general"), listOf(grace), removal = null))
    }

    @Test
    fun aChannelYouAreNoLongerInCanOnlyBeRead() {
        assertEquals(WriteGate.NOT_A_MEMBER, writeGate(sampleChannel("plans").copy(isMember = false), listOf(grace), removal = null))
    }

    @Test
    fun aDirectMessageIsReadOnlyOnlyOnceEveryoneElseLeftTheWorkspace() {
        val dm = sampleChannel("dm", kind = ChannelKind.DM, dmMembers = listOf("grace"))
        assertEquals(WriteGate.OPEN, writeGate(dm, listOf(grace), removal = null))
        assertEquals(WriteGate.OTHERS_LEFT, writeGate(dm, listOf(grace.copy(active = false)), removal = null))
        val group = dm.copy(dmMembers = listOf("grace", "linus"))
        assertEquals(WriteGate.OPEN, writeGate(group, listOf(grace.copy(active = false), sampleMember("linus", "Linus")), removal = null))
    }

    @Test
    fun aMissingKeyStillLetsYouWriteButNotBeingInTheChannelComesFirst() {
        val missingKey = sampleChannel("plans", kind = ChannelKind.PRIVATE).copy(isMissingKey = true)
        assertEquals(WriteGate.MISSING_KEY, writeGate(missingKey, listOf(grace), removal = null))
        assertEquals(WriteGate.NOT_A_MEMBER, writeGate(missingKey.copy(isMember = false), listOf(grace), removal = null))
    }

    @Test
    fun aRemovedPhoneCanWriteNowhereWhateverTheChannel() {
        assertEquals(WriteGate.PHONE_REMOVED, writeGate(sampleChannel("general"), listOf(grace), Removal.PHONE_REMOVED))
        assertEquals(WriteGate.YOU_REMOVED, writeGate(sampleChannel("general"), listOf(grace), Removal.YOU_REMOVED))
        assertEquals(WriteGate.LIKELY_REMOVED, writeGate(sampleChannel("general"), listOf(grace), Removal.LIKELY_REMOVED))
        assertEquals(WriteGate.PHONE_REMOVED, writeGate(sampleChannel("plans").copy(isMember = false), listOf(grace), Removal.PHONE_REMOVED))
        assertEquals(WriteGate.YOU_REMOVED, writeGate(sampleChannel("plans").copy(isMember = false), listOf(grace), Removal.YOU_REMOVED))
        assertEquals(WriteGate.OPEN, writeGate(sampleChannel("general"), listOf(grace), removal = null))
    }
}
