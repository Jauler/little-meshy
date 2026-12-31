package lt.meshy.app

import android.app.ActivityManager
import android.app.ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.VpnService
import android.os.Build
import android.util.Log
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.membership

/**
 * Whether the person wants little-meshy to be on. Unlike [MeshVpnService.isOn], it survives a
 * restart, and a failure doesn't change it.
 */
class Wanted(context: Context) {
    private val saved = context.getSharedPreferences("wanted", Context.MODE_PRIVATE)

    /** Nothing before the first change, or if that was in a version before 0.5.0 */
    fun get(): Boolean? = if (saved.contains(ON)) saved.getBoolean(ON, false) else null

    fun set(on: Boolean) = saved.edit().putBoolean(ON, on).apply()

    private companion object {
        const val ON = "on"
    }
}

/** What to do after the phone started or the app was updated */
enum class Next {
    START,
    STAY_OFF,

    /** Another VPN is on, or the permission for ours is gone */
    GIVE_WAY,
}

/** The questions are only asked when it matters. [prepare] pushes out any other VPN. */
fun next(
    wanted: Boolean?,
    ranBefore: () -> Boolean,
    otherVpn: () -> Boolean,
    prepare: () -> Boolean,
): Next = when {
    !(wanted ?: ranBefore()) -> Next.STAY_OFF
    otherVpn() || !prepare() -> Next.GIVE_WAY
    else -> Next.START
}

/** Turns little-meshy on again, if it was on. Android only calls this after the first unlock. */
class Autostart : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val updated = intent.action == Intent.ACTION_MY_PACKAGE_REPLACED
        if (!updated && intent.action != Intent.ACTION_BOOT_COMPLETED) return
        startLogs(context)
        // The person was faster
        if (MeshVpnService.isOn) return
        val wanted = Wanted(context).get()
        val next = next(
            wanted,
            ranBefore = { updated && ranBefore(context) },
            otherVpn = { otherVpn(context) },
            prepare = { VpnService.prepare(context) == null },
        )
        Log.i(TAG, "${intent.action}, wanted=$wanted, next=$next")
        when (next) {
            Next.STAY_OFF -> {}
            // Like when that happens while it's on
            Next.GIVE_WAY -> Wanted(context).set(false)
            Next.START -> try {
                MeshVpnService.startFromBackground(context)
            } catch (e: RuntimeException) {
                Log.e(TAG, "Android refused to start it: $e")
            }
        }
    }

    /**
     * For the update from a version that didn't remember it: the open tunnel gave the app exactly
     * this importance. Before Android 11 there is no way to know.
     */
    private fun ranBefore(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return false
        val manager = context.getSystemService(ActivityManager::class.java)
        val exit = manager.getHistoricalProcessExitReasons(null, 0, 1).firstOrNull()
        Log.i(TAG, "nothing remembered, the app ended with importance ${exit?.importance}")
        return exit?.importance == IMPORTANCE_FOREGROUND_SERVICE
    }

    /** Our own can still be listed for a moment after the app was stopped. */
    @Suppress("DEPRECATION") // the replacement is a callback, which would be too late
    private fun otherVpn(context: Context): Boolean {
        val connectivity = context.getSystemService(ConnectivityManager::class.java)
        val own = try {
            membership(context.filesDir.path)?.ip
        } catch (e: MeshException.Failed) {
            null
        }
        return connectivity.allNetworks.any { network ->
            val isVpn = connectivity.getNetworkCapabilities(network)
                ?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
            val addresses = connectivity.getLinkProperties(network)?.linkAddresses.orEmpty()
            isVpn && addresses.none { it.address.hostAddress == own }
        }
    }

    private companion object {
        const val TAG = "meshy"
    }
}
