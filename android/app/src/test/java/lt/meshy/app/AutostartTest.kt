package lt.meshy.app

import org.junit.Assert.assertEquals
import org.junit.Test

class AutostartTest {
    private val asked = mutableListOf<String>()

    private fun after(
        wanted: Boolean?,
        ranBefore: Boolean = false,
        otherVpn: Boolean = false,
        permission: Boolean = true,
    ): Next {
        asked.clear()
        return next(
            wanted,
            { asked += "ran"; ranBefore },
            { asked += "other"; otherVpn },
            { asked += "prepare"; permission },
        )
    }

    @Test
    fun `it starts again only if it was on`() {
        assertEquals(Next.START, after(wanted = true))
        assertEquals(Next.STAY_OFF, after(wanted = false, ranBefore = true))
    }

    @Test
    fun `another VPN is never pushed out`() {
        after(wanted = false)
        assertEquals(emptyList<String>(), asked)
        assertEquals(Next.GIVE_WAY, after(wanted = true, otherVpn = true))
        assertEquals(listOf("other"), asked)
    }

    @Test
    fun `without the permission it stays off`() {
        assertEquals(Next.GIVE_WAY, after(wanted = true, permission = false))
    }

    @Test
    fun `whether it ran counts only when nothing is remembered`() {
        assertEquals(Next.START, after(wanted = null, ranBefore = true))
        assertEquals(Next.STAY_OFF, after(wanted = null, ranBefore = false))
        after(wanted = true)
        assertEquals(listOf("other", "prepare"), asked)
    }
}
