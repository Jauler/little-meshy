package lt.meshy.app

import android.app.DownloadManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import java.util.concurrent.atomic.AtomicInteger

/** Mostly about files. Without the permission for notifications, Android drops them. */
class Notifications(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        val received = NotificationChannel(
            RECEIVED, "Received files", NotificationManager.IMPORTANCE_DEFAULT,
        )
        val sending = NotificationChannel(
            SENDING, "Sending files", NotificationManager.IMPORTANCE_LOW,
        )
        val starting = NotificationChannel(
            STARTING, "Starting with the phone", NotificationManager.IMPORTANCE_LOW,
        )
        manager.createNotificationChannels(listOf(received, sending, starting))
    }

    /** `file` opens when there is only one, and otherwise the list of downloads. */
    fun received(from: String, names: List<String>, file: Uri?) {
        val id = next.getAndIncrement()
        val title = if (names.size == 1) "A file from $from" else "${names.size} files from $from"
        val open = if (file != null) {
            Intent(Intent.ACTION_VIEW)
                .setDataAndType(file, context.contentResolver.getType(file))
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        } else {
            Intent(DownloadManager.ACTION_VIEW_DOWNLOADS)
        }
        val tap = PendingIntent.getActivity(
            context, id, open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE,
        )
        val text = names.joinToString(", ")
        manager.notify(
            id,
            Notification.Builder(context, RECEIVED)
                .setSmallIcon(R.drawable.ic_received)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(Notification.BigTextStyle().bigText(text))
                .setContentIntent(tap)
                .setAutoCancel(true)
                .build(),
        )
    }

    /** Newer versions of Android only show it if it takes long. */
    fun starting(): Notification = Notification.Builder(context, STARTING)
        .setSmallIcon(R.drawable.ic_tile)
        .setContentTitle("Starting")
        .setOngoing(true)
        .build()

    /** `stop` ends it. Without a percentage, it isn't known how long it takes. */
    fun sending(title: String, text: String, percent: Int?, stop: PendingIntent?): Notification {
        val builder = Notification.Builder(context, SENDING)
            .setSmallIcon(R.drawable.ic_send)
            .setContentTitle(title)
            .setContentText(text)
            .setProgress(100, percent ?: 0, percent == null)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
        if (stop != null) builder.addAction(Notification.Action.Builder(null, "Cancel", stop).build())
        return builder.build()
    }

    fun update(notification: Notification) = manager.notify(SENDING_ID, notification)

    /** What became of it. Stays until the person has seen it. */
    fun sent(title: String, text: String) = manager.notify(
        next.getAndIncrement(),
        Notification.Builder(context, SENDING)
            .setSmallIcon(R.drawable.ic_send)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setAutoCancel(true)
            .build(),
    )

    companion object {
        const val SENDING_ID = 1
        const val STARTING_ID = 2
        private const val RECEIVED = "received"
        private const val SENDING = "sending"
        private const val STARTING = "starting"

        /** New ones after a restart may replace the old ones, which doesn't hurt. */
        private val next = AtomicInteger(STARTING_ID + 1)
    }
}
