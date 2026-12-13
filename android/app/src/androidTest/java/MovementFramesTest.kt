package dev.verily.capture

import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException
import java.nio.file.Files

class MovementFramesTest {
    private val empty = ByteArray(0)
    private val frames = MovementFrames()

    @Test
    fun latestFrameIsRawJsonConsumedOnlyOnceAndEmptyPollSuspends() =
        runBlocking {
            frames.publish(movementJson(41, 320, 640, emptyList(), null))
            frames.publish(movementJson(42, 320, 640, emptyList(), null))
            assertEquals(
                """{"timestampMs":42,"width":320,"height":640,"pose":[],"ball":null}""",
                pollMovement(empty, frames).decodeToString(),
            )
            assertNull(frames.take())
            val waiting = async(start = CoroutineStart.UNDISPATCHED) { pollMovement(empty, frames) }
            assertFalse(waiting.isCompleted)
            assertArrayEquals(empty, waiting.await())
        }

    @Test
    fun unavailableOrClosedSessionNeverLeaksAnOldFrame() {
        val invalid = assertThrows(PluginException::class.java) { runBlocking { pollMovement(byteArrayOf(0), frames) } }
        assertEquals(PluginException.INVALID_ARGUMENT, invalid.code)
        val missing = assertThrows(PluginException::class.java) { runBlocking { pollMovement(empty, null) } }
        assertEquals(PluginException.UNAVAILABLE, missing.code)
        frames.publish(byteArrayOf(1))
        frames.disable()
        frames.publish(byteArrayOf(2))
        val closed = assertThrows(PluginException::class.java) { runBlocking { pollMovement(empty, frames) } }
        assertEquals(PluginException.UNAVAILABLE, closed.code)
    }

    @Test
    fun closingDuringPollRejectsLateFrames() =
        runBlocking {
            val waiting =
                async(start = CoroutineStart.UNDISPATCHED) {
                    try {
                        pollMovement(empty, frames)
                        error("Unexpected frame from closed recording")
                    } catch (error: PluginException) {
                        error.code
                    }
                }
            frames.disable()
            frames.publish(byteArrayOf(1))
            assertEquals(PluginException.UNAVAILABLE, waiting.await())
        }

    @Test
    fun ballRadiusUsesUprightWidthAndPosePreservesSignedDepth() {
        val joints = List(33) { Joint(0.25f, 0.5f, -0.125f, 1f) }
        val ball = BallBox(100f, 600f, 80f, 100f)
        val json = movementJson(999, 400, 800, joints, ball).decodeToString()
        val pose = List(33) { "[0.25,0.5,-0.125,1.0]" }.joinToString(",")
        assertEquals("""{"timestampMs":999,"width":400,"height":800,"pose":[$pose],"ball":[0.25,0.75,0.125]}""", json)
        assertThrows(IllegalArgumentException::class.java) { movementJson(1, 400, 800, joints.drop(1), null) }
        assertThrows(IllegalArgumentException::class.java) { movementJson(1, 400, 800, joints, ball.copy(width = Float.NaN)) }
        assertThrows(IllegalArgumentException::class.java) {
            movementJson(1, 400, 800, List(33) { joints.first().copy(z = Float.NaN) }, null)
        }
    }

    @Test
    fun pinRejectsTruncationTrailingBytesCorruptionAndCancellation() {
        val model = MovementModel("test", 3, ABC_SHA256)
        val abc = "abc".encodeToByteArray()
        assertArrayEquals(abc, model.verified(abc.inputStream()) { true })
        for (invalid in listOf("ab", "abcd", "abd")) {
            assertThrows(IOException::class.java) { model.verified(invalid.byteInputStream()) { true } }
        }
        assertThrows(IOException::class.java) { model.verified(abc.inputStream()) { false } }
    }

    @Test
    fun cacheIsVerifiedOnEveryLoadAndCorruptEntryIsDiscarded() {
        val model = MovementModel("test", 3, ABC_SHA256)
        val cache = Files.createTempDirectory("movement").toFile()
        try {
            val entry = cache.resolve(ABC_SHA256)
            entry.writeText("abc")
            val buffer = model.load(cache) { true }
            assertTrue(buffer.isDirect)
            assertEquals("abc", ByteArray(3).also { buffer.get(it) }.decodeToString())
            entry.writeText("xyz")
            assertThrows(IOException::class.java) { model.load(cache) { true } }
            assertFalse(entry.exists())
        } finally {
            cache.deleteRecursively()
        }
    }

    private companion object {
        const val ABC_SHA256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    }
}
