package lt.meshy.app

import android.annotation.TargetApi
import android.app.Activity
import android.app.NotificationManager
import android.content.ContentValues
import android.content.Intent
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import android.provider.MediaStore
import android.util.Log
import java.io.File
import kotlin.concurrent.thread
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.breakTransport
import uniffi.meshy_android.join

/**
 * For tests. An activity, because Android doesn't let background apps start services.
 * `--es do on|off|join|status|share|cancel|break`
 */
class DebugActivity : Activity() {
    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        startLogs(this)
        when (val what = intent.getStringExtra("do")) {
            "on" -> {
                // Also switches the VPN to this app when there is consent
                if (VpnService.prepare(this) != null) Log.e("meshy", "no VPN consent yet")
                MeshVpnService.start(this)
            }
            "off" -> MeshVpnService.stop(this)
            "join" -> thread {
                try {
                    val member = join(filesDir.path, intent.getStringExtra("invite")!!)
                    Log.i("meshy", "test joined as ${member.name}")
                } catch (e: MeshException.Failed) {
                    Log.e("meshy", "test can't join: ${e.reason}")
                }
            }
            // Not in the log, as Android drops lines when there are many
            "status" -> thread {
                val peers = MeshVpnService.status()?.peers.orEmpty()
                val lines = listOf(intent.getStringExtra("id")) + peers.map { "${it.name} ${it.link}" }
                val file = File(filesDir, "status.new")
                file.writeText(lines.joinToString("\n"))
                file.renameTo(File(filesDir, "status"))
            }
            // Two of our own downloads, as adb can only share one file
            "share" -> startActivity(shareTwo())
            // Presses the button in the notification, which changes too often for the test's tools
            "cancel" -> getSystemService(NotificationManager::class.java).activeNotifications
                .firstNotNullOf { it.notification.actions?.firstOrNull() }.actionIntent.send()
            "break" -> breakTransport()
            else -> Log.e("meshy", "unknown debug command $what")
        }
        finish()
    }

    @TargetApi(Build.VERSION_CODES.Q)
    private fun shareTwo(): Intent {
        val files = listOf("one.txt", "two.txt").map { name ->
            val values = ContentValues().apply { put(MediaStore.MediaColumns.DISPLAY_NAME, name) }
            val file = contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)!!
            contentResolver.openOutputStream(file)!!.use { it.write(name.toByteArray()) }
            file
        }
        return Intent(this, ShareActivity::class.java).setAction(Intent.ACTION_SEND_MULTIPLE)
            .setType("text/plain")
            .putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(files))
    }
}
