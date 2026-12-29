package lt.meshy.app

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Typeface
import android.net.VpnService
import android.os.Bundle
import android.os.Handler
import android.os.Looper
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
import uniffi.meshy_android.inviteUrl
import uniffi.meshy_android.join
import uniffi.meshy_android.leave
import uniffi.meshy_android.membership

/** The only screen: joining a network, then on and off, and the peers. */
class MainActivity : Activity() {
    private val folder by lazy { filesDir.path }
    private val main = Handler(Looper.getMainLooper())
    private lateinit var worker: ExecutorService

    private lateinit var joining: View
    private lateinit var invite: EditText
    private lateinit var joinButton: Button
    private lateinit var member: View
    private lateinit var power: Switch
    private lateinit var state: TextView
    private lateinit var peers: TextView

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        setContentView(createViews())
        // A click and not a change, so that refresh() can set the switch
        power.setOnClickListener { if (power.isChecked) turnOn() else MeshVpnService.stop(this) }
        // Not again when the screen was only rotated
        if (saved == null) openLink(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openLink(intent)
    }

    private fun createViews(): View {
        val space = (16 * resources.displayMetrics.density).toInt()
        fun column(vararg views: View) = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            views.forEach(::addView)
        }
        fun text(size: Float = 16f) = TextView(this).apply {
            textSize = size
            setPadding(0, 0, 0, space)
        }
        fun button(label: String, action: () -> Unit) = Button(this).apply {
            text = label
            setOnClickListener { action() }
        }

        invite = EditText(this).apply { hint = "Code of the invite"; maxLines = 4 }
        joinButton = button("Join") { confirmJoin(invite.text.toString()) }
        joining = column(
            text(20f).apply { text = "Join a network" },
            text().apply {
                text = "Scan the QR code of the invite with the camera, or paste its code here."
            },
            invite,
            joinButton,
        )
        power = Switch(this).apply {
            text = "Connect to the mesh"
            textSize = 18f
            minHeight = 3 * space
        }
        state = text()
        peers = text(14f).apply { typeface = Typeface.MONOSPACE }
        member = column(power, state, peers, button("Leave the network", ::confirmLeave))
        return ScrollView(this).apply {
            fitsSystemWindows = true
            addView(column(joining, member).apply { setPadding(space, space, space, space) })
        }
    }

    override fun onStart() {
        super.onStart()
        worker = Executors.newSingleThreadExecutor()
        showMembership()
        refresh()
    }

    override fun onStop() {
        main.removeCallbacksAndMessages(null)
        // Not shutdownNow(), as joining should finish
        worker.shutdown()
        super.onStop()
    }

    private fun showMembership() {
        val joined = try {
            membership(folder) != null
        } catch (e: MeshException.Failed) {
            tell(e.reason)
            false
        }
        joining.visibility = if (joined) View.GONE else View.VISIBLE
        member.visibility = if (joined) View.VISIBLE else View.GONE
    }

    /** Runs only while the screen is visible. */
    private fun refresh() {
        val worker = worker
        worker.execute {
            val status = MeshVpnService.status()
            val problem = if (status == null) MeshVpnService.problem() else null
            main.post {
                if (worker.isShutdown) return@post
                show(status, problem)
                main.postDelayed(::refresh, REFRESH_MS)
            }
        }
    }

    private fun show(status: Status?, problem: String?) {
        power.isChecked = MeshVpnService.isRunning
        val lines = if (status == null) listOf(problem ?: "Off") else listOf(
            "${status.name}  ${status.ip}",
            if (status.relayConnected) "relay connected" else "no relay",
        ) + status.problems
        state.update(lines.joinToString("\n"))
        peers.update(status?.peers.orEmpty().joinToString("\n") {
            val link = when (it.link) {
                Link.OFFLINE -> "offline"
                Link.IDLE -> "idle"
                Link.RELAY -> "through relay"
                Link.DIRECT -> "direct"
            }
            "${it.name}  ${it.ip}  $link"
        })
    }

    /** Setting the same text again would draw the screen again. */
    private fun TextView.update(new: String) {
        if (text.toString() != new) text = new
    }

    /** From the camera, or from any website, so nothing happens without asking. */
    private fun openLink(intent: Intent) {
        val link = intent.data?.takeIf { intent.action == Intent.ACTION_VIEW } ?: return
        confirmJoin(link.toString())
    }

    private fun confirmJoin(invite: String) {
        val url = try {
            membership(folder)?.let { return tell("This phone is already in the network of $it.") }
            inviteUrl(invite)
        } catch (e: MeshException.Failed) {
            return tell(e.reason)
        }
        AlertDialog.Builder(this).setMessage("Join the network of $url?")
            .setPositiveButton("Join") { _, _ -> join(invite) }
            .setNegativeButton("Cancel", null).show()
    }

    private fun join(invite: String) {
        joinButton.isEnabled = false
        inBackground({ join(folder, invite) }) { result ->
            joinButton.isEnabled = true
            result.onSuccess {
                this.invite.setText("")
                turnOn()
            }.onFailure { tell("Joining failed: ${it.message}") }
        }
    }

    private fun confirmLeave() {
        AlertDialog.Builder(this).setMessage("Leave the network? Coming back needs a new invite.")
            .setPositiveButton("Leave") { _, _ -> leave(force = false) }
            .setNegativeButton("Cancel", null).show()
    }

    private fun leave(force: Boolean) {
        MeshVpnService.stop(this)
        inBackground({ leave(folder, force) }) { result ->
            result.onFailure {
                AlertDialog.Builder(this).setMessage("The hub couldn't be told: ${it.message}")
                    .setPositiveButton("Leave anyway") { _, _ -> leave(force = true) }
                    .setNegativeButton("Cancel", null).show()
            }
        }
    }

    /** For calls that wait for the hub. The result arrives only while the screen is there. */
    private fun <R> inBackground(call: () -> R, done: (Result<R>) -> Unit) {
        val worker = worker
        worker.execute {
            val result = runCatching(call)
            main.post {
                if (worker.isShutdown) return@post
                showMembership()
                done(result)
            }
        }
    }

    private fun tell(message: String) {
        AlertDialog.Builder(this).setMessage(message).setPositiveButton("OK", null).show()
    }

    private fun turnOn() {
        val consent = VpnService.prepare(this)
        if (consent == null) MeshVpnService.start(this)
        else startActivityForResult(consent, CONSENT)
    }

    @Deprecated("The replacement is in AndroidX, which this app doesn't need otherwise")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        if (request == CONSENT && result == RESULT_OK) MeshVpnService.start(this)
    }

    private companion object {
        const val CONSENT = 1
        const val REFRESH_MS = 1000L
    }
}
