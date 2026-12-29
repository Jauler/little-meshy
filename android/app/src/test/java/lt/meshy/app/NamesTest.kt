package lt.meshy.app

import org.junit.Assert.assertEquals
import org.junit.Test

class NamesTest {
    @Test
    fun `any model becomes a valid name`() {
        assertEquals("oneplus-a5000", nodeName("ONEPLUS A5000"))
        assertEquals("pixel-8-pro", nodeName(" Pixel 8 (Pro)! "))
        assertEquals("phone", nodeName("手机"))
        assertEquals("phone", nodeName(""))
        assertEquals("a".repeat(62), nodeName("a".repeat(62) + " b"))
    }
}
