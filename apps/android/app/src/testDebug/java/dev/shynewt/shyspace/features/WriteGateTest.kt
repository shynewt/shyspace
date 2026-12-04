package dev.shynewt.shyspace.features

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
        assertEquals(WriteGate.OPEN, writeGate(sampleChannel("general"), listOf(grace)))
    }

    @Test
    fun aChannelYouAreNoLongerInCanOnlyBeRead() {
        assertEquals(WriteGate.NOT_A_MEMBER, writeGate(sampleChannel("plans").copy(isMember = false), listOf(grace)))
    }

    @Test
    fun aDirectMessageIsReadOnlyOnlyOnceEveryoneElseLeftTheWorkspace() {
        val dm = sampleChannel("dm", kind = ChannelKind.DM, dmMembers = listOf("grace"))
        assertEquals(WriteGate.OPEN, writeGate(dm, listOf(grace)))
        assertEquals(WriteGate.OTHERS_LEFT, writeGate(dm, listOf(grace.copy(active = false))))
        val group = dm.copy(dmMembers = listOf("grace", "linus"))
        assertEquals(WriteGate.OPEN, writeGate(group, listOf(grace.copy(active = false), sampleMember("linus", "Linus"))))
    }

    @Test
    fun aMissingKeyStillLetsYouWriteButNotBeingInTheChannelComesFirst() {
        val missingKey = sampleChannel("plans", kind = ChannelKind.PRIVATE).copy(isMissingKey = true)
        assertEquals(WriteGate.MISSING_KEY, writeGate(missingKey, listOf(grace)))
        assertEquals(WriteGate.NOT_A_MEMBER, writeGate(missingKey.copy(isMember = false), listOf(grace)))
    }
}
