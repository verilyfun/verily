package dev.verily.capture

import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class CameraSessionsTest {
    private val camera = CameraSessions()
    private var releases = 0

    private fun open() = camera.open<String>(bind = {}, release = { releases++ })

    @Test
    fun encoderFailureBeforeStartAndLocalTimeoutReturnBridgeErrors() {
        val session = camera.open<Unit>(bind = {}, release = { releases++ })
        val events = RecordingEvents(session.result)
        val timeout = assertThrows(PluginException::class.java) { runBlocking { events.started.awaitRecordingEvent(0) } }
        assertEquals(PluginException.NATIVE, timeout.code)
        events.finalized.completeExceptionally(PluginException(PluginException.NATIVE))
        val failure = assertThrows(PluginException::class.java) { runBlocking { events.started.awaitRecordingEvent() } }
        assertEquals(PluginException.NATIVE, failure.code)
        assertFalse(events.started.complete(Unit))
        session.close()
        assertEquals(1, releases)
    }

    @Test
    fun durationFinishReleasesCameraButKeepsResultUntilStop() =
        runBlocking {
            val session = camera.open<Unit>(bind = {}, release = { releases++ })
            val events = RecordingEvents(session.result)
            events.started.complete(Unit)
            events.started.awaitRecordingEvent()
            events.finalized.complete(Unit)
            session.close()
            assertFalse(camera.isActive)
            session.result.awaitRecordingEvent()
            assertEquals(1, releases)
        }

    @Test
    fun failedBindReleasesPartialWorkAndAllowsRetry() {
        val failure = IllegalArgumentException()
        assertSame(
            failure,
            assertThrows(IllegalArgumentException::class.java) {
                camera.open<Unit>(bind = { throw failure }, release = { releases++ })
            },
        )
        assertEquals(1, releases)
        open().close()
        assertEquals(2, releases)
    }

    @Test
    fun cancellationReleasesCameraAndRejectsLateFrames() =
        runBlocking {
            val session = open()
            val capture = launch(start = CoroutineStart.UNDISPATCHED) { session.use { it.result.await() } }
            capture.cancelAndJoin()
            assertEquals(1, releases)
            assertFalse(session.result.complete("late"))
        }

    @Test
    fun terminalErrorReachesTheCallerAndReleasesTheBinding() {
        val failure = PluginException(PluginException.NATIVE)
        val session = open()
        session.result.completeExceptionally(failure)
        val thrown =
            assertThrows(PluginException::class.java) {
                runBlocking { session.use { it.result.await() } }
            }
        assertEquals(failure.code, thrown.code)
        assertEquals(1, releases)
    }

    @Test
    fun interruptionReleasesWithoutWaitingForStopAndRepliesOnce() {
        val session = open()
        session.interrupt(PluginException.CANCELLED)
        assertFalse(camera.isActive)
        val next = open()
        session.interrupt(PluginException.NATIVE)
        assertFalse(session.result.complete("late"))
        val failure = assertThrows(PluginException::class.java) { runBlocking { session.result.await() } }
        assertEquals(PluginException.CANCELLED, failure.code)
        assertTrue(next.result.isActive)
        assertEquals(1, releases)
        next.close()
    }

    @Test
    fun finalizeCannotInterruptSubsequentCapture() =
        runBlocking {
            val video = open()
            assertEquals(PluginException.BUSY, assertThrows(PluginException::class.java) { open() }.code)
            video.result.complete("file")
            video.close()
            assertEquals("file", video.result.await())
            val photo = open()
            video.close()
            assertTrue(photo.result.isActive)
            assertEquals(1, releases)
            camera.close()
            assertTrue(photo.result.isCancelled)
            photo.close()
            assertEquals(2, releases)
        }

    @Test
    fun aPhoneWithOneCameraUsesThatOne() {
        for (wanted in 0..1) {
            assertEquals(wanted, facingOnThisPhone(wanted) { true })
            assertEquals(0, facingOnThisPhone(wanted) { it == 0 })
            assertEquals(1, facingOnThisPhone(wanted) { it == 1 })
            // Without any camera, binding the one asked for gives the reason.
            assertEquals(wanted, facingOnThisPhone(wanted) { false })
        }
    }

    @Test
    fun longVideosFitTheServersLimitAndShortOnesKeepThePhonesBitRate() {
        assertNull(longVideoBitRate(3, null))
        assertNull(longVideoBitRate(60, 20_000_000))
        for (seconds in listOf(61, 120, 300)) {
            for (usual in listOf(null, 20_000_000)) {
                val bytes = longVideoBitRate(seconds, usual)!!.toLong() * seconds / 8
                assertTrue(bytes in 90L * 1024 * 1024..100L * 1024 * 1024)
            }
            assertNull("the phone's own is lower already", longVideoBitRate(seconds, 1_200_000))
        }
        assertTrue(100L * 1024 * 1024 < MAX_BYTES)
    }
}
