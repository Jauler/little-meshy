package lt.meshy.app

import android.app.Activity
import android.content.ClipboardManager
import java.io.File

/** For tests: writes what is on the clipboard to a file. Android only allows that with focus. */
class DebugPasteActivity : Activity() {
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        if (!hasFocus) return
        val clip = getSystemService(ClipboardManager::class.java).primaryClip
        val text = clip?.getItemAt(0)?.text ?: ""
        val file = File(filesDir, "pasted.new")
        file.writeText("${intent.getStringExtra("id")}\n$text")
        file.renameTo(File(filesDir, "pasted"))
        finish()
    }
}
