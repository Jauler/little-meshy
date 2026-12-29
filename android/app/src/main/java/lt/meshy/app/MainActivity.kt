package lt.meshy.app

import android.app.Activity
import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import android.widget.TextView

/** Trial: takes the configuration from the intent and starts the VPN. */
class MainActivity : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContentView(TextView(this).apply { text = "little-meshy trial" })
        val consent = VpnService.prepare(this)
        if (consent != null) startActivityForResult(consent, 1) else start()
    }

    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        if (result == RESULT_OK) start()
    }

    private fun start() {
        startService(Intent(this, MeshVpnService::class.java).putExtras(intent))
    }
}
