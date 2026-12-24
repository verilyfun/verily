package dev.verily.capture

import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayInputStream
import java.io.FileInputStream
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLStreamHandler
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.time.Instant
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class EvidenceViewerTest {
    @get:Rule val directory = TemporaryFolder()

    private val now = Instant.parse("2026-12-12T12:00:00Z").toEpochMilli()
    private val path = "action-evidence/account/attempt/requirement/123-456.jpg?versionId=v1-abc"
    private val signed =
        "https://s3.us-west-004.backblazeb2.com/verily-private/$path" +
            "&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=key%2F20261212%2Fus-west-004%2Fs3%2Faws4_request" +
            "&X-Amz-Date=20261212T120000Z&X-Amz-Expires=300&X-Amz-SignedHeaders=host&X-Amz-Signature=${"a".repeat(64)}"

    private fun wire(
        value: String,
        kind: Int? = null,
        expires: Long = now + 12_345,
    ): ByteBuffer {
        val bytes = value.toByteArray()
        return ByteBuffer
            .allocate(4 + bytes.size + if (kind == null) 0 else 12)
            .apply {
                order(ByteOrder.LITTLE_ENDIAN)
                putInt(bytes.size)
                put(bytes)
                if (kind != null) {
                    putInt(kind)
                    putLong(expires)
                }
                flip()
            }.asReadOnlyBuffer()
    }

    private fun invalid(block: () -> Unit) {
        val failure = assertThrows(PluginException::class.java) { block() }
        assertEquals(PluginException.INVALID_ARGUMENT, failure.code)
        assertFalse(failure.toString().contains("versionId"))
    }

    @Test
    fun previewUsesOnlyAnExistingHandleAndDoesNotModifyTheCapture() {
        val file = directory.newFile().apply { writeText("original") }
        val stored = StoredCapture(file, "digest", "audio/mp4")
        val files = mutableMapOf("handle" to stored)
        val preview = previewSource(wire("handle"), files)
        assertSame(stored, preview.stored)
        assertEquals(EvidenceKind.AUDIO, preview.kind)
        runBlocking {
            preview.withDescriptor(directory.root) { assertTrue(it.valid()) }
        }
        assertEquals("original", file.readText())
        invalid { previewSource(wire(file.absolutePath), files) }
        invalid { previewSource(wire("handle", 0), files) }
        files.clear()
        invalid { previewSource(wire("handle"), files) }
    }

    @Test
    fun rejectsMalformedFramingUtf8AndUnknownKinds() {
        for (payload in listOf(byteArrayOf(), byteArrayOf(-1, -1, -1, 127), byteArrayOf(1, 0, 0, 0, -1))) {
            invalid { previewSource(ByteBuffer.wrap(payload), mapOf("�" to StoredCapture(directory.root, "", "image/jpeg"))) }
        }
        invalid { reviewSource(wire(signed), false, now) }
        invalid { reviewSource(ByteBuffer.wrap(wire(signed, 1).let { ByteArray(it.remaining()).also(it::get) } + 0), false, now) }
        for (kind in listOf(-1, 3, Int.MAX_VALUE)) invalid { reviewSource(wire(signed, kind), false, now) }
    }

    @Test
    fun pinsB2VersionAndUsesEarlierOfWireAndSignatureExpiry() {
        for ((index, kind) in EvidenceKind.entries.withIndex()) {
            val review = reviewSource(wire(signed, index), false, now)
            assertEquals(kind, review.kind)
            assertEquals(now + 12_345, review.expiresAt)
            assertEquals(signed, review.url.toExternalForm())
        }
        assertEquals(now + 300_000, reviewSource(wire(signed, 0, Long.MAX_VALUE), false, now).expiresAt)
        invalid { reviewSource(wire(signed, 0, now), false, now) }
        invalid { reviewSource(wire(signed, 0, -1), false, now) }
        invalid { reviewSource(wire(signed, 0, Long.MAX_VALUE), false, now + 300_000) }
    }

    @Test
    fun rejectsOtherOriginsUnsignedAmbiguousAndUnpinnedLinks() {
        for (address in listOf(
            signed.replace("https", "http"),
            signed.replace("https", "file"),
            signed.replace(".com/", ".com.evil.test/"),
            signed.replace(".com/", ".com:8080/"),
            signed.replace("https://", "https://user@"),
            signed.replace("attempt", "%2E%2E"),
            signed.replace("action-evidence", "other"),
            signed.replace("action-evidence", "evidence"),
            signed.replace("account/", ""),
            signed.replace("versionId", "unversioned"),
            signed.replace("v1-abc", ""),
            signed.replace("v1-abc", "null"),
            signed.replace("X-Amz-Date=20261212", "X-Amz-Date=20261312"),
            signed.substringBefore("&X-Amz-Signature"),
            signed.dropLast(1),
            "$signed&versionId=other",
            "$signed#fragment",
        )) {
            invalid { reviewSource(wire(address, 0), true, now) }
        }
    }

    @Test
    fun localEvidenceRequiresDebugLoopbackVersionMatchingExpiryAndSignature() {
        val unsigned = "http://127.0.0.1:8184/_verily/local-evidence/$path"
        val expiring = "$unsigned&expires=${now + 12_345}"
        val local = "$expiring&signature=-_${"a".repeat(41)}"
        assertEquals(EvidenceKind.PHOTO, reviewSource(wire(local, 0), true, now).kind)
        invalid { reviewSource(wire(local, 0), false, now) }
        invalid { reviewSource(wire(unsigned, 0), true, now) }
        invalid { reviewSource(wire(expiring, 0), true, now) }
        invalid { reviewSource(wire(local, 0, now + 12_346), true, now) }
        invalid { reviewSource(wire(local.dropLast(1), 0), true, now) }
        invalid { reviewSource(wire(local.dropLast(1) + "=", 0), true, now) }
        invalid { reviewSource(wire("$local&expires=${now + 12_345}", 0), true, now) }
        invalid { reviewSource(wire(local.substringBefore('?'), 0), true, now) }
        invalid { reviewSource(wire(local.replace("127.0.0.1", "10.0.2.2"), 0), true, now) }
        invalid { reviewSource(wire(local.replace("local-evidence", "elsewhere"), 0), true, now) }
    }

    @Test
    fun onlyPresentationBeforeDismissalCreditsAView() =
        runBlocking {
            val closed = ViewingResult(Long.MAX_VALUE, EvidenceKind.PHOTO)
            closed.dismiss()
            closed.drawn()
            assertArrayEquals(byteArrayOf(0), closed.await())
            val seen = ViewingResult(Long.MAX_VALUE, EvidenceKind.PHOTO)
            seen.drawn()
            seen.dismiss()
            seen.fail()
            assertArrayEquals(byteArrayOf(1), seen.await())
        }

    @Test
    fun playbackRequiresProgressAndVideoRequiresARenderedFrame() =
        runBlocking {
            for (kind in listOf(EvidenceKind.AUDIO, EvidenceKind.VIDEO)) {
                val session = ViewingResult(Long.MAX_VALUE, kind)
                session.drawn()
                session.playback(playing = true, positionMs = 0, renderedFrame = true)
                session.playback(playing = false, positionMs = 200, renderedFrame = true)
                assertFalse(session.viewed)
                session.playback(playing = true, positionMs = 200, renderedFrame = false)
                assertEquals(kind == EvidenceKind.AUDIO, session.viewed)
                session.playback(playing = true, positionMs = 200, renderedFrame = true)
                session.dismiss()
                assertArrayEquals(byteArrayOf(1), session.await())
            }
        }

    @Test
    fun expirationCancellationAndPlaybackErrorsNeverCreditAView() {
        val expired = ViewingResult(0, EvidenceKind.PHOTO)
        expired.drawn()
        expired.dismiss()
        assertThrows(PluginException::class.java) { runBlocking { expired.await() } }
        for (code in listOf(PluginException.CANCELLED, PluginException.NATIVE)) {
            val session = ViewingResult(Long.MAX_VALUE, EvidenceKind.PHOTO)
            session.drawn()
            session.fail(code)
            session.dismiss()
            assertEquals(code, assertThrows(PluginException::class.java) { runBlocking { session.await() } }.code)
        }
    }

    private class Response(
        val status: Int = 200,
        val type: String = "image/jpeg",
        val length: Long = -1,
        val version: String? = null,
        val body: InputStream = ByteArrayInputStream(byteArrayOf(1, 2, 3)),
    ) : HttpURLConnection(URL("https://example.invalid")) {
        val disconnected = CountDownLatch(1)

        override fun connect() = Unit

        override fun disconnect() = disconnected.countDown()

        override fun usingProxy() = false

        override fun getResponseCode() = status

        override fun getContentLengthLong() = length

        override fun getContentType() = type

        override fun getHeaderField(name: String) = if (name == "x-amz-version-id") version else null

        override fun getInputStream() = body
    }

    private fun remote(response: Response): EvidenceSource.Review {
        val handler =
            object : URLStreamHandler() {
                override fun openConnection(url: URL) = response
            }
        return EvidenceSource.Review(URL(null, signed, handler), EvidenceKind.PHOTO, Long.MAX_VALUE)
    }

    @Test
    fun successfulDownloadHasNoDirectoryEntryAndNeverFollowsRedirectsOrCaches() =
        runBlocking {
            val response = Response(length = 3, version = "v1-abc")
            remote(response).withDescriptor(directory.root) {
                assertTrue(directory.root.listFiles()!!.isEmpty())
                assertArrayEquals(byteArrayOf(1, 2, 3), FileInputStream(it).readBytes())
            }
            assertFalse(response.instanceFollowRedirects)
            assertFalse(response.useCaches)
            assertEquals("no-store", response.getRequestProperty("Cache-Control"))
            assertTrue(response.readTimeout > 0 && response.connectTimeout > 0)
            assertEquals(0L, response.disconnected.count)
            assertTrue(directory.root.listFiles()!!.isEmpty())
        }

    @Test
    fun rejectsRedirectsWrongKindEmptyAndTruncatedBodiesAndCleansUp() {
        for (response in listOf(
            Response(302),
            Response(206),
            Response(type = "audio/mp4"),
            Response(version = "other"),
            Response(length = 4),
            Response(body = ByteArrayInputStream(byteArrayOf())),
        )) {
            assertThrows(IOException::class.java) {
                runBlocking { remote(response).withDescriptor(directory.root) { error("unexpected display") } }
            }
            assertTrue(directory.root.listFiles()!!.isEmpty())
            assertEquals(0L, response.disconnected.count)
        }
    }

    @Test
    fun boundsBothDeclaredAndStreamedBytes() {
        for (response in listOf(Response(length = 3), Response())) {
            RandomAccessFile(directory.newFile(), "rw").use {
                val failure =
                    assertThrows(PluginException::class.java) {
                        runBlocking { remote(response).download(response, it, maxBytes = 2) }
                    }
                assertEquals(PluginException.TOO_LARGE, failure.code)
                assertTrue(it.length() <= 2)
            }
        }
    }

    @Test
    fun cancellingInFlightReadDisconnectsWithoutDisplayingPartialBytes() =
        runBlocking {
            val reading = CountDownLatch(1)
            lateinit var response: Response
            response =
                Response(
                    body =
                        object : InputStream() {
                            override fun read(): Int {
                                reading.countDown()
                                check(response.disconnected.await(3, TimeUnit.SECONDS))
                                return -1
                            }
                        },
                )
            val job =
                launch(Dispatchers.IO) {
                    remote(response).withDescriptor(directory.root) { error("unexpected display") }
                }
            assertTrue(reading.await(3, TimeUnit.SECONDS))
            job.cancelAndJoin()
            assertTrue(job.isCancelled)
            assertTrue(directory.root.listFiles()!!.isEmpty())
        }
}
