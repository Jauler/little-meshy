package lt.meshy.app

import android.app.Activity
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.graphics.drawable.Drawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.TextWatcher
import android.util.LruCache
import android.view.View
import android.view.ViewGroup
import android.widget.BaseAdapter
import android.widget.EditText
import android.widget.ImageView
import android.widget.ListView
import android.widget.Switch
import android.widget.TextView
import java.util.concurrent.Executors

/** An app in the list */
data class Choice(val app: String, val name: String)

/** Those that are left out come first. Only when the list opens, so that no row moves away. */
fun inOrder(all: List<Choice>, leftOut: Set<String>): List<Choice> =
    all.sortedWith(compareBy({ it.app !in leftOut }, { it.name.lowercase() }, { it.app }))

fun search(all: List<Choice>, text: String): List<Choice> =
    all.filter { it.name.contains(text.trim(), ignoreCase = true) }

/** Which of these apps are on this phone, as far as Android tells us */
fun PackageManager.installed(apps: Collection<String>): List<ApplicationInfo> = apps.mapNotNull {
    try {
        getApplicationInfo(it, 0)
    } catch (e: PackageManager.NameNotFoundException) {
        null
    }
}

/** Chooses the apps that behave as if little-meshy was off. */
class AppsActivity : Activity() {
    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor()
    private val choices by lazy { LeftOut(this) }
    private val leftOut = mutableSetOf<String>()
    private val list = Rows()
    private var all: List<Choice>? = null

    private val search by lazy { findViewById<EditText>(R.id.search) }
    private val empty by lazy { findViewById<TextView>(R.id.empty) }

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        startLogs(this)
        setContentView(R.layout.apps)
        leftOut += choices.chosen()
        findViewById<ListView>(R.id.apps).apply {
            adapter = list
            emptyView = empty
            setOnItemClickListener { _, _, position, _ -> switch(list.getItem(position).app) }
        }
        search.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(text: CharSequence, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(text: CharSequence, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(text: Editable) = show()
        })
        val chosen = leftOut.toSet()
        worker.execute {
            val found = inOrder(find(chosen), chosen)
            main.post { all = found; show() }
        }
    }

    /** All at once, as each change briefly interrupts connections. */
    override fun onStop() {
        super.onStop()
        if (!isChangingConfigurations) MeshVpnService.leaveOut()
    }

    override fun onDestroy() {
        main.removeCallbacksAndMessages(null)
        worker.shutdownNow()
        super.onDestroy()
    }

    /** Every app with an icon, and those that are left out by default or by choice. Slow. */
    private fun find(chosen: Set<String>): List<Choice> {
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val withIcon = packageManager.queryIntentActivities(launcher, 0)
            .map { it.activityInfo.applicationInfo }
        val others = packageManager.installed(chosen + ANDROID_AUTO)
        return (withIcon + others).distinctBy { it.packageName }
            // Files and the clipboard need the mesh
            .filter { it.packageName != packageName }
            .map { Choice(it.packageName, it.loadLabel(packageManager).toString()) }
    }

    private fun show() {
        val all = all ?: return
        empty.text = "No app has this name"
        list.show(search(all, search.text.toString()))
    }

    private fun switch(app: String) {
        val leaveOut = app !in leftOut
        if (leaveOut) leftOut += app else leftOut -= app
        choices.choose(app, leaveOut)
        list.notifyDataSetChanged()
    }

    private inner class Rows : BaseAdapter() {
        private var shown = emptyList<Choice>()
        /** Only some, as they are large */
        private val icons = LruCache<String, Drawable>(50)

        fun show(apps: List<Choice>) {
            shown = apps
            notifyDataSetChanged()
        }

        override fun getCount() = shown.size
        override fun getItem(position: Int) = shown[position]
        override fun getItemId(position: Int) = position.toLong()

        override fun getView(position: Int, old: View?, parent: ViewGroup): View {
            val row = old ?: layoutInflater.inflate(R.layout.app, parent, false)
            val choice = getItem(position)
            row.findViewById<TextView>(R.id.app_name).text = choice.name
            row.findViewById<Switch>(R.id.app_switch).isChecked = choice.app in leftOut
            showIcon(row.findViewById(R.id.app_icon), choice.app)
            return row
        }

        /** Loading takes a moment, and the row can show another app by then. */
        private fun showIcon(view: ImageView, app: String) {
            view.tag = app
            val known = icons.get(app)
            view.setImageDrawable(known)
            if (known != null) return
            worker.execute {
                val icon = packageManager.installed(listOf(app)).firstOrNull()
                    ?.loadIcon(packageManager) ?: return@execute
                main.post {
                    icons.put(app, icon)
                    if (view.tag == app) view.setImageDrawable(icon)
                }
            }
        }
    }
}
