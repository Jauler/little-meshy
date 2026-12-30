package lt.meshy.app

import android.annotation.TargetApi
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.PowerManager
import android.os.StatFs
import android.provider.MediaStore
import android.provider.MediaStore.MediaColumns
import android.webkit.MimeTypeMap
import java.util.concurrent.ConcurrentHashMap
import uniffi.meshy_android.Downloads
import uniffi.meshy_android.MeshException

/** Files from other devices. Before Android 10, this would need a permission for all files. */
@TargetApi(Build.VERSION_CODES.Q)
class PhoneDownloads(private val context: Context) : Downloads {
    private val resolver = context.contentResolver
    private val folder = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
    private val unfinished = ConcurrentHashMap<String, Uri>()

    /** The last one that arrived, to open it from the notification */
    @Volatile
    private var last: Uri? = null

    private val awake = context.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "meshy:receiving")
        .apply { setReferenceCounted(false) }

    override fun clean() = explained {
        @Suppress("DEPRECATION") // the replacement needs Android 11
        val all = MediaStore.setIncludePending(folder)
        // Without a permission, we only see our own files anyway
        val ours = "${MediaColumns.IS_PENDING} = 1 AND ${MediaColumns.OWNER_PACKAGE_NAME} = ?"
        val found = resolver.query(
            all, arrayOf(MediaColumns._ID), ours, arrayOf(context.packageName), null,
        )
        found?.use {
            while (it.moveToNext()) {
                resolver.delete(ContentUris.withAppendedId(folder, it.getLong(0)), null, null)
            }
        }
        unfinished.clear()
    }

    override fun free(): ULong = explained {
        StatFs(context.filesDir.path).availableBytes.toULong()
    }

    override fun create(id: String, name: String): Int = explained {
        val values = ContentValues().apply {
            put(MediaColumns.DISPLAY_NAME, name)
            put(MediaColumns.MIME_TYPE, typeOf(name))
            put(MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
            // Others don't see it until this is gone
            put(MediaColumns.IS_PENDING, 1)
        }
        val file = resolver.insert(folder, values) ?: error("Android didn't create the file")
        unfinished[id] = file
        val opened = resolver.openFileDescriptor(file, "rw") ?: error("Android didn't open the file")
        opened.detachFd()
    }

    override fun keep(id: String): String = explained {
        val file = unfinished[id] ?: error("the file is gone")
        val values = ContentValues().apply { put(MediaColumns.IS_PENDING, 0) }
        if (resolver.update(file, values, null, null) != 1) error("the file was deleted")
        unfinished.remove(id)
        last = file
        nameOf(resolver, file) ?: error("the file has no name")
    }

    override fun remove(id: String) = explained {
        unfinished.remove(id)?.let { resolver.delete(it, null, null) }
        Unit
    }

    override fun tell(from: String, names: List<String>) = explained {
        Notifications(context).received(from, names, last.takeIf { names.size == 1 })
    }

    override fun stayAwake(on: Boolean) = explained {
        if (on) awake.acquire(LONGEST_MS) else if (awake.isHeld) awake.release()
    }

    private fun typeOf(name: String): String {
        val ending = name.substringAfterLast('.', "").lowercase()
        // Android would add another ending if it didn't fit the type
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ending) ?: UNKNOWN_TYPE
    }

    /** Rust only understands our own exceptions. */
    private fun <R> explained(action: () -> R): R = try {
        action()
    } catch (e: Exception) {
        throw MeshException.Failed(e.message ?: e.toString())
    }

    private companion object {
        const val UNKNOWN_TYPE = "application/octet-stream"

        /** In case that something goes wrong. Larger files go on when the phone is awake. */
        const val LONGEST_MS = 3 * 60 * 60 * 1000L
    }
}
