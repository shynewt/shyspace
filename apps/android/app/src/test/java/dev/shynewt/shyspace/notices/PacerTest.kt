package dev.shynewt.shyspace.notices

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PacerTest {
    @Test
    fun eachActionStartsAGapAfterTheLastOneEnded() = runTest {
        val pacer = Pacer(250, clock = { testScheduler.currentTime })
        val started = mutableListOf<Long>()

        repeat(3) { pacer.paced { started += testScheduler.currentTime } }

        assertEquals(listOf(0L, 250L, 500L), started)
    }

    @Test
    fun anActionLongAfterTheLastOneStartsAtOnce() = runTest {
        val pacer = Pacer(250, clock = { testScheduler.currentTime })
        pacer.paced {}
        delay(1_000)

        val started = pacer.paced { testScheduler.currentTime }

        assertEquals(1_000L, started)
    }

    @Test
    fun actionsAskedForTogetherTakeTurns() = runTest {
        val pacer = Pacer(250, clock = { testScheduler.currentTime })
        val started = mutableListOf<Long>()

        List(3) { launch { pacer.paced { started += testScheduler.currentTime } } }.forEach { it.join() }

        assertEquals(listOf(0L, 250L, 500L), started)
    }
}
