package lt.meshy.app

import android.content.pm.PackageManager.NameNotFoundException
import org.junit.Assert.assertEquals
import org.junit.Test

class LeftOutTest {
    @Test
    fun `Android Auto is left out without choosing anything`() {
        assertEquals(setOf(ANDROID_AUTO), leftOut(emptyMap()))
        assertEquals(setOf(ANDROID_AUTO, "bank"), leftOut(mapOf("bank" to true)))
    }

    @Test
    fun `a default that was switched off stays off`() {
        assertEquals(setOf("bank"), leftOut(mapOf(ANDROID_AUTO to false, "bank" to true)))
        assertEquals(emptySet<String>(), leftOut(mapOf(ANDROID_AUTO to false, "bank" to false)))
        assertEquals(setOf(ANDROID_AUTO), leftOut(mapOf(ANDROID_AUTO to true)))
    }

    @Test
    fun `missing apps don't keep the others in the mesh`() {
        val done = mutableListOf<String>()
        val missing = leaveOutInstalled(listOf("bank", "gone", "car")) {
            if (it == "gone") throw NameNotFoundException()
            done += it
        }
        assertEquals(listOf("gone"), missing)
        assertEquals(listOf("bank", "car"), done)
    }

    @Test
    fun `the list starts with the apps that are left out`() {
        val names = listOf("Zoo", "bank", "Car", "Atlas").map { Choice(it.lowercase(), it) }
        val sorted = inOrder(names, setOf("zoo", "car"))
        assertEquals(listOf("Car", "Zoo", "Atlas", "bank"), sorted.map { it.name })
        assertEquals(listOf("Car", "Atlas", "bank"), search(sorted, " A ").map { it.name })
    }
}
