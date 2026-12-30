package lt.meshy.app

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** One thing to send. Opening it can take long, when the other app has to download it first. */
class Outgoing(val name: String, val open: () -> ParcelFileDescriptor)

fun nameOf(resolver: ContentResolver, file: Uri): String? =
    resolver.query(file, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
        if (it.moveToFirst()) it.getString(0) else null
    }

/** The files of an [Intent.ACTION_SEND] or [Intent.ACTION_SEND_MULTIPLE] */
@Suppress("DEPRECATION") // the replacements need Android 13
fun sharedFiles(intent: Intent): List<Uri> {
    val files = if (intent.action == Intent.ACTION_SEND_MULTIPLE) {
        intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
    } else {
        listOfNotNull(intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
    }
    // A path could be one of our own files, such as the key of this phone
    return files.filterNotNull().filter { it.scheme == ContentResolver.SCHEME_CONTENT }
}

/** A link, for example */
fun sharedText(intent: Intent): String? =
    intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.takeIf { it.isNotBlank() }

fun textFileName(now: Date): String =
    "Text ${SimpleDateFormat("yyyy-MM-dd HH.mm.ss", Locale.ROOT).format(now)}.txt"

/** Everything in it. Asks other apps, so not on the main thread. */
fun outgoing(context: Context, intent: Intent): List<Outgoing> {
    val files = sharedFiles(intent)
    val text = sharedText(intent)
    if (files.isEmpty() && text != null) {
        return listOf(Outgoing(textFileName(Date())) {
            temporary(context) { it.writeText(text) }
        })
    }
    return files.map { file -> Outgoing(nameToSend(context, file)) { open(context, file) } }
}

private fun nameToSend(context: Context, file: Uri): String {
    val resolver = context.contentResolver
    // Other apps can do anything here
    val given = runCatching { nameOf(resolver, file) }.getOrNull()
    val name = given ?: file.lastPathSegment?.substringAfterLast('/') ?: "file"
    if ('.' in name) return name
    val type = runCatching { resolver.getType(file) }.getOrNull()
    val ending = MimeTypeMap.getSingleton().getExtensionFromMimeType(type)
    return if (ending == null) name else "$name.$ending"
}

private fun open(context: Context, file: Uri): ParcelFileDescriptor {
    val opened = context.contentResolver.openFileDescriptor(file, "r")
        ?: error("the other app doesn't hand it over")
    // Some apps have a stream and not a file. Going on after an interruption needs a file.
    if (opened.statSize >= 0) return opened
    return ParcelFileDescriptor.AutoCloseInputStream(opened).use { stream ->
        temporary(context) { copy -> copy.outputStream().use { stream.copyTo(it) } }
    }
}

/** A file without a name, which is gone once it's closed */
private fun temporary(context: Context, fill: (File) -> Unit): ParcelFileDescriptor {
    val file = File.createTempFile("send", null, context.cacheDir)
    try {
        fill(file)
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    } finally {
        file.delete()
    }
}
