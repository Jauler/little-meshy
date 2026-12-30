package lt.meshy.app

import android.app.Activity
import android.app.PendingIntent
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import android.util.Log
import android.widget.Toast
import kotlin.concurrent.thread
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.Shared

private const val TAG = "meshy"

/** Works from the background as well. Never log the text. */
fun Context.setClipboard(text: String) {
    try {
        val clipboard = getSystemService(ClipboardManager::class.java)
        clipboard.setPrimaryClip(ClipData.newPlainText("little-meshy", text))
        Log.d(TAG, "${text.length} characters are on the clipboard now")
    } catch (e: RuntimeException) {
        // Such as a text that this version of Android finds too long
        Log.w(TAG, "Android didn't take a text for the clipboard: $e")
    }
}

/** What to tell the user after a text was sent */
fun Shared.summary(): String = when {
    to.isEmpty() && notTo.isEmpty() -> "Your other devices can get it when they ask"
    notTo.isEmpty() -> "Sent to your devices"
    to.isEmpty() -> "Not sent, no answer from ${notTo.joinToString()}"
    else -> "Sent to ${to.joinToString()}, but not to ${notTo.joinToString()}"
}

/** More than it takes when any other device is there */
private const val PATIENCE_MS = 4_000L

/**
 * Does the work, says how it went, and closes the activity, which nobody can see. It has to stay
 * until then: from Android 13 on, an app without permission for notifications can only show
 * something like this while it's in front.
 */
private fun Activity.tellAndFinish(work: () -> String) {
    val main = Handler(Looper.getMainLooper())
    fun tell(text: String) {
        Toast.makeText(applicationContext, text, Toast.LENGTH_LONG).show()
        finish()
    }
    // It's in the way of whatever is behind it, so not for long
    val goOn = Runnable { tell("Still waiting for your other devices") }
    main.postDelayed(goOn, PATIENCE_MS)
    thread {
        val text = try {
            work()
        } catch (e: MeshException.Failed) {
            Log.d(TAG, "the clipboard didn't work: ${e.reason}")
            e.reason.replaceFirstChar(Char::uppercase)
        }
        main.post {
            main.removeCallbacks(goOn)
            tell(text)
        }
    }
}

/** "Send to my devices", in the menu for selected text and in the share menu */
class SendActivity : Activity() {
    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        startLogs(this)
        // Android made it again, such as when the phone was turned
        if (saved != null) return finish()
        val text = when (intent.action) {
            Intent.ACTION_PROCESS_TEXT -> intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)
            else -> intent.getCharSequenceExtra(Intent.EXTRA_TEXT)
        }
        tellAndFinish {
            if (text.isNullOrEmpty()) "There is no text in it"
            else MeshVpnService.share(text.toString()).summary()
        }
    }
}

/** Gets the newest copy. An activity, as that's how a tile can close the panel it's on. */
class FetchActivity : Activity() {
    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        startLogs(this)
        if (saved != null) return finish()
        val app = applicationContext
        tellAndFinish {
            val copied = MeshVpnService.newestCopy()
            if (copied != null) app.setClipboard(copied.text)
            if (copied == null) "Nothing was copied yet" else "Copied from ${copied.from}"
        }
    }
}

/** "Get clipboard" in the Quick Settings */
class ClipboardTile : TileService() {
    override fun onStartListening() {
        val tile = qsTile ?: return
        tile.state = if (MeshVpnService.isOn) Tile.STATE_INACTIVE else Tile.STATE_UNAVAILABLE
        tile.updateTile()
    }

    override fun onClick() = unlockAndRun {
        val fetch = Intent(this, FetchActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val flags = PendingIntent.FLAG_IMMUTABLE
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, fetch, flags))
        } else {
            @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
            startActivityAndCollapse(fetch)
        }
    }
}
