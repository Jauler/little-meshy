package lt.meshy.app

import java.io.File
import uniffi.meshy_android.Member
import uniffi.meshy_android.checkNetwork
import uniffi.meshy_android.generateKey

/** The files in the app's private storage. */
class Store(private val folder: File) {
    private val networkFile get() = File(folder, "network.toml")

    val network: String? get() = networkFile.takeIf { it.exists() }?.readText()

    /** Created when first needed. It never leaves the device. */
    @get:Synchronized
    val key: String by lazy {
        val file = File(folder, "key")
        if (file.exists()) file.readText() else generateKey().also { replace(file, it) }
    }

    /** Keeps the network file if it's valid and lists this device. Throws otherwise. */
    fun import(text: String): Member {
        val member = checkNetwork(text, key)
        replace(networkFile, text)
        return member
    }

    /** Never leaves half a file, even if the app dies in between. */
    private fun replace(file: File, text: String) {
        val new = File(folder, file.name + ".new")
        new.writeText(text)
        check(new.renameTo(file)) { "can't write ${file.name}" }
    }
}
