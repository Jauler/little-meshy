package lt.meshy.app

import android.app.Activity
import android.app.Dialog
import android.content.Intent
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.net.VpnService
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.Switch
import android.widget.TextView
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import kotlin.concurrent.thread
import lt.meshy.app.MeshPicture.Links
import uniffi.meshy_android.Membership
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.Overview
import uniffi.meshy_android.Reported
import uniffi.meshy_android.inviteUrl
import uniffi.meshy_android.join
import uniffi.meshy_android.leave
import uniffi.meshy_android.membership

/** Joining a network, then on and off, and the status. */
class MainActivity : Activity() {
    private enum class Look(val word: String, val color: Int, val links: Links) {
        ALONE("Join your network", R.color.off, Links.NONE),
        OFF("Off", R.color.off, Links.NONE),
        CONNECTING("Connecting", R.color.connecting, Links.DASHED),
        CONNECTED("Connected", R.color.launcher_background, Links.SOLID);

        val isOn get() = this == CONNECTING || this == CONNECTED
    }

    /** Everything that changes on the screen */
    private data class Shown(
        val look: Look,
        val hub: String,
        val detail: String,
        val settings: String,
        val leftOut: Int = 0,
        val receivesFiles: Boolean = false,
    )

    private val folder by lazy { filesDir.path }
    private val main = Handler(Looper.getMainLooper())
    private val nextUpdate = Runnable { update() }
    private lateinit var worker: ExecutorService
    private var shown: Shown? = null
    private var sheet: Dialog? = null

    /** To tell about files. Once per start is enough. */
    private var askedForNotifications = false

    private val panel by lazy { findViewById<View>(R.id.panel) }
    private val picture by lazy { findViewById<MeshPicture>(R.id.picture) }
    private val power by lazy { findViewById<Switch>(R.id.power) }
    private val settings by lazy { findViewById<TextView>(R.id.settings) }
    private val invite by lazy { findViewById<EditText>(R.id.invite) }
    private val joinButton by lazy { findViewById<Button>(R.id.join) }

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        startLogs(this)
        setContentView(R.layout.main)
        drawBehindBars()
        // A click and not a change, so that show() can set the switch
        power.setOnClickListener { if (power.isChecked) turnOn() else turnOff() }
        findViewById<View>(R.id.refresh).setOnClickListener { refreshSettings() }
        findViewById<View>(R.id.left_out).setOnClickListener {
            startActivity(Intent(this, AppsActivity::class.java))
        }
        findViewById<View>(R.id.leave).setOnClickListener { confirmLeave() }
        findViewById<View>(R.id.report).setOnClickListener { reportProblem() }
        joinButton.setOnClickListener { confirmJoin(invite.text.toString()) }
        invite.setOnEditorActionListener { _, _, _ -> confirmJoin(invite.text.toString()); true }
        // Not again when the screen was only rotated
        if (saved == null) openLink(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openLink(intent)
    }

    override fun onStart() {
        super.onStart()
        worker = Executors.newSingleThreadExecutor()
        update()
    }

    override fun onStop() {
        main.removeCallbacksAndMessages(null)
        // Not shutdownNow(), as joining should finish
        worker.shutdown()
        super.onStop()
    }

    override fun onDestroy() {
        sheet?.dismiss()
        super.onDestroy()
    }

    /** The color of the status reaches the top edge. From Android 15 on, that's always so. */
    @Suppress("DEPRECATION") // the replacements need Android 11
    private fun drawBehindBars() {
        window.decorView.systemUiVisibility = BEHIND_BARS
        val screen = findViewById<View>(R.id.screen)
        screen.setOnApplyWindowInsetsListener { _, insets ->
            panel.setPadding(panel.paddingLeft, insets.systemWindowInsetTop, panel.paddingRight, 0)
            // The keyboard counts as well
            screen.setPadding(
                insets.systemWindowInsetLeft, 0,
                insets.systemWindowInsetRight, insets.systemWindowInsetBottom,
            )
            insets
        }
    }

    /** Repeats itself while the screen is visible. */
    private fun update() {
        val worker = worker
        worker.execute {
            val now = look()
            main.post {
                if (worker.isShutdown) return@post
                show(now)
                updateIn(UPDATE_MS)
            }
        }
    }

    /** Replaces the next update, so that there is never more than one */
    private fun updateIn(milliseconds: Long) {
        main.removeCallbacks(nextUpdate)
        main.postDelayed(nextUpdate, milliseconds)
    }

    /** What to show now. Blocks. */
    private fun look(): Shown {
        val network = try {
            membership(folder)
        } catch (e: MeshException.Failed) {
            return Shown(Look.ALONE, "", e.reason, "")
        } ?: return Shown(Look.ALONE, "", HOW_TO_JOIN, "")
        val hub = network.url.removePrefix("https://")
        val leftOut = LeftOut(this).installed().size
        val address = network.ip?.let { "This phone is $it" }.orEmpty()
        if (!MeshVpnService.isOn) {
            val detail = MeshVpnService.lastError?.sentence() ?: address
            return Shown(Look.OFF, hub, detail, "Also happens when you turn it on", leftOut)
        }
        // Nothing yet while it starts
        val overview = MeshVpnService.overview()
        val look = if (overview?.connected == true) Look.CONNECTED else Look.CONNECTING
        val problems = overview?.problems.orEmpty().joinToString("\n") { it.sentence() }
        return Shown(
            look, hub, problems.ifEmpty { address }, updated(overview), leftOut,
            receivesFiles = overview?.receivesFiles == true,
        )
    }

    private fun updated(overview: Overview?): String {
        val updated = overview?.updated
        return when {
            overview == null || overview.asking -> ASKING
            updated == null -> "The hub hasn't answered yet"
            else -> "Updated ${ago(System.currentTimeMillis() - updated)}"
        }
    }

    /** Setting the same again would draw the screen again. */
    private fun show(now: Shown) {
        if (now == shown) return
        shown = now
        val look = now.look
        val alone = look == Look.ALONE
        findViewById<View>(R.id.joining).visibility = if (alone) View.VISIBLE else View.GONE
        findViewById<View>(R.id.member).visibility = if (alone) View.GONE else View.VISIBLE
        power.visibility = if (alone) View.GONE else View.VISIBLE

        val ground = getColor(look.color)
        val ink = getColor(if (look.isOn) R.color.on_color else R.color.ink)
        panel.setBackgroundColor(ground)
        picture.show(look.links, ink)
        for ((id, text) in listOf(
            R.id.hub to now.hub, R.id.word to look.word, R.id.detail to now.detail,
        )) {
            val view = findViewById<TextView>(id)
            view.setTextColor(ink)
            if (view.text.toString() != text) view.text = text
        }
        power.isChecked = look.isOn
        power.thumbTintList = ColorStateList.valueOf(if (look.isOn) ground else ink)
        findViewById<View>(R.id.refresh).isEnabled = look.isOn
        settings.text = now.settings
        findViewById<TextView>(R.id.left_out_count).text = when (now.leftOut) {
            0 -> "None"
            1 -> "1 app"
            else -> "${now.leftOut} apps"
        }
        showBarIcons(darkOnTop = !look.isOn)
        if (now.receivesFiles && !askedForNotifications) {
            askedForNotifications = true
            askForNotifications(this, NOTIFICATIONS)
        }
    }

    @Suppress("DEPRECATION") // the replacement needs Android 11
    private fun showBarIcons(darkOnTop: Boolean) {
        val mode = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        val day = mode != Configuration.UI_MODE_NIGHT_YES
        val top = if (day && darkOnTop) View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR else 0
        val bottom = if (day) View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR else 0
        window.decorView.systemUiVisibility = BEHIND_BARS or top or bottom
    }

    private fun refreshSettings() {
        // Makes a running node ask the hub
        MeshVpnService.start(this)
        settings.text = ASKING
        shown = null
        updateIn(UPDATE_MS)
    }

    private fun reportProblem() = openSheet(
        "Report a problem",
        "What went wrong? This sends the logs of the last two hours to the device in your " +
            "network that collects them.",
        "Send",
        danger = false,
        asksForText = true,
    ) { text ->
        val row = findViewById<View>(R.id.report)
        val label = findViewById<TextView>(R.id.report_label)
        row.isEnabled = false
        label.text = "Sending the report…"
        // Not on the worker, which would stop updating the screen
        thread {
            val result = runCatching { MeshVpnService.report(text) }
            main.post {
                row.isEnabled = true
                label.text = "Report a problem"
                if (!worker.isShutdown) tellReported(result)
            }
        }
    }

    private fun tellReported(result: Result<Reported>) = result.onSuccess {
        when (it) {
            is Reported.Sent -> tell("Report sent", "It's on ${it.to} now.")
            is Reported.Waiting ->
                tell("Report saved", "It will be sent later, because ${it.why}.")
        }
    }.onFailure { tell("Reporting failed", it.reason().sentence()) }

    /** From the camera, or from any website, so nothing happens without asking. */
    private fun openLink(intent: Intent) {
        val link = intent.data?.takeIf { intent.action == Intent.ACTION_VIEW } ?: return
        confirmJoin(link.toString())
    }

    private fun confirmJoin(invite: String) {
        val url = try {
            membership(folder)?.let {
                return tell("Already in a network", "Leave ${it.name} first to join another one.")
            }
            inviteUrl(invite)
        } catch (e: MeshException.Failed) {
            return tell("This invite doesn't work", e.reason.sentence())
        }
        ask(
            "Join ${url.removePrefix("https://")}?",
            "This phone and the devices in that network will be able to reach each other.",
            "Join",
        ) { join(invite) }
    }

    private val Membership.name get() = url.removePrefix("https://")

    private fun join(invite: String) {
        joinButton.isEnabled = false
        joinButton.text = "Joining…"
        inBackground({ join(folder, invite) }) { result ->
            joinButton.isEnabled = true
            joinButton.text = "Join"
            result.onSuccess {
                this.invite.setText("")
                turnOn()
            }.onFailure { tell("Joining failed", it.reason().sentence()) }
        }
    }

    private fun confirmLeave() {
        val name = try {
            membership(folder)?.name ?: return
        } catch (e: MeshException.Failed) {
            return tell("Something is wrong", e.reason.sentence())
        }
        ask("Leave $name?", "You need a new invite to come back.", "Leave", danger = true) {
            leave(force = false)
        }
    }

    private fun leave(force: Boolean) {
        MeshVpnService.stop(this)
        inBackground({ leave(folder, force) }) { result ->
            result.onFailure {
                ask(
                    "Leave without the hub?",
                    "${it.reason().sentence()}. It would keep listing this phone.",
                    "Leave anyway",
                    danger = true,
                ) { leave(force = true) }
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
                done(result)
                update()
            }
        }
    }

    private fun tell(title: String, message: String) =
        openSheet(title, message, "OK", danger = false, asksForText = false, confirmed = null)

    private fun ask(
        question: String,
        consequence: String,
        action: String,
        danger: Boolean = false,
        confirmed: () -> Unit,
    ) = openSheet(question, consequence, action, danger, asksForText = false) { confirmed() }

    /** Without anything to confirm, there is nothing to cancel either. */
    private fun openSheet(
        title: String,
        text: String,
        action: String,
        danger: Boolean,
        asksForText: Boolean,
        confirmed: ((String) -> Unit)?,
    ) {
        sheet?.dismiss()
        sheet = Dialog(this, R.style.Sheet).apply {
            setContentView(R.layout.sheet)
            findViewById<TextView>(R.id.question).text = title
            findViewById<TextView>(R.id.consequence).text = text
            val answer = findViewById<EditText>(R.id.text)
            answer.visibility = if (asksForText) View.VISIBLE else View.GONE
            findViewById<View>(R.id.cancel).apply {
                visibility = if (confirmed == null) View.GONE else View.VISIBLE
                setOnClickListener { dismiss() }
            }
            findViewById<Button>(R.id.confirm).apply {
                this.text = action
                if (danger) {
                    backgroundTintList = ColorStateList.valueOf(getColor(R.color.danger))
                    setTextColor(getColor(R.color.on_color))
                }
                setOnClickListener { dismiss(); confirmed?.invoke(answer.text.toString()) }
            }
            window?.setLayout(MATCH_PARENT, WRAP_CONTENT)
            window?.setGravity(Gravity.BOTTOM)
            show()
        }
    }

    private fun turnOn() {
        val consent = VpnService.prepare(this)
        if (consent == null) MeshVpnService.start(this)
        else startActivityForResult(consent, CONSENT)
        showSwitchAgain()
    }

    private fun turnOff() {
        MeshVpnService.stop(this)
        showSwitchAgain()
    }

    /** The tap moved the switch, but only the service knows whether it's on. */
    private fun showSwitchAgain() {
        shown = null
        update()
    }

    @Deprecated("The replacement is in AndroidX, which this app doesn't need otherwise")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        if (request == CONSENT && result == RESULT_OK) MeshVpnService.start(this)
    }

    @Suppress("DEPRECATION") // see drawBehindBars()
    private companion object {
        const val CONSENT = 1
        const val NOTIFICATIONS = 2
        const val UPDATE_MS = 1000L
        const val ASKING = "Asking the hub…"
        const val HOW_TO_JOIN = "Point your camera at the QR code of an invite and open the link."
        const val BEHIND_BARS = View.SYSTEM_UI_FLAG_LAYOUT_STABLE or
            View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
    }
}
