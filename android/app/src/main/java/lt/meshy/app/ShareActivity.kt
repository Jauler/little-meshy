package lt.meshy.app

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.TextView
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import uniffi.meshy_android.Receiving
import uniffi.meshy_android.membership

/** What the share button of other apps opens: choose a device, and [SendService] does the rest. */
class ShareActivity : Activity() {
    /** Everything that changes on the screen */
    private data class Shown(
        val text: String,
        val devices: List<Receiving> = emptyList(),
        val action: Action? = null,
    )

    private enum class Action(val label: String) { TURN_ON("Turn on"), OPEN("Open little-meshy") }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var worker: ExecutorService
    private var shown: Shown? = null
    private var chosen: String? = null

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        startLogs(this)
        setContentView(R.layout.share)
        window.setLayout(MATCH_PARENT, WRAP_CONTENT)
        window.setGravity(Gravity.BOTTOM)
        chosen = saved?.getString(CHOSEN)
        val files = sharedFiles(intent)
        if (files.isEmpty() && sharedText(intent) == null) {
            Log.w("meshy", "nothing to send in what was shared")
            return finish()
        }
        findViewById<TextView>(R.id.share_title).text = when (files.size) {
            0 -> "Send this text to"
            1 -> "Send this file to"
            else -> "Send ${files.size} files to"
        }
        findViewById<View>(R.id.share_cancel).setOnClickListener { finish() }
        // Makes a running node ask the hub, as the list may have changed
        if (saved == null && MeshVpnService.isOn) MeshVpnService.start(this)
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        out.putString(CHOSEN, chosen)
    }

    override fun onStart() {
        super.onStart()
        worker = Executors.newSingleThreadExecutor()
        update()
    }

    override fun onStop() {
        main.removeCallbacksAndMessages(null)
        worker.shutdown()
        super.onStop()
    }

    /** Repeats itself while the screen is visible. */
    private fun update() {
        val worker = worker
        worker.execute {
            val now = look()
            main.post {
                if (worker.isShutdown) return@post
                show(now)
                main.postDelayed(::update, UPDATE_MS)
            }
        }
    }

    /** What to show now. Blocks. */
    private fun look(): Shown {
        val network = try {
            membership(filesDir.path)
        } catch (e: Exception) {
            return Shown(e.reason().sentence(), action = Action.OPEN)
        }
        if (network == null) return Shown("This phone isn't in a network yet.", action = Action.OPEN)
        if (!MeshVpnService.isOn) {
            val why = MeshVpnService.lastError?.sentence()
            return Shown(why ?: "little-meshy is off.", action = Action.TURN_ON)
        }
        val devices = MeshVpnService.receivers()
        if (devices.isNotEmpty()) return Shown("", devices)
        val overview = MeshVpnService.overview()
        if (overview == null || overview.asking) return Shown("Asking the hub…")
        if (!overview.connected) return Shown("Connecting…")
        return Shown("No device takes files. Turn that on for some on the hub's page.")
    }

    /** Only when something changed, or a tap could miss */
    private fun show(now: Shown) {
        if (now == shown) return
        shown = now
        findViewById<TextView>(R.id.share_text).apply {
            text = now.text
            visibility = if (now.text.isEmpty()) View.GONE else View.VISIBLE
        }
        val list = findViewById<ViewGroup>(R.id.devices)
        list.removeAllViews()
        for (device in now.devices) {
            val row = layoutInflater.inflate(R.layout.device, list, false)
            row.findViewById<TextView>(R.id.device_name).text = device.name
            row.findViewById<View>(R.id.device_offline).visibility =
                if (device.offline) View.VISIBLE else View.GONE
            row.setOnClickListener { choose(device.name) }
            list.addView(row)
        }
        findViewById<Button>(R.id.share_action).apply {
            visibility = if (now.action == null) View.GONE else View.VISIBLE
            text = now.action?.label
            setOnClickListener { act(now.action) }
        }
    }

    private fun act(action: Action?) = when (action) {
        Action.TURN_ON -> {
            val consent = VpnService.prepare(this)
            if (consent == null) MeshVpnService.start(this)
            else startActivityForResult(consent, CONSENT)
        }
        Action.OPEN -> {
            startActivity(Intent(this, MainActivity::class.java))
            finish()
        }
        null -> {}
    }

    private fun choose(device: String) {
        if (chosen != null) return
        chosen = device
        // Without it the progress isn't visible, but sending works
        if (!askForNotifications(this, NOTIFICATIONS)) send()
    }

    private fun send() {
        SendService.start(this, intent, chosen ?: return)
        finish()
    }

    override fun onRequestPermissionsResult(
        request: Int, permissions: Array<out String>, results: IntArray,
    ) = send()

    @Deprecated("The replacement is in AndroidX, which this app doesn't need otherwise")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        if (request == CONSENT && result == RESULT_OK) MeshVpnService.start(this)
    }

    private companion object {
        const val CONSENT = 1
        const val NOTIFICATIONS = 2
        const val CHOSEN = "chosen"
        const val UPDATE_MS = 1000L
    }
}

/** Returns whether the person is asked now. Android itself stops asking after two times no. */
fun askForNotifications(activity: Activity, request: Int): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return false
    val permission = Manifest.permission.POST_NOTIFICATIONS
    if (activity.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) return false
    activity.requestPermissions(arrayOf(permission), request)
    return true
}
