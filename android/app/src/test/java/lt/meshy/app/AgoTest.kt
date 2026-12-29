package lt.meshy.app

import org.junit.Assert.assertEquals
import org.junit.Test

class AgoTest {
    @Test
    fun everyUnitIsUsed() {
        val minute = 60_000L
        val expected = mapOf(
            -5 * minute to "just now",
            minute - 1 to "just now",
            minute to "1 min ago",
            59 * minute to "59 min ago",
            60 * minute to "1 h ago",
            24 * 60 * minute to "a day ago",
            49 * 60 * minute to "2 days ago",
        )
        expected.forEach { (age, text) -> assertEquals(text, ago(age)) }
    }
}
