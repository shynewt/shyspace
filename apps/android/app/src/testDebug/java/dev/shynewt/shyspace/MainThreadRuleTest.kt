package dev.shynewt.shyspace

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.Description
import org.junit.runners.model.Statement

class MainThreadRuleTest {
    /** Work that takes a while to stop once cancelled, as a core call resuming late does. */
    private class SlowToStop(started: CompletableDeferred<Unit>, stopped: AtomicBoolean) : ViewModel() {
        init {
            viewModelScope.launch {
                try {
                    started.complete(Unit)
                    awaitCancellation()
                } finally {
                    withContext(NonCancellable) { delay(200) }
                    stopped.set(true)
                }
            }
        }
    }

    @Test
    fun aViewModelsWorkHasStoppedBeforeTheMainThreadIsReset() {
        val rule = MainThreadRule()
        val stopped = AtomicBoolean(false)
        val test = object : Statement() {
            override fun evaluate() {
                val started = CompletableDeferred<Unit>()
                rule.viewModel { SlowToStop(started, stopped) }
                runBlocking { started.await() }
            }
        }

        rule.apply(test, Description.EMPTY).evaluate()

        assertTrue("its work ran to the end before the test was over", stopped.get())
    }

    /** Records the thread it was cleared on, as a screen's handle on a workspace closes then. */
    private class ClosesOnClear(closedOn: AtomicReference<String>) : ViewModel() {
        init {
            addCloseable { closedOn.set(Thread.currentThread().name) }
        }
    }

    @Test
    fun viewModelsAreClearedOnTheMainThreadAsOnAPhone() {
        val rule = MainThreadRule()
        val closedOn = AtomicReference<String>()
        val test = object : Statement() {
            override fun evaluate() {
                rule.viewModel { ClosesOnClear(closedOn) }
            }
        }

        rule.apply(test, Description.EMPTY).evaluate()

        assertEquals("cleared where its work runs, so it can't close under that work", "test-main", closedOn.get())
    }
}
