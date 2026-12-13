package dev.verily.capture

import android.content.Context
import android.util.Log
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.core.content.ContextCompat
import java.io.IOException
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/** All Tasks Vision work, including destruction, runs in order off the UI and QR threads. */
internal class MovementTracking(
    private val context: Context,
    private val includeBall: Boolean,
) : AutoCloseable {
    val frames = MovementFrames()
    val analysis: ImageAnalysis =
        ImageAnalysis
            .Builder()
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_RGBA_8888)
            .setOutputImageRotationEnabled(true)
            .build()
    private var worker: ExecutorService? = null
    private val main = ContextCompat.getMainExecutor(context)
    private var detector: MovementDetector? = null
    private var lastTimestampMs = -1L

    @Volatile
    private var closed = false

    fun start() {
        if (closed) return
        val executor = Executors.newSingleThreadExecutor()
        worker = executor
        executor.execute {
            attempt {
                val pose = MovementModel.pose.load(context.cacheDir) { !closed }
                val ball = if (includeBall) MovementModel.ball.load(context.cacheDir) { !closed } else null
                if (closed) return@attempt
                detector = MovementDetector(context, pose, ball)
                main.execute {
                    if (!closed) attempt { analysis.setAnalyzer(executor, ::analyze) }
                }
            }
        }
    }

    private fun analyze(image: ImageProxy) {
        image.use {
            if (closed) return
            val timestampMs = image.imageInfo.timestamp / 1_000_000L
            if (lastTimestampMs >= 0 && timestampMs - lastTimestampMs < 65) return
            lastTimestampMs = timestampMs
            attempt {
                check(image.imageInfo.rotationDegrees == 0)
                frames.publish(checkNotNull(detector).detect(image.toBitmap(), timestampMs))
            }
        }
    }

    private fun attempt(block: () -> Unit) {
        try {
            block()
        } catch (error: IOException) {
            unavailable(error)
        } catch (error: RuntimeException) {
            unavailable(error)
        } catch (error: LinkageError) {
            unavailable(error)
        }
    }

    private fun unavailable(error: Throwable) {
        if (closed) return
        Log.w("VerilyCapture", "Movement coaching unavailable", error)
        frames.disable()
        main.execute { close() }
    }

    override fun close() {
        if (closed) return
        closed = true
        frames.disable()
        analysis.clearAnalyzer()
        val executor = worker ?: return
        executor.execute {
            try {
                detector?.close()
            } catch (error: RuntimeException) {
                Log.w("VerilyCapture", "Failed to close movement coaching", error)
            } finally {
                detector = null
            }
        }
        executor.shutdown()
    }
}
