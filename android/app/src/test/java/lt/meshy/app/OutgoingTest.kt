package lt.meshy.app

import java.util.Date
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class OutgoingTest {
    @Test
    fun `the progress of empty and growing files is no problem`() {
        assertEquals(listOf(100, 0, 50, 100), listOf(percent(0, 0), percent(0, 9), percent(2, 4), percent(9, 4)))
        assertEquals(75, percent(3L shl 40, 4L shl 40))
    }

    @Test
    fun `the name of a text has nothing that other systems refuse`() {
        val name = textFileName(Date(0))
        assertTrue(name, Regex("Text [0-9-]+ [0-9.]+\\.txt").matches(name))
    }
}
