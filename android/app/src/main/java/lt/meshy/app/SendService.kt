package lt.meshy.app

import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import uniffi.meshy_android.MeshException
import uniffi.meshy_android.Sending

/**
 * Sends what was shared, one share after the other, with a notification about the progress.
 * In the foreground, so that Android lets it finish when the person does something else.
 */
class SendService : Service() {
    private val worker = Executors.newSingleThreadExecutor()
    private val notifications by lazy { Notifications(this) }

    /** The shares that the person wants to stop, by their start ids */
    private val stopped = ConcurrentHashMap.newKeySet<Int>()

    @Volatile
    private var isEnding = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopped.add(intent.getIntExtra(EXTRA_SHARE, NONE))
            // Behind the others, as this is the newest id
            worker.execute { stopSelf(startId) }
            return START_NOT_STICKY
        }
        // Android insists on it for every start
        inForeground()
        // The permission to read the files lasts until stopSelf() with this id
        worker.execute {
            if (intent != null) send(intent, startId)
            stopSelf(startId)
        }
        return START_NOT_STICKY
    }

    private fun inForeground() {
        val first = notifications.sending("Sending files", "", null, null)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val type = ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            startForeground(Notifications.SENDING_ID, first, type)
        } else {
            startForeground(Notifications.SENDING_ID, first)
        }
    }

    private fun send(intent: Intent, share: Int) {
        val device = intent.getStringExtra(EXTRA_DEVICE) ?: return
        val awake = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "meshy:sending")
        awake.acquire(LONGEST_MS)
        try {
            val files = outgoing(this, intent)
            if (files.isEmpty()) error("there is nothing in it that can be sent")
            sendAll(files, device, share)
            val what = if (files.size == 1) files[0].name else "${files.size} files"
            notifications.sent("Sent to $device", what)
        } catch (_: Stopped) {
            Log.d(TAG, "sending was stopped")
        } catch (e: Exception) {
            Log.w(TAG, "sending failed: ${e.reason()}")
            notifications.sent("Sending to $device failed", e.reason().sentence())
        } finally {
            if (awake.isHeld) awake.release()
        }
    }

    private fun sendAll(files: List<Outgoing>, device: String, share: Int) {
        MeshVpnService.sendTo(device).use { sender ->
            files.forEachIndexed { index, file ->
                val number = if (files.size == 1) "" else ", ${index + 1} of ${files.size}"
                val title = "Sending to $device$number"
                val stop = stopIntent(share)
                notifications.update(notifications.sending(title, file.name, null, stop))
                try {
                    if (isStopped(share)) throw Stopped()
                    val opened = file.open()
                    val size = opened.statSize
                    val view = object : Sending {
                        override fun update(sent: ULong, problem: String?): Boolean {
                            val text = problem?.let { "Waiting: $it" } ?: file.name
                            val percent = percent(sent.toLong(), size)
                            notifications.update(notifications.sending(title, text, percent, stop))
                            return !isStopped(share)
                        }
                    }
                    sender.send(file.name, opened.detachFd(), view)
                } catch (e: Exception) {
                    if (isStopped(share)) throw Stopped()
                    val arrived = if (files.size == 1) "" else ". $index of ${files.size} files have arrived"
                    throw IllegalStateException("${file.name}: ${e.reason()}$arrived")
                }
            }
        }
    }

    private fun isStopped(share: Int) = isEnding || share in stopped

    private fun stopIntent(share: Int) = PendingIntent.getService(
        this,
        share,
        Intent(this, SendService::class.java).setAction(ACTION_STOP).putExtra(EXTRA_SHARE, share),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /** From Android 15 on, after 6 hours in a day */
    override fun onTimeout(startId: Int, type: Int) {
        Log.w(TAG, "Android doesn't let us send for longer")
        stopSelf()
    }

    override fun onDestroy() {
        isEnding = true
        worker.shutdown()
        super.onDestroy()
    }

    private class Stopped : Exception()

    companion object {
        private const val TAG = "meshy"
        private const val NONE = -1
        private const val ACTION_STOP = "lt.meshy.app.STOP_SENDING"
        private const val EXTRA_SHARE = "share"
        private const val EXTRA_DEVICE = "device"
        private const val LONGEST_MS = 6 * 60 * 60 * 1000L

        /** `shared` is what the other app gave us. Only works while we are on the screen. */
        fun start(context: Context, shared: Intent, device: String) {
            val files = sharedFiles(shared)
            val intent = Intent(context, SendService::class.java)
                .setAction(shared.action)
                .putExtra(EXTRA_DEVICE, device)
                .putExtra(Intent.EXTRA_TEXT, sharedText(shared))
            if (shared.action == Intent.ACTION_SEND_MULTIPLE) {
                intent.putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(files))
            } else {
                intent.putExtra(Intent.EXTRA_STREAM, files.firstOrNull())
            }
            if (files.isNotEmpty()) {
                // Hands on the permission to read them, which our screen loses when it closes
                intent.clipData = ClipData.newRawUri(null, files[0]).apply {
                    files.drop(1).forEach { addItem(ClipData.Item(it)) }
                }
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startForegroundService(intent)
        }
    }
}

fun percent(sent: Long, size: Long): Int =
    if (size <= 0) 100 else (sent * 100 / size).coerceIn(0, 100).toInt()

fun String.sentence() = replaceFirstChar(Char::uppercase)

/** The message of ours is for programmers */
fun Throwable.reason() = (this as? MeshException.Failed)?.reason ?: message ?: toString()
