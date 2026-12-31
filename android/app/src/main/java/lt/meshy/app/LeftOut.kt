package lt.meshy.app

import android.content.Context
import android.content.pm.PackageManager.NameNotFoundException
import uniffi.meshy_android.App

/** Doesn't connect to the car while a VPN is on. May have no icon, so the manifest names it. */
const val ANDROID_AUTO = "com.google.android.projection.gearhead"

private val DEFAULTS = setOf(ANDROID_AUTO)

/**
 * The apps that behave as if little-meshy was off, by package name. Only what the person chose is
 * saved, so that a default that was switched off stays off. Leaving the network keeps it.
 */
class LeftOut(context: Context) {
    private val packages = context.packageManager
    private val choices = context.getSharedPreferences("left_out", Context.MODE_PRIVATE)

    /** Android Auto is chosen by default, also where it isn't installed */
    fun chosen(): Set<String> = leftOut(choices.all.mapValues { (_, chosen) -> chosen == true })

    fun installed(): List<App> =
        packages.installed(chosen()).map { App(it.packageName, it.uid) }

    fun choose(app: String, leaveOut: Boolean) = choices.edit().putBoolean(app, leaveOut).apply()
}

fun leftOut(choices: Map<String, Boolean>): Set<String> =
    DEFAULTS.filter { choices[it] != false }.toSet() + choices.filterValues { it }.keys

/**
 * Hands each app to [leaveOut], and returns those that Android doesn't know, as they can be
 * removed at any time.
 */
fun leaveOutInstalled(apps: List<String>, leaveOut: (String) -> Unit): List<String> =
    apps.filter { app ->
        try {
            leaveOut(app)
            false
        } catch (e: NameNotFoundException) {
            true
        }
    }
