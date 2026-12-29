package lt.meshy.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NetworkTrackerTest {
    private val tracker = NetworkTracker()
    private val home = setOf("192.168.1.5/24")

    @Test
    fun `the same addresses again are no change`() {
        assertTrue(tracker.update("wifi", home))
        assertFalse(tracker.update("wifi", home))
    }

    @Test
    fun `a new address or network is a change`() {
        tracker.update("wifi", home)
        assertTrue(tracker.update("wifi", setOf("10.0.0.9/24")))
        assertTrue(tracker.update("mobile", setOf("100.70.1.1/32")))
    }

    @Test
    fun `a network counts as lost once`() {
        tracker.update("wifi", home)
        assertTrue(tracker.lost("wifi"))
        assertFalse(tracker.lost("wifi"))
        assertTrue("the same address after a break", tracker.update("wifi", home))
    }

    @Test
    fun `a network without addresses isn't usable yet`() {
        assertFalse(tracker.update("wifi", emptySet()))
        tracker.update("wifi", home)
        assertTrue(tracker.update("wifi", emptySet()))
    }
}
