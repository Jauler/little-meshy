package lt.meshy.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.VpnService
import android.os.Build
import android.util.Log
import java.net.Inet4Address
import java.net.UnknownHostException
import java.util.concurrent.Executors
import uniffi.meshy_android.Copied
import uniffi.meshy_android.Downloads
import uniffi.meshy_android.FileSender
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.MeshNode
import uniffi.meshy_android.Overview
import uniffi.meshy_android.Platform
import uniffi.meshy_android.Receiving
import uniffi.meshy_android.Reported
import uniffi.meshy_android.Shared
import uniffi.meshy_android.Status
import uniffi.meshy_android.TunnelSettings
import uniffi.meshy_android.keepReport

/** Runs the node. Android keeps the service alive for as long as the tunnel is open. */
class MeshVpnService : VpnService(), Platform {
    /** Starting and stopping block, and must not overlap */
    private val worker = Executors.newSingleThreadExecutor()
    private val networks = NetworkTracker()
    private val connectivity by lazy { getSystemService(ConnectivityManager::class.java) }

    @Volatile
    private var node: MeshNode? = null

    override fun onCreate() {
        super.onCreate()
        startLogs(this)
        rememberCurrentNetworks()
        val request = NetworkRequest.Builder()
            .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        connectivity.registerNetworkCallback(request, networkCallback)
        registerReceiver(installs, IntentFilter(Intent.ACTION_PACKAGE_ADDED).apply {
            addAction(Intent.ACTION_PACKAGE_REMOVED)
            addDataScheme("package")
        })
        current = this
    }

    /** The intent is null when Android starts the service again after the app died. */
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            Log.d(TAG, "asked to stop")
            // With the id, it goes on if it was turned on again in the meantime
            worker.execute { stopNode(); stopSelf(startId) }
            return START_NOT_STICKY
        }
        Log.d(TAG, "asked to start, again=${intent == null}")
        isOn = true
        if (intent?.action == ACTION_FROM_BACKGROUND) {
            // Android insists on it. Ends with the tunnel, which keeps the app alive from then on.
            startForeground(Notifications.STARTING_ID, Notifications(this).starting())
        }
        worker.execute { startNode(startId) }
        return START_STICKY
    }

    private fun startNode(startId: Int) {
        // Not afterwards, as openTunnel() can already have failed by then
        lastError = null
        try {
            val running = node
            if (running != null) running.refresh()
            else node = MeshNode.start(filesDir.path, this, downloads(), LeftOut(this).installed())
        } catch (e: MeshException.Failed) {
            fail(e.reason, startId)
        }
    }

    /** Older versions can only send */
    private fun downloads(): Downloads? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) PhoneDownloads(this) else null

    private fun fail(reason: String, startId: Int) {
        Log.e(TAG, "can't start: $reason")
        lastError = reason
        if (node == null) {
            isOn = false
            stopSelf(startId)
        }
    }

    private fun stopNode() {
        node?.stop()
        node = null
    }

    /** The user turned on another VPN, or turned this one off in the system settings. */
    override fun onRevoke() {
        Log.i(TAG, "the VPN was turned off by the system")
        turnedOff()
    }

    /** By the person, but not in this app. So it also stays off after a restart. */
    private fun turnedOff() {
        isOn = false
        Wanted(this).set(false)
        worker.execute { stopNode(); stopSelf() }
    }

    override fun onDestroy() {
        current = null
        isOn = false
        connectivity.unregisterNetworkCallback(networkCallback)
        unregisterReceiver(installs)
        worker.execute(::stopNode)
        worker.shutdown()
        super.onDestroy()
    }

    override fun openTunnel(settings: TunnelSettings): Int {
        val builder = Builder().setSession("little-meshy").setMtu(settings.mtu.toInt())
            .addAddress(settings.address, 32)
        settings.routes.forEach { builder.addRoute(it.address, it.prefix.toInt()) }
        settings.dnsServer?.let { builder.addDnsServer(it) }
        val missing = leaveOutInstalled(settings.leftOut.map { it.name }) {
            builder.addDisallowedApplication(it)
        }
        if (missing.isNotEmpty()) Log.d(TAG, "can't leave out $missing, not installed")
        // Otherwise Android treats all traffic as if it cost money
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) builder.setMetered(false)
        val tunnel = try {
            builder.establish()
        } catch (e: RuntimeException) {
            throw MeshException.Failed("Android refused the tunnel: $e")
        }
        if (tunnel == null) {
            // Another VPN came first, or the permission was taken away, and nobody told us
            lastError = "the VPN permission is missing, turn it on in the app"
            Log.w(TAG, "can't open the tunnel: $lastError")
            turnedOff()
            throw MeshException.Failed("the VPN permission is missing")
        }
        stopForeground(STOP_FOREGROUND_REMOVE)
        return tunnel.detachFd()
    }

    // Both VpnService and Platform have this function
    override fun protect(socket: Int): Boolean = super<VpnService>.protect(socket)

    /**
     * Asks the DNS servers of the networks below the tunnel. Android lets the owner of a VPN do
     * that, but not other apps.
     */
    override fun lookUp(host: String): List<String> {
        @Suppress("DEPRECATION") // it's about now, and callbacks tell about changes
        val outside = connectivity.allNetworks.mapNotNull { network ->
            connectivity.getNetworkCapabilities(network)?.let { network to it }
        }.filter { (_, can) ->
            can.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) &&
                can.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
        }.sortedByDescending { (_, can) ->
            // Android has tried whether these reach the internet
            can.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
        }
        for ((network, _) in outside) try {
            return network.getAllByName(host).mapNotNull { it.hostAddress }
        } catch (e: UnknownHostException) {
            Log.d(TAG, "network $network doesn't find the hub: $e")
        }
        throw MeshException.Failed("no network of this phone knows $host")
    }

    override fun showCopied(text: String) = setClipboard(text)

    /** On the worker, so that it comes after a start that is still going on */
    private fun leaveOut() = worker.execute { node?.leaveOut(LeftOut(this).installed()) }

    /** A tunnel only leaves out the apps that were there when it was made. */
    private val installs = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val app = intent.data?.schemeSpecificPart
            // Which other apps this phone has is private, so not even the log gets them
            if (app !in LeftOut(context).chosen()) return
            // An update keeps the uid
            val update = intent.getBooleanExtra(Intent.EXTRA_REPLACING, false)
            Log.d(TAG, "${intent.action} $app, update=$update")
            if (!update) leaveOut()
        }
    }

    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) =
            report(networks.update(network.toString(), properties.ipv4()), network)

        override fun onLost(network: Network) = report(networks.lost(network.toString()), network)

        private fun report(changed: Boolean, network: Network) {
            Log.d(TAG, "network $network reported, changed=$changed")
            if (changed) node?.networkChanged()
        }
    }

    /** Callbacks for these arrive right away and aren't changes */
    @Suppress("DEPRECATION") // the replacement is the callback itself
    private fun rememberCurrentNetworks() = connectivity.allNetworks.forEach { network ->
        val vpn = connectivity.getNetworkCapabilities(network)
            ?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) ?: true
        val properties = connectivity.getLinkProperties(network)
        if (!vpn && properties != null) networks.update(network.toString(), properties.ipv4())
    }

    private fun LinkProperties.ipv4(): Set<String> =
        linkAddresses.filter { it.address is Inet4Address }.map { it.toString() }.toSet()

    companion object {
        private const val TAG = "meshy"
        private const val ACTION_STOP = "lt.meshy.app.STOP"
        private const val ACTION_FROM_BACKGROUND = "lt.meshy.app.FROM_BACKGROUND"

        @Volatile
        private var current: MeshVpnService? = null

        /** Why it isn't running, for the screen */
        @Volatile
        var lastError: String? = null
            private set

        /** Whether it should run. Starting takes a moment. */
        @Volatile
        var isOn = false
            private set

        /** Blocks, so don't call it on the main thread. */
        fun status(): Status? = current?.node?.status()

        /** For the screen. Blocks as well. */
        fun overview(): Overview? = current?.node?.overview()

        /** The devices that take files. Blocks as well. */
        fun receivers(): List<Receiving> = current?.node?.receivers().orEmpty()

        fun sendTo(device: String): FileSender = current?.node?.sendTo(device)
            ?: throw MeshException.Failed("little-meshy is off")

        /** Sends the logs of the last hours, or keeps them until the next start. Blocks long. */
        fun report(text: String): Reported = current?.node?.report(text) ?: keepReport(text)

        /** Sends a text to the clipboard of the other devices. Blocks for up to half a minute. */
        fun share(text: String): Shared = running().share(text)

        /** The newest text that was copied on any device. Blocks just as long. */
        fun newestCopy(): Copied? = running().newestCopy()

        private fun running(): MeshNode =
            current?.node ?: throw MeshException.Failed("little-meshy is off")

        /** After the choice of apps changed. If it's off, the next start reads them. */
        fun leaveOut() {
            current?.leaveOut()
        }

        /** Makes a running node ask the hub for changes. */
        fun start(context: Context) {
            Wanted(context).set(true)
            isOn = true
            lastError = null
            context.startService(Intent(context, MeshVpnService::class.java))
        }

        /** While the app has no screen. Android only allows it for a few reasons, or throws. */
        fun startFromBackground(context: Context) {
            context.startForegroundService(
                Intent(context, MeshVpnService::class.java).setAction(ACTION_FROM_BACKGROUND)
            )
            Wanted(context).set(true)
            isOn = true
        }

        fun stop(context: Context) {
            Wanted(context).set(false)
            isOn = false
            if (current == null) return
            context.startService(
                Intent(context, MeshVpnService::class.java).setAction(ACTION_STOP)
            )
        }
    }
}
