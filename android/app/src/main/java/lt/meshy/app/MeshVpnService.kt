package lt.meshy.app

import android.content.Intent
import android.net.VpnService
import android.util.Log
import kotlin.concurrent.thread
import uniffi.meshy_android.Host
import uniffi.meshy_android.Trial

class MeshVpnService : VpnService(), Host {
    private var trial: Trial? = null

    override fun onStartCommand(intent: Intent, flags: Int, startId: Int): Int {
        thread {
            try {
                trial?.stop()
                val tun = Builder().setSession("little-meshy")
                    .addAddress(intent.getStringExtra("ip")!!, 32)
                    .addRoute("100.64.0.0", 10).setMtu(1420).establish()!!
                val mesh = String(android.util.Base64.decode(intent.getStringExtra("mesh"), 0))
                val t = Trial.start(tun.detachFd(), intent.getStringExtra("key")!!, mesh, this)
                trial = t
                while (trial === t) {
                    Log.i("MESHY", "STATUS " + t.status())
                    Thread.sleep(3000)
                }
            } catch (e: Throwable) {
                Log.e("MESHY", "failed", e)
            }
        }
        return START_NOT_STICKY
    }

    override fun protect(fd: Int): Boolean = super<VpnService>.protect(fd)
    override fun log(line: String) { line.chunked(3500).forEach { Log.d("MESHY", it) } }
}
