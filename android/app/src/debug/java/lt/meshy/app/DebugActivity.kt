package lt.meshy.app

import android.app.Activity
import android.net.VpnService
import android.os.Bundle
import android.util.Log
import java.io.File
import kotlin.concurrent.thread
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.join

/**
 * For tests. An activity, because Android doesn't let background apps start services.
 * `--es do on|off|join|status`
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
            else -> Log.e("meshy", "unknown debug command $what")
        }
        finish()
    }
}
