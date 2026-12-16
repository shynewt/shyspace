package dev.shynewt.shyspace.notices

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DistributorChoiceTest {
    private val own = "dev.shynewt.shyspace"
    private val ntfy = "io.heckel.ntfy"
    private val nextPush = "org.unifiedpush.distributor.nextpush"

    @Test
    fun withOnlyPlayServicesTheAppDeliversThroughItsOwnWay() {
        assertEquals(own, pickDistributor(listOf(own), own, saved = null, phoneDefault = null))
    }

    @Test
    fun anInstalledDistributorWinsOverTheBuiltInWayAndTwoArePickedByPackageName() {
        assertEquals(ntfy, pickDistributor(listOf(own, nextPush, ntfy), own, saved = null, phoneDefault = null))
        assertEquals(ntfy, pickDistributor(listOf(nextPush, ntfy), own, saved = own, phoneDefault = null))
    }

    @Test
    fun thePhonesDefaultDistributorComesBeforeTheOrderOfNames() {
        assertEquals(nextPush, pickDistributor(listOf(own, ntfy, nextPush), own, saved = null, phoneDefault = nextPush))
    }

    @Test
    fun theSavedDistributorStaysWhileItIsInstalled() {
        assertEquals(nextPush, pickDistributor(listOf(own, ntfy, nextPush), own, saved = nextPush, phoneDefault = ntfy))
        assertEquals(ntfy, pickDistributor(listOf(own, ntfy), own, saved = nextPush, phoneDefault = null))
    }

    @Test
    fun theBuiltInWayStaysOnlyWhileNothingElseIsInstalled() {
        assertEquals(own, pickDistributor(listOf(own), own, saved = own, phoneDefault = null))
        assertEquals(ntfy, pickDistributor(listOf(own, ntfy), own, saved = own, phoneDefault = null))
    }

    @Test
    fun withNoDistributorAndNoPlayServicesThereIsNoWay() {
        assertNull(pickDistributor(emptyList(), own, saved = own, phoneDefault = null))
    }
}
