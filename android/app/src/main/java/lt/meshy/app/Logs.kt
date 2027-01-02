package lt.meshy.app

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import uniffi.meshy_android.startLogging

private const val RELEASE_LOG = "info,telio=warn,neptun=warn,hickory=error"
private const val DEBUG_LOG = "debug,neptun=info"

/** To be called first by everything that Android can start. Only the first call counts. */
fun startLogs(context: Context) {
    val filter = if (BuildConfig.DEBUG) DEBUG_LOG else RELEASE_LOG
    val device = "${Build.MANUFACTURER} ${Build.MODEL}, Android ${Build.VERSION.RELEASE}"
    startLogging(filter, context.filesDir.path, device, newCrash(context))
}

/** How the app ended the last time, if that was a crash. Each is only told once. */
private fun newCrash(context: Context): String? {
    // Before Android 11 there is no way to know
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null
    val manager = context.getSystemService(ActivityManager::class.java)
    val exit = manager.getHistoricalProcessExitReasons(null, 0, 1).firstOrNull() ?: return null
    val seen = context.getSharedPreferences("exits", Context.MODE_PRIVATE)
    if (exit.timestamp <= seen.getLong("last", 0)) return null
    seen.edit().putLong("last", exit.timestamp).apply()
    val how = when (exit.reason) {
        ApplicationExitInfo.REASON_CRASH -> "in Kotlin"
        ApplicationExitInfo.REASON_CRASH_NATIVE -> "in native code"
        ApplicationExitInfo.REASON_ANR -> "didn't respond any more"
        // Such as saving memory, an update, or the user
        else -> return null
    }
    return "$how: ${exit.description}"
}
