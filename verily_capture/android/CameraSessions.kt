package dev.verily.capture

import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull

/** Local deadlines must produce a bridge reply. Only guest cancellation may cancel the coroutine. */
internal suspend fun CompletableDeferred<Unit>.awaitRecordingEvent(timeoutMillis: Long = 10_000) {
    withTimeoutOrNull(timeoutMillis) { await() } ?: throw PluginException(PluginException.NATIVE)
}

internal class RecordingEvents(
    val finalized: CompletableDeferred<Unit>,
) {
    val started = CompletableDeferred<Unit>()

    init {
        finalized.invokeOnCompletion {
            // Finalize can arrive without Start if the encoder failed.
            started.completeExceptionally(PluginException(PluginException.NATIVE, it))
        }
    }
}

/** One main-thread camera binding. Only result completion may come from an analyzer thread. */
internal class CameraSessions : AutoCloseable {
    private var active: Session<*>? = null

    val isActive: Boolean get() = active != null

    inner class Session<T>(
        private val release: () -> Unit,
    ) : AutoCloseable {
        val result = CompletableDeferred<T>()

        /** Why something other than the capture itself ended this session. */
        var interruption: Int? = null
            private set

        fun interrupt(code: Int) {
            if (active === this) interruption = code
            // A local interruption needs a bridge reply, even when nobody is waiting for Stop.
            result.completeExceptionally(PluginException(code))
            close()
        }

        override fun close() {
            // A late Finalize must never tear down a subsequent capture.
            if (active !== this) return
            active = null
            result.cancel()
            release()
        }
    }

    fun <T> open(
        bind: () -> Unit,
        release: () -> Unit,
    ): Session<T> {
        if (active != null) throw PluginException(PluginException.BUSY)
        val session = Session<T>(release)
        active = session
        try {
            bind()
            return session
        } catch (error: Exception) {
            session.close()
            throw error
        }
    }

    override fun close() {
        active?.close()
    }
}
