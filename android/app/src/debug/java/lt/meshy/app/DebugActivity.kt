package lt.meshy.app

import android.app.Activity
import android.net.VpnService
import android.os.Bundle
import android.util.Log
import java.io.File
import uniffi.meshy_android.nodeBlock

/**
 * For tests, which prepare the files with `run-as`. An activity, because Android doesn't
 * let background apps start services. `--es do on|off|entry`
 */
class DebugActivity : Activity() {
    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        when (val what = intent.getStringExtra("do")) {
            "on" -> {
                // Also switches the VPN to this app when there is consent
                if (VpnService.prepare(this) != null) Log.e("meshy", "no VPN consent yet")
                MeshVpnService.start(this)
            }
            "off" -> MeshVpnService.stop(this)
            "entry" -> File(filesDir, "entry.toml").writeText(
                nodeBlock(
                    intent.getStringExtra("name")!!,
                    intent.getStringExtra("ip")!!,
                    Store(filesDir).key,
                )
            )
            else -> Log.e("meshy", "unknown debug command $what")
        }
        finish()
    }
}
