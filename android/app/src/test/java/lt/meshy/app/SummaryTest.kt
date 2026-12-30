package lt.meshy.app

import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.meshy_android.Shared

class SummaryTest {
    @Test
    fun `tells who doesn't have it`() {
        val a = listOf("laptop")
        val b = listOf("desktop", "nas")
        val none = emptyList<String>()
        assertEquals("Sent to your devices", Shared(b, none).summary())
        assertEquals("Sent to laptop, but not to desktop, nas", Shared(a, b).summary())
        assertEquals("Not sent, no answer from laptop", Shared(none, a).summary())
        assertEquals("Your other devices can get it when they ask", Shared(none, none).summary())
    }
}
