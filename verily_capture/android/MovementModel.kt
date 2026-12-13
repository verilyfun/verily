package dev.verily.capture

import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.URL
import java.nio.ByteBuffer
import java.security.MessageDigest
import javax.net.ssl.HttpsURLConnection

/** Mirrors mediapipe 27938b5 src/models.rs. Only verified bytes reach the native decoder. */
internal class MovementModel(
    private val path: String,
    private val length: Int,
    private val sha256: String,
) {
    companion object {
        val pose =
            MovementModel(
                "pose_landmarker/pose_landmarker_lite/float16/1/pose_landmarker_lite.task",
                5_777_746,
                "59929e1d1ee95287735ddd833b19cf4ac46d29bc7afddbbf6753c459690d574a",
            )
        val ball =
            MovementModel(
                "object_detector/efficientdet_lite0/int8/1/efficientdet_lite0.tflite",
                4_602_795,
                "0720bf247bd76e6594ea28fa9c6f7c5242be774818997dbbeffc4da460c723bb",
            )
    }

    fun load(
        cache: File,
        active: () -> Boolean,
    ): ByteBuffer {
        val file = File(cache, sha256)
        val bytes =
            if (file.isFile) {
                try {
                    file.inputStream().use { verified(it, active) }
                } catch (error: IOException) {
                    if (active()) file.delete()
                    throw error
                }
            } else {
                val bytes = download(active)
                val temp = File.createTempFile("movement", ".tmp", cache)
                try {
                    temp.writeBytes(bytes)
                    if (!temp.renameTo(file)) throw IOException("Could not cache model")
                } finally {
                    temp.delete()
                }
                bytes
            }
        return ByteBuffer.allocateDirect(length).apply {
            put(bytes)
            rewind()
        }
    }

    private fun download(active: () -> Boolean): ByteArray {
        if (!active()) throw IOException("Recording ended")
        val connection = URL("https://storage.googleapis.com/mediapipe-models/$path").openConnection() as HttpsURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.connectTimeout = 5_000
            connection.readTimeout = 10_000
            connection.setRequestProperty("User-Agent", "Verily")
            if (connection.responseCode != 200) throw IOException("Model unavailable")
            return connection.inputStream.use { verified(it, active) }
        } finally {
            connection.disconnect()
        }
    }

    internal fun verified(
        input: InputStream,
        active: () -> Boolean,
    ): ByteArray {
        val bytes = ByteArray(length)
        var offset = 0
        while (offset < length && active()) {
            val count = input.read(bytes, offset, minOf(64 * 1024, length - offset))
            if (count <= 0) break
            offset += count
        }
        if (offset != length || !active() || input.read() != -1) throw IOException("Unexpected model size")
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
        if (digest != sha256) throw IOException("Invalid model digest")
        return bytes
    }
}
