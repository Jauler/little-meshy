package lt.meshy.app

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Typeface
import android.net.Uri
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.TextWatcher
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import uniffi.meshy_android.Link
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.Status
import uniffi.meshy_android.nodeBlock

/** The only screen: on and off, the peers, and what's needed to join a network. */
class MainActivity : Activity() {
    private val store by lazy { Store(filesDir) }
    private val preferences by lazy { getSharedPreferences("entry", MODE_PRIVATE) }
    private val main = Handler(Looper.getMainLooper())
    private lateinit var worker: ExecutorService

    private lateinit var power: Switch
    private lateinit var state: TextView
    private lateinit var peers: TextView
    private lateinit var name: EditText
    private lateinit var ip: EditText
    private lateinit var entry: TextView

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        setContentView(createViews())
        name.setText(preferences.getString("name", nodeName(Build.MODEL)))
        ip.setText(preferences.getString("ip", "100.64.1."))
        val showEntry = object : TextWatcher {
            override fun afterTextChanged(text: Editable) = showEntry()
            override fun beforeTextChanged(s: CharSequence, a: Int, b: Int, c: Int) = Unit
            override fun onTextChanged(s: CharSequence, a: Int, b: Int, c: Int) = Unit
        }
        name.addTextChangedListener(showEntry)
        ip.addTextChangedListener(showEntry)
        showEntry()
        // A click and not a change, so that refresh() can set the switch
        power.setOnClickListener { if (power.isChecked) turnOn() else MeshVpnService.stop(this) }
    }

    private fun createViews(): View {
        val space = (16 * resources.displayMetrics.density).toInt()
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(space, space, space, space)
        }
        fun <V : View> add(view: V) = view.also { column.addView(it) }
        fun title(text: String) = add(TextView(this)).apply {
            this.text = text
            textSize = 18f
            setPadding(0, space, 0, 0)
        }
        fun button(text: String, action: () -> Unit) = add(Button(this)).apply {
            this.text = text
            setOnClickListener { action() }
        }

        power = add(Switch(this)).apply { text = "Connect to the mesh"; textSize = 18f }
        state = add(TextView(this))
        peers = add(TextView(this)).apply { typeface = Typeface.MONOSPACE }
        button("Import network file") {
            val open = Intent(Intent.ACTION_OPEN_DOCUMENT).setType("*/*")
            startActivityForResult(open.addCategory(Intent.CATEGORY_OPENABLE), IMPORT)
        }
        title("This device's entry for the network file")
        name = add(EditText(this)).apply { hint = "Name"; isSingleLine = true }
        ip = add(EditText(this)).apply { hint = "Mesh address"; isSingleLine = true }
        entry = add(TextView(this)).apply {
            typeface = Typeface.MONOSPACE
            setTextIsSelectable(true)
        }
        button("Share entry") {
            val send = Intent(Intent.ACTION_SEND).setType("text/plain")
                .putExtra(Intent.EXTRA_TEXT, entry.text.toString())
            startActivity(Intent.createChooser(send, null))
        }
        return ScrollView(this).apply { fitsSystemWindows = true; addView(column) }
    }

    override fun onStart() {
        super.onStart()
        worker = Executors.newSingleThreadExecutor()
        refresh()
    }

    override fun onStop() {
        main.removeCallbacksAndMessages(null)
        worker.shutdownNow()
        super.onStop()
    }

    /** Runs only while the screen is visible. */
    private fun refresh() {
        val worker = worker
        worker.execute {
            val status = MeshVpnService.status()
            main.post {
                if (worker.isShutdown) return@post
                show(status)
                main.postDelayed(::refresh, REFRESH_MS)
            }
        }
    }

    private fun show(status: Status?) {
        power.isChecked = MeshVpnService.isRunning
        val lines = when {
            status != null -> listOf(
                "${status.name}  ${status.ip}",
                if (status.relayConnected) "relay connected" else "no relay",
            ) + status.problems
            else -> listOfNotNull(
                if (store.network == null) "No network file yet" else "Off",
                MeshVpnService.lastError,
            )
        }
        state.text = lines.joinToString("\n")
        peers.text = status?.peers.orEmpty().joinToString("\n") {
            val link = when (it.link) {
                Link.OFFLINE -> "offline"
                Link.RELAY -> "through relay"
                Link.DIRECT -> "direct"
            }
            "${it.name}  ${it.ip}  $link"
        }
    }

    private fun showEntry() {
        val (name, ip) = name.text.toString() to ip.text.toString()
        preferences.edit().putString("name", name).putString("ip", ip).apply()
        entry.text = nodeBlock(name, ip, store.key)
    }

    private fun turnOn() {
        val consent = VpnService.prepare(this)
        if (consent == null) MeshVpnService.start(this)
        else startActivityForResult(consent, CONSENT)
    }

    @Deprecated("The replacement is in AndroidX, which this app doesn't need otherwise")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        if (result != RESULT_OK) return
        when (request) {
            CONSENT -> MeshVpnService.start(this)
            IMPORT -> data?.data?.let(::import)
        }
    }

    private fun import(file: Uri) {
        val message = try {
            val text = contentResolver.openInputStream(file)?.use { it.reader().readText() }
            val member = store.import(text.orEmpty())
            name.setText(member.name)
            ip.setText(member.ip)
            if (MeshVpnService.isRunning) MeshVpnService.start(this)
            "Imported. This device is ${member.name}, ${member.ip}."
        } catch (e: MeshException.Failed) {
            "This file can't be used:\n${e.reason}"
        } catch (e: java.io.IOException) {
            "Can't read the file: ${e.message}"
        }
        AlertDialog.Builder(this).setMessage(message).setPositiveButton("OK", null).show()
    }

    private companion object {
        const val CONSENT = 1
        const val IMPORT = 2
        const val REFRESH_MS = 1000L
    }
}
