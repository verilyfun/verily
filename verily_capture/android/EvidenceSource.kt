package dev.verily.capture

import dev.leptoskit.bridge.PluginException
import dev.leptoskit.bridge.utf8
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileDescriptor
import java.io.IOException
import java.io.RandomAccessFile
import java.net.HttpURLConnection
import java.net.URI
import java.net.URISyntaxException
import java.net.URL
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.time.LocalDateTime
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.time.format.DateTimeParseException
import java.time.format.ResolverStyle
import kotlin.coroutines.resume

internal class StoredCapture(
    val file: File,
    val sha256Hex: String,
    val mimeType: String,
)

internal enum class EvidenceKind(
    vararg val types: String,
) {
    PHOTO("image/jpeg", "image/png", "image/heic", "image/webp"),
    VIDEO("video/mp4", "video/quicktime", "video/webm"),
    AUDIO("audio/mp4", "audio/m4a", "audio/aac", "audio/wav", "audio/ogg", "audio/webm"),
}

internal sealed class EvidenceSource(
    val kind: EvidenceKind,
    val expiresAt: Long,
) {
    class Capture(
        val stored: StoredCapture,
    ) : EvidenceSource(EvidenceKind.entries.firstOrNull { stored.mimeType in it.types } ?: invalid(), Long.MAX_VALUE)

    class Review(
        val url: URL,
        kind: EvidenceKind,
        expiresAt: Long,
    ) : EvidenceSource(kind, expiresAt)
}

private fun invalid(): Nothing = throw PluginException(PluginException.INVALID_ARGUMENT)

private fun ByteBuffer.stringBefore(trailer: Int): String {
    order(ByteOrder.LITTLE_ENDIAN)
    if (remaining() < 4 + trailer) invalid()
    val size = int
    if (size !in 1..8192 || size != remaining() - trailer) invalid()
    val value = slice().apply { limit(size) }.utf8()
    position(position() + size)
    return value
}

internal fun previewSource(
    payload: ByteBuffer,
    files: Map<String, StoredCapture>,
): EvidenceSource.Capture = EvidenceSource.Capture(files[payload.stringBefore(0)] ?: invalid())

private val b2Host = Regex("""s3\.([a-z0-9-]+)\.backblazeb2\.com""")

/** `<bucket>/action-evidence/<account>/<attempt>/<proof>/<recording>.<ext>`, as `verily_verification::evidence` names it. */
private val objectPath = Regex("""/[A-Za-z0-9_-]+/action-evidence/(?:[A-Za-z0-9_-]+/){3}[A-Za-z0-9_-]+\.[a-z0-9]+""")
private val amzDate = DateTimeFormatter.ofPattern("uuuuMMdd'T'HHmmss'Z'").withResolverStyle(ResolverStyle.STRICT)

internal fun reviewSource(
    payload: ByteBuffer,
    debug: Boolean,
    now: Long = System.currentTimeMillis(),
): EvidenceSource.Review {
    val address = payload.stringBefore(12)
    val kind = EvidenceKind.entries.getOrNull(payload.int) ?: invalid()
    val expiresAt = payload.long
    if (expiresAt <= now) invalid()
    val uri =
        try {
            URI(address)
        } catch (_: URISyntaxException) {
            invalid()
        }
    if (uri.rawUserInfo != null || uri.rawFragment != null || uri.host == null) invalid()
    val query = mutableMapOf<String, String>()
    for (pair in uri.rawQuery?.split('&') ?: invalid()) {
        val value = pair.substringAfter('=', "")
        if (value.isEmpty() || query.put(pair.substringBefore('='), value) != null) invalid()
    }
    val version = query["versionId"] ?: invalid()
    if (!version.matches(Regex("[A-Za-z0-9_.~-]{1,128}")) || version == "null") invalid()

    val deadline =
        if (debug && uri.rawAuthority in setOf("127.0.0.1:8184", "localhost:8184", "[::1]:8184")) {
            if (uri.scheme !in setOf("http", "https") || expiresAt > now + 300_000L ||
                query.size != 3 || query["expires"] != expiresAt.toString() ||
                query["signature"]?.matches(Regex("[A-Za-z0-9_-]{43}")) != true
            ) {
                invalid()
            }
            if (!uri.rawPath.startsWith("/_verily/local-evidence/") ||
                !objectPath.matches(uri.rawPath.removePrefix("/_verily"))
            ) {
                invalid()
            }
            expiresAt
        } else {
            // Match the backend's path-style B2 SigV4 GET. B2 verifies the signature.
            val region = b2Host.matchEntire(uri.rawAuthority)?.groupValues?.get(1) ?: invalid()
            if (uri.scheme != "https" || !objectPath.matches(uri.rawPath) || query.size != 7) invalid()
            val date = query["X-Amz-Date"] ?: invalid()
            val issued =
                try {
                    LocalDateTime.parse(date, amzDate).toInstant(ZoneOffset.UTC).toEpochMilli()
                } catch (_: DateTimeParseException) {
                    invalid()
                }
            val seconds = query["X-Amz-Expires"]?.toIntOrNull() ?: invalid()
            val scope = "%2F${date.take(8)}%2F$region%2Fs3%2Faws4_request"
            if (seconds !in 1..300 || issued > now ||
                query["X-Amz-Algorithm"] != "AWS4-HMAC-SHA256" ||
                query["X-Amz-SignedHeaders"] != "host" ||
                query["X-Amz-Credential"]?.matches(Regex("[a-zA-Z0-9]+$scope")) != true ||
                query["X-Amz-Signature"]?.matches(Regex("[0-9a-f]{64}")) != true
            ) {
                invalid()
            }
            minOf(expiresAt, issued + seconds * 1000L)
        }
    if (deadline <= now) invalid()
    return EvidenceSource.Review(uri.toURL(), kind, deadline)
}

/** The largest file the server accepts: `MAX_BYTES` in `verily_verification::evidence`. */
internal const val MAX_BYTES = 150L * 1024 * 1024

/** A capture is read-only. Unlink a review file before writing any private bytes, even on process death. */
internal suspend fun EvidenceSource.withDescriptor(
    directory: File,
    consume: suspend (FileDescriptor) -> Unit,
) = withContext(Dispatchers.IO) {
    when (this@withDescriptor) {
        is EvidenceSource.Capture -> {
            RandomAccessFile(stored.file, "r").use { consume(it.fd) }
        }

        is EvidenceSource.Review -> {
            val file = File.createTempFile("review", null, directory)
            try {
                RandomAccessFile(file, "rw").use {
                    if (!file.delete()) throw IOException()
                    download(url.openConnection() as HttpURLConnection, it)
                    it.seek(0)
                    consume(it.fd)
                }
            } finally {
                file.delete()
            }
        }
    }
}

internal suspend fun EvidenceSource.Review.download(
    connection: HttpURLConnection,
    output: RandomAccessFile,
    maxBytes: Long = MAX_BYTES,
) = suspendCancellableCoroutine<Unit> { continuation ->
    continuation.invokeOnCancellation { connection.disconnect() }
    try {
        connection.apply {
            instanceFollowRedirects = false
            useCaches = false
            connectTimeout = 10_000
            readTimeout = 15_000
            setRequestProperty("User-Agent", "Verily")
            setRequestProperty("Cache-Control", "no-store")
            setRequestProperty("Accept-Encoding", "identity")
        }

        fun checkActive() {
            continuation.context.ensureActive()
            if (System.currentTimeMillis() >= expiresAt) throw IOException()
        }
        checkActive()
        if (connection.responseCode != 200 || connection.contentType?.substringBefore(';') !in kind.types) throw IOException()
        val version = connection.getHeaderField("x-amz-version-id") ?: connection.getHeaderField("x-bz-file-id")
        if (version != null && "versionId=$version" !in url.query.split('&')) throw IOException()
        val expected = connection.contentLengthLong
        if (expected > maxBytes) throw PluginException(PluginException.TOO_LARGE)
        connection.inputStream.use { stream ->
            val buffer = ByteArray(32 * 1024)
            var total = 0L
            while (true) {
                checkActive()
                val count = stream.read(buffer)
                checkActive()
                if (count < 0) break
                total += count
                if (total > maxBytes) throw PluginException(PluginException.TOO_LARGE)
                output.write(buffer, 0, count)
            }
            if (total == 0L || (expected >= 0 && expected != total)) throw IOException()
        }
        continuation.resume(Unit)
    } catch (error: IOException) {
        // Disconnecting a blocked socket can surface as either EOF or an I/O exception.
        continuation.context.ensureActive()
        throw error
    } finally {
        connection.disconnect()
    }
}
