package dev.verily.capture

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.media.CamcorderProfile
import android.media.MediaMetadataRetriever
import android.media.MediaRecorder
import android.os.Build
import android.view.WindowManager
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageCapture
import androidx.camera.core.ImageCaptureException
import androidx.camera.core.ImageProxy
import androidx.camera.core.UseCase
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.video.FileOutputOptions
import androidx.camera.video.Quality
import androidx.camera.video.QualitySelector
import androidx.camera.video.Recorder
import androidx.camera.video.Recording
import androidx.camera.video.VideoCapture
import androidx.camera.video.VideoRecordEvent
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import com.google.mlkit.vision.barcode.BarcodeScanner
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.common.InputImage
import dev.leptoskit.bridge.NativePlugin
import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.net.HttpURLConnection
import java.net.URL
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.math.log10
import kotlin.math.roundToInt

/**
 * Verily live capture plugin for Android (`"verily-capture"`).
 *
 * Captures live photos, video (with optional on-device movement coaching), microphone audio,
 * QR venue codes (ML Kit), bounded gyroscope+accelerometer traces, and GPS
 * fixes, then streams exact hashed files directly to server-issued upload URLs.
 * Never opens a gallery or file picker.
 */
class VerilyCapturePlugin(
    context: Context,
) : NativePlugin {
    override val name: String = "verily-capture"
    override val methods: IntArray = intArrayOf(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13)

    private val hostContext = context
    private val appContext = context.applicationContext
    private val captureDir = File(appContext.cacheDir, "verily_captures").apply { mkdirs() }
    private val capturedFiles = ConcurrentHashMap<String, StoredCapture>()
    private val analysisExecutor = Executors.newSingleThreadExecutor()

    // LeptosKit dispatches invoke, cancellation and close on the main thread.
    private val camera = CameraSessions()
    private var viewer: EvidenceViewer? = null
    private var activeVideo: Video? = null
    private var activeAudioRecorder: MediaRecorder? = null
    private var activeAudioFile: File? = null

    /** Whether leaving the app ended the last recording. The next Stop says so. */
    private var interrupted = false

    /** A sound recording that went on elsewhere is not one continuous capture. */
    private val leavingEndsSound =
        LifecycleEventObserver { _, event -> if (event == Lifecycle.Event.ON_STOP) interruptAudio() }

    @Volatile
    private var closed = false

    private class Video(
        val recording: Recording,
        val file: File,
        val session: CameraSessions.Session<Unit>,
        val tracking: MovementTracking?,
    )

    override suspend fun invoke(
        method: Int,
        payload: ByteBuffer,
    ): ByteArray {
        if (closed) throw PluginException(PluginException.CANCELLED)
        if (method == 10) return viewEvidence(previewSource(payload, capturedFiles))
        if (method == 11) {
            val debug = appContext.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0
            return viewEvidence(reviewSource(payload, debug))
        }
        val bytes = ByteArray(payload.remaining()).also(payload::get)
        return when (method) {
            0 -> handleCapturePhoto(bytes)
            1 -> handleStartVideo(bytes)
            2 -> handleStopVideo(bytes)
            3 -> handleStartAudio(bytes)
            4 -> handleStopAudio(bytes)
            5 -> handleScanQr(bytes)
            6 -> handleCaptureMotion(bytes)
            7 -> handleCaptureLocation(bytes)
            8 -> handleUploadCapturedFile(bytes)
            9 -> handleDiscardCapturedFile(bytes)
            12 -> pollMovement(bytes, activeVideo?.tracking?.frames)
            13 -> soundLevel(bytes)
            else -> throw PluginException(PluginException.UNAVAILABLE)
        }
    }

    override fun close() {
        closed = true
        viewer?.close()
        try {
            val video = activeVideo
            activeVideo = null
            try {
                video?.recording?.stop()
            } finally {
                camera.close()
                video?.file?.delete()
            }
        } finally {
            discardAudio()
            analysisExecutor.shutdown()
            for (entry in capturedFiles.values) {
                entry.file.delete()
            }
            capturedFiles.clear()
        }
    }

    private suspend fun viewEvidence(source: EvidenceSource): ByteArray {
        if (viewer != null || camera.isActive || activeAudioRecorder != null) throw PluginException(PluginException.BUSY)
        val activity = hostContext as? Activity ?: throw PluginException(PluginException.UNAVAILABLE)
        val session = EvidenceViewer(activity, source)
        viewer = session
        return try {
            session.show()
        } finally {
            viewer = null
        }
    }

    private suspend fun handleCapturePhoto(payload: ByteArray): ByteArray {
        val reader = WireReader(payload)
        val wanted = reader.readU32()
        reader.finish()
        if (wanted !in 0..1) throw PluginException(PluginException.INVALID_ARGUMENT)
        requirePermission(Manifest.permission.CAMERA)
        val provider = cameraProvider()
        val facing = facingOnThisPhone(wanted) { provider.hasCamera(selectorFor(it)) }
        val outputFile = File(captureDir, "photo_${UUID.randomUUID()}.jpg")
        val imageCapture =
            ImageCapture
                .Builder()
                .setCaptureMode(ImageCapture.CAPTURE_MODE_MINIMIZE_LATENCY)
                .build()
        val selector = selectorFor(facing)
        return captureMedia(outputFile, "image/jpeg") {
            bindCamera<Unit>(provider, selector, CameraViewfinder.Mode.PHOTO, imageCapture).use { session ->
                imageCapture.takePicture(
                    ImageCapture.OutputFileOptions.Builder(outputFile).build(),
                    ContextCompat.getMainExecutor(appContext),
                    object : ImageCapture.OnImageSavedCallback {
                        override fun onImageSaved(outputFileResults: ImageCapture.OutputFileResults) {
                            if (!session.result.complete(Unit)) outputFile.delete()
                        }

                        override fun onError(exception: ImageCaptureException) {
                            outputFile.delete()
                            session.result.completeExceptionally(PluginException(PluginException.NATIVE, exception))
                        }
                    },
                )
                session.result.await()
            }
            0
        }
    }

    private suspend fun handleStartVideo(payload: ByteArray): ByteArray {
        val reader = WireReader(payload)
        val wanted = reader.readU32()
        val maxDurationSeconds = reader.readU32()
        val cameraSessionId = reader.readU32()
        val audioFlag = reader.readU32()
        reader.finish()
        if (wanted !in 0..1 || maxDurationSeconds !in 1..300 || cameraSessionId !in 0..2 || audioFlag !in 0..1) {
            throw PluginException(PluginException.INVALID_ARGUMENT)
        }
        val recordAudio = audioFlag == 1
        interrupted = false
        requirePermission(Manifest.permission.CAMERA)
        if (recordAudio) requirePermission(Manifest.permission.RECORD_AUDIO)
        val provider = cameraProvider()
        val facing = facingOnThisPhone(wanted) { provider.hasCamera(selectorFor(it)) }
        val bitRate = longVideoBitRate(maxDurationSeconds, usualVideoBitRate(appContext, facing))
        val recorder =
            Recorder
                .Builder()
                .setQualitySelector(QualitySelector.from(Quality.HD))
                .apply { bitRate?.let { setTargetVideoEncodingBitRate(it) } }
                .build()
        val videoCapture = VideoCapture.withOutput(recorder)
        val tracking = if (cameraSessionId == 0) null else MovementTracking(appContext, includeBall = cameraSessionId == 2)
        val selector = selectorFor(facing)
        val file = File(captureDir, "video_${UUID.randomUUID()}.mp4")
        val session = bindCamera<Unit>(provider, selector, CameraViewfinder.Mode.VIDEO, videoCapture, tracking)
        val events = RecordingEvents(session.result)
        var acknowledged = false
        try {
            val options =
                FileOutputOptions
                    .Builder(file)
                    .setDurationLimitMillis(maxDurationSeconds * 1000L)
                    .setFileSizeLimit(MAX_BYTES)
                    .build()
            var pending = videoCapture.output.prepareRecording(appContext, options)
            if (recordAudio) {
                pending = pending.withAudioEnabled()
            }
            val recording =
                pending.start(ContextCompat.getMainExecutor(appContext)) { event ->
                    if (event is VideoRecordEvent.Start) events.started.complete(Unit)
                    if (event is VideoRecordEvent.Finalize) {
                        session.use {
                            // CameraX reports the configured limits as errors. Keep
                            // that movie for Stop, but reject an unexpected early end.
                            val atLimit =
                                event.error == VideoRecordEvent.Finalize.ERROR_DURATION_LIMIT_REACHED ||
                                    event.error == VideoRecordEvent.Finalize.ERROR_FILE_SIZE_LIMIT_REACHED
                            val awaitingStop = activeVideo?.session === session
                            if (!atLimit && (awaitingStop || event.hasError())) {
                                if (awaitingStop) activeVideo = null
                                file.delete()
                                events.finalized.completeExceptionally(PluginException(PluginException.NATIVE, event.cause))
                            } else if (!events.finalized.complete(Unit)) {
                                file.delete()
                            }
                        }
                    }
                }
            activeVideo = Video(recording, file, session, tracking)
            events.started.awaitRecordingEvent()
            tracking?.start()
            acknowledged = true
        } finally {
            if (!acknowledged) {
                try {
                    activeVideo?.takeIf { it.session === session }?.let {
                        activeVideo = null
                        it.recording.stop()
                    }
                } finally {
                    session.close()
                    file.delete()
                }
            }
        }
        return ByteArray(0)
    }

    private suspend fun handleStopVideo(payload: ByteArray): ByteArray {
        if (payload.isNotEmpty()) throw PluginException(PluginException.INVALID_ARGUMENT)
        val video = activeVideo ?: throw nothingToStop()
        activeVideo = null
        return captureMedia(video.file, "video/mp4") {
            video.session.use {
                video.tracking?.close()
                if (!it.result.isCompleted) video.recording.stop()
                it.result.awaitRecordingEvent()
            }
            withContext(Dispatchers.IO) { probeDurationMs(video.file) }
        }
    }

    private suspend fun captureMedia(
        file: File,
        mimeType: String,
        captureDurationMs: suspend () -> Int,
    ): ByteArray {
        var registered = false
        try {
            val duration = captureDurationMs()
            return registerCapturedMedia(file, mimeType, duration).also { registered = true }
        } finally {
            if (!registered) file.delete()
        }
    }

    private suspend fun handleStartAudio(payload: ByteArray): ByteArray {
        val reader = WireReader(payload)
        val maxDurationSeconds = reader.readU32()
        reader.finish()
        if (maxDurationSeconds !in 1..300) throw PluginException(PluginException.INVALID_ARGUMENT)
        if (activeAudioRecorder != null || camera.isActive || viewer != null) throw PluginException(PluginException.BUSY)
        requirePermission(Manifest.permission.RECORD_AUDIO)
        val lifecycle = (hostContext as? LifecycleOwner)?.lifecycle
        if (lifecycle?.currentState?.isAtLeast(Lifecycle.State.STARTED) == false) {
            throw PluginException(PluginException.CANCELLED)
        }
        interrupted = false
        val file = File(captureDir, "audio_${UUID.randomUUID()}.m4a")
        val recorder =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                MediaRecorder(appContext)
            } else {
                @Suppress("DEPRECATION")
                MediaRecorder()
            }
        try {
            recorder.apply {
                setAudioSource(MediaRecorder.AudioSource.MIC)
                setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
                setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
                setAudioSamplingRate(44100)
                setAudioEncodingBitRate(128000)
                setMaxDuration(maxDurationSeconds * 1000)
                setOutputFile(file.absolutePath)
                prepare()
                start()
            }
            activeAudioRecorder = recorder
            activeAudioFile = file
            lifecycle?.addObserver(leavingEndsSound)
            keepScreenOn(true)
        } finally {
            if (activeAudioRecorder !== recorder) {
                recorder.release()
                file.delete()
            }
        }
        return ByteArray(0)
    }

    /** How many decibels the loudest moment since the last call is below the loudest one possible. */
    private fun soundLevel(payload: ByteArray): ByteArray {
        val recorder = activeAudioRecorder
        if (payload.isNotEmpty() || recorder == null) throw PluginException(PluginException.INVALID_ARGUMENT)
        val loudest =
            try {
                recorder.maxAmplitude
            } catch (error: RuntimeException) {
                throw PluginException(PluginException.NATIVE, error)
            }
        val below = if (loudest > 0) 20 * log10(Short.MAX_VALUE.toDouble() / loudest) else 160.0
        return WireWriter().apply { writeU32(below.roundToInt().coerceIn(0, 160)) }.toByteArray()
    }

    private suspend fun handleStopAudio(payload: ByteArray): ByteArray {
        if (payload.isNotEmpty()) throw PluginException(PluginException.INVALID_ARGUMENT)
        val recorder = activeAudioRecorder ?: throw nothingToStop()
        val file = activeAudioFile ?: throw nothingToStop()
        releaseAudio()
        return captureMedia(file, "audio/mp4") {
            try {
                withContext(Dispatchers.IO) { recorder.stop() }
            } finally {
                recorder.release()
            }
            withContext(Dispatchers.IO) { probeDurationMs(file) }
        }
    }

    private fun nothingToStop(): PluginException {
        val code = if (interrupted) PluginException.CANCELLED else PluginException.INVALID_ARGUMENT
        interrupted = false
        return PluginException(code)
    }

    private fun interruptAudio() {
        if (activeAudioRecorder == null) return
        discardAudio()
        interrupted = true
    }

    private fun discardAudio() {
        val recorder = activeAudioRecorder
        val file = activeAudioFile
        releaseAudio()
        recorder?.release()
        file?.delete()
    }

    /** Lets go of the recording without ending it. */
    private fun releaseAudio() {
        keepScreenOn(false)
        (hostContext as? LifecycleOwner)?.lifecycle?.removeObserver(leavingEndsSound)
        activeAudioRecorder = null
        activeAudioFile = null
    }

    /** A phone locks itself when nobody touches it, and that ends what it's recording or measuring. */
    private fun keepScreenOn(on: Boolean) {
        val window = (hostContext as? Activity)?.window ?: return
        if (on) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    private suspend fun handleScanQr(payload: ByteArray): ByteArray {
        if (payload.isNotEmpty()) throw PluginException(PluginException.INVALID_ARGUMENT)
        requirePermission(Manifest.permission.CAMERA)
        val provider = cameraProvider()
        val analysis =
            ImageAnalysis
                .Builder()
                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                .build()
        val options = BarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
        val code =
            BarcodeScanning.getClient(options).use { scanner ->
                bindCamera<String>(provider, CameraSelector.DEFAULT_BACK_CAMERA, CameraViewfinder.Mode.QR, analysis).use { session ->
                    analysis.setAnalyzer(analysisExecutor) { proxy -> scanFrame(proxy, scanner, session) }
                    session.result.await()
                }
            }
        val out = WireWriter()
        out.writeBytes(code.toByteArray(Charsets.UTF_8))
        return out.toByteArray()
    }

    private fun scanFrame(
        proxy: ImageProxy,
        scanner: BarcodeScanner,
        session: CameraSessions.Session<String>,
    ) {
        val result = session.result
        try {
            val mediaImage = proxy.image
            if (mediaImage == null || result.isCompleted) {
                proxy.close()
                return
            }
            val input = InputImage.fromMediaImage(mediaImage, proxy.imageInfo.rotationDegrees)
            scanner.process(input).addOnCompleteListener { task ->
                try {
                    if (task.isSuccessful) {
                        val raw = task.result.firstOrNull { !it.rawValue.isNullOrBlank() }?.rawValue
                        if (raw != null) result.complete(raw)
                    } else {
                        result.completeExceptionally(PluginException(PluginException.NATIVE, task.exception))
                    }
                } finally {
                    proxy.close()
                }
            }
        } catch (error: RuntimeException) {
            proxy.close()
            result.completeExceptionally(PluginException(PluginException.NATIVE, error))
        }
    }

    private suspend fun handleCaptureMotion(payload: ByteArray): ByteArray {
        val reader = WireReader(payload)
        val durationMs = reader.readU32().coerceIn(500, 30_000)
        reader.finish()
        // Keep the first real sample per time bucket across both streams.
        // At game rate the first 1,000 callbacks can cover only ten seconds.
        val sampleLimit = 1_000
        val durationUs = durationMs * 1_000L
        val bucketUs = durationUs / sampleLimit
        val manager =
            appContext.getSystemService(Context.SENSOR_SERVICE) as? SensorManager
                ?: throw PluginException(PluginException.UNAVAILABLE)
        val gyro = manager.getDefaultSensor(Sensor.TYPE_GYROSCOPE) ?: throw PluginException(PluginException.UNAVAILABLE)
        val accel = manager.getDefaultSensor(Sensor.TYPE_ACCELEROMETER) ?: throw PluginException(PluginException.UNAVAILABLE)

        val samples = ArrayList<LongArray>(256)
        var lastGyro = floatArrayOf(0f, 0f, 0f)
        var lastAccel = floatArrayOf(0f, 0f, 9.81f)
        var startNanos = -1L
        val listener =
            object : SensorEventListener {
                override fun onSensorChanged(event: SensorEvent) {
                    if (event.sensor.type == Sensor.TYPE_GYROSCOPE) {
                        lastGyro = event.values.copyOf()
                    } else if (event.sensor.type == Sensor.TYPE_ACCELEROMETER) {
                        lastAccel = event.values.copyOf()
                    } else {
                        return
                    }
                    if (startNanos < 0L) startNanos = event.timestamp
                    val elapsedUs = ((event.timestamp - startNanos) / 1000L).coerceAtLeast(0L)
                    synchronized(samples) {
                        if (elapsedUs >= durationUs) return
                        if (samples.size < sampleLimit && (samples.isEmpty() || elapsedUs / bucketUs > samples.last()[0] / bucketUs)) {
                            samples.add(
                                longArrayOf(
                                    elapsedUs,
                                    Math.round(lastGyro[0].toDouble() * 1_000_000.0),
                                    Math.round(lastGyro[1].toDouble() * 1_000_000.0),
                                    Math.round(lastGyro[2].toDouble() * 1_000_000.0),
                                    Math.round(lastAccel[0].toDouble() * 1_000_000.0),
                                    Math.round(lastAccel[1].toDouble() * 1_000_000.0),
                                    Math.round(lastAccel[2].toDouble() * 1_000_000.0),
                                ),
                            )
                        }
                    }
                }

                override fun onAccuracyChanged(
                    sensor: Sensor?,
                    accuracy: Int,
                ) = Unit
            }
        manager.registerListener(listener, gyro, SensorManager.SENSOR_DELAY_GAME)
        manager.registerListener(listener, accel, SensorManager.SENSOR_DELAY_GAME)
        try {
            // Holding still can outlast the time a phone waits before it locks itself.
            keepScreenOn(true)
            delay(durationMs.toLong())
        } finally {
            manager.unregisterListener(listener)
            keepScreenOn(false)
        }
        val json =
            buildString {
                append("{\"version\":1,\"samples\":[")
                synchronized(samples) {
                    samples.forEachIndexed { idx, row ->
                        if (idx > 0) append(',')
                        append('[')
                        row.forEachIndexed { c, v ->
                            if (c > 0) append(',')
                            append(v)
                        }
                        append(']')
                    }
                }
                append("]}")
            }
        val out = WireWriter()
        out.writeBytes(json.toByteArray(Charsets.UTF_8))
        return out.toByteArray()
    }

    /** Replies with nothing when no position arrives in time. */
    private suspend fun handleCaptureLocation(payload: ByteArray): ByteArray {
        val goal = LocationGoal.decode(payload)
        requirePermission(Manifest.permission.ACCESS_FINE_LOCATION)
        val location = liveLocation(appContext, goal) ?: return byteArrayOf()
        val out = WireWriter()
        out.writeF64(location.latitude)
        out.writeF64(location.longitude)
        out.writeF64(location.accuracy.toDouble())
        out.writeI64(location.time)
        out.writeU32(if (isMock(location)) 1 else 0)
        return out.toByteArray()
    }

    private suspend fun handleUploadCapturedFile(payload: ByteArray): ByteArray {
        val reader = WireReader(payload)
        val fileId = reader.readString()
        val uploadUrl = reader.readString()
        val mimeType = reader.readString()
        val expectedSha256 = reader.readString()
        reader.finish()

        val stored = capturedFiles[fileId] ?: throw PluginException(PluginException.INVALID_ARGUMENT)
        if (stored.sha256Hex != expectedSha256 || stored.mimeType != mimeType) throw PluginException(PluginException.INVALID_ARGUMENT)
        val versionId =
            withContext(Dispatchers.IO) {
                val actualSha = sha256File(stored.file)
                if (actualSha != expectedSha256) throw PluginException(PluginException.NATIVE)
                val conn =
                    (URL(uploadUrl).openConnection() as HttpURLConnection).apply {
                        requestMethod = "PUT"
                        doOutput = true
                        setRequestProperty("Content-Type", mimeType)
                        setFixedLengthStreamingMode(stored.file.length())
                        connectTimeout = 15_000
                        readTimeout = 60_000
                    }
                try {
                    FileInputStream(stored.file).use { input ->
                        conn.outputStream.use { output -> input.copyTo(output) }
                    }
                    val code = conn.responseCode
                    if (code !in 200..299) throw PluginException(PluginException.NATIVE)
                    conn.getHeaderField("x-amz-version-id")
                        ?: conn.getHeaderField("x-bz-file-id")
                        ?: ""
                } finally {
                    conn.disconnect()
                }
            }
        val out = WireWriter()
        out.writeBytes(versionId.toByteArray(Charsets.UTF_8))
        return out.toByteArray()
    }

    private fun handleDiscardCapturedFile(payload: ByteArray): ByteArray {
        val reader = WireReader(payload)
        val fileId = reader.readString()
        reader.finish()
        capturedFiles.remove(fileId)?.let {
            if (viewer?.capture === it) viewer?.close()
            it.file.delete()
        }
        return ByteArray(0)
    }

    private suspend fun registerCapturedMedia(
        file: File,
        mimeType: String,
        durationMs: Int,
    ): ByteArray {
        val sha = withContext(Dispatchers.IO) { sha256File(file) }
        if (closed) throw PluginException(PluginException.CANCELLED)
        val fileId = UUID.randomUUID().toString()
        capturedFiles[fileId] = StoredCapture(file, sha, mimeType)
        val out = WireWriter()
        out.writeBytes(fileId.toByteArray(Charsets.UTF_8))
        out.writeBytes(sha.toByteArray(Charsets.UTF_8))
        out.writeI64(file.length())
        out.writeBytes(mimeType.toByteArray(Charsets.UTF_8))
        out.writeU32(durationMs)
        return out.toByteArray()
    }

    private suspend fun <T> bindCamera(
        provider: ProcessCameraProvider,
        selector: CameraSelector,
        mode: CameraViewfinder.Mode,
        output: UseCase,
        tracking: MovementTracking? = null,
    ): CameraSessions.Session<T> {
        val activity = hostContext as? Activity ?: throw PluginException(PluginException.UNAVAILABLE)
        val owner = hostContext as? LifecycleOwner ?: throw PluginException(PluginException.UNAVAILABLE)
        if (closed || activity.isFinishing || owner.lifecycle.currentState != Lifecycle.State.RESUMED) {
            throw PluginException(PluginException.CANCELLED)
        }
        // Starting another capture discards an unclaimed duration-limited movie.
        activeVideo?.takeIf { it.session.result.isCompleted }?.let {
            activeVideo = null
            it.file.delete()
        }
        if (activeAudioRecorder != null || camera.isActive || viewer != null) throw PluginException(PluginException.BUSY)
        val view = CameraViewfinder(activity, owner, mode)
        // This activity handles orientation changes without recreation.
        view.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            val rotation = view.display?.rotation ?: return@addOnLayoutChangeListener
            if (output is ImageCapture) output.targetRotation = rotation
            if (output is ImageAnalysis) output.targetRotation = rotation
            tracking?.analysis?.targetRotation = rotation
        }
        val useCases = listOfNotNull(view.preview, output, tracking?.analysis).toTypedArray()
        lateinit var bound: Camera
        val session =
            camera.open<T>(
                bind = {
                    bound =
                        try {
                            provider.bindToLifecycle(owner, selector, *useCases)
                        } catch (error: IllegalArgumentException) {
                            // Some cameras cannot stream Preview + VideoCapture + ImageAnalysis.
                            if (tracking == null) throw error
                            provider.unbind(*useCases)
                            tracking.close()
                            provider.bindToLifecycle(owner, selector, view.preview, output)
                        }
                },
                release = {
                    view.close()
                    tracking?.close()
                    if (output is ImageAnalysis) output.clearAnalyzer()
                    provider.unbind(*useCases)
                },
            )
        try {
            view.show(bound.cameraInfo.cameraState) { code ->
                val video = activeVideo?.takeIf { it.session === session }
                if (video != null) {
                    // Finalize comes later and finds no video, so note the reason here.
                    activeVideo = null
                    interrupted = code == PluginException.CANCELLED
                }
                try {
                    video?.recording?.stop()
                } finally {
                    video?.file?.delete()
                    session.interrupt(code)
                }
            }
            if (!session.result.isActive) throw PluginException(PluginException.CANCELLED)
            return session
        } catch (error: Exception) {
            session.close()
            throw error
        }
    }

    private suspend fun cameraProvider(): ProcessCameraProvider =
        suspendCancellableCoroutine { cont ->
            val future = ProcessCameraProvider.getInstance(appContext)
            future.addListener(
                {
                    runCatching { future.get() }
                        .onSuccess { cont.resume(it) }
                        .onFailure { cont.resumeWithException(PluginException(PluginException.NATIVE)) }
                },
                ContextCompat.getMainExecutor(appContext),
            )
        }

    private fun requirePermission(permission: String) {
        if (ContextCompat.checkSelfPermission(appContext, permission) != PackageManager.PERMISSION_GRANTED) {
            throw PluginException(PluginException.PERMISSION_DENIED)
        }
    }

    private fun probeDurationMs(file: File): Int {
        val retriever = MediaMetadataRetriever()
        return try {
            retriever.setDataSource(file.absolutePath)
            retriever.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toIntOrNull()?.takeIf { it > 0 }
                ?: throw PluginException(PluginException.NATIVE)
        } finally {
            retriever.release()
        }
    }

    private fun sha256File(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(16 * 1024)
        FileInputStream(file).use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read <= 0) break
                digest.update(buffer, 0, read)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private class WireReader(
        private val bytes: ByteArray,
    ) {
        private var pos = 0

        fun readU32(): Int {
            if (pos + 4 > bytes.size) throw PluginException(PluginException.INVALID_ARGUMENT)
            val v = ByteBuffer.wrap(bytes, pos, 4).order(ByteOrder.LITTLE_ENDIAN).int
            pos += 4
            return v
        }

        fun readString(): String {
            val len = readU32()
            if (len < 0 || pos + len > bytes.size) throw PluginException(PluginException.INVALID_ARGUMENT)
            val s = String(bytes, pos, len, Charsets.UTF_8)
            pos += len
            return s
        }

        fun finish() {
            if (pos != bytes.size) throw PluginException(PluginException.INVALID_ARGUMENT)
        }
    }

    private class WireWriter {
        private val stream = ByteArrayOutputStream(256)

        fun writeU32(value: Int) {
            stream.write(
                ByteBuffer
                    .allocate(4)
                    .order(ByteOrder.LITTLE_ENDIAN)
                    .putInt(value)
                    .array(),
            )
        }

        fun writeI64(value: Long) {
            stream.write(
                ByteBuffer
                    .allocate(8)
                    .order(ByteOrder.LITTLE_ENDIAN)
                    .putLong(value)
                    .array(),
            )
        }

        fun writeF64(value: Double) {
            stream.write(
                ByteBuffer
                    .allocate(8)
                    .order(ByteOrder.LITTLE_ENDIAN)
                    .putDouble(value)
                    .array(),
            )
        }

        fun writeBytes(value: ByteArray) {
            writeU32(value.size)
            stream.write(value)
        }

        fun toByteArray(): ByteArray = stream.toByteArray()
    }
}

/**
 * The bit rate that keeps a video of more than a minute near 100 MiB, or null
 * for the phone's own. That one can pass [MAX_BYTES] before a long recording
 * ends, and a smaller file is sent sooner. A phone that records at [usual],
 * which is lower, stays there.
 */
internal fun longVideoBitRate(
    seconds: Int,
    usual: Int?,
): Int? {
    if (seconds <= 60) return null
    val audio = 128_000
    val rate = (100L * 1024 * 1024 * 8 / seconds).toInt() - audio
    return rate.takeIf { usual == null || it < usual }
}

/**
 * The camera someone asked for, or the other one on a phone that has only
 * that: 1 is the front camera and 0 the back one.
 */
internal fun facingOnThisPhone(
    wanted: Int,
    has: (Int) -> Boolean,
): Int = if (!has(wanted) && has(1 - wanted)) 1 - wanted else wanted

private fun selectorFor(facing: Int): CameraSelector =
    if (facing == 1) CameraSelector.DEFAULT_FRONT_CAMERA else CameraSelector.DEFAULT_BACK_CAMERA

/** What the phone gives a 720p video from this camera, if it says so. */
@Suppress("DEPRECATION") // The replacement needs Android 12.
private fun usualVideoBitRate(
    context: Context,
    facing: Int,
): Int? {
    val wanted = if (facing == 1) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
    return try {
        val cameras = context.getSystemService(CameraManager::class.java)
        val id =
            cameras.cameraIdList
                .firstOrNull { cameras.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == wanted }
                ?.toIntOrNull()
        if (id != null && CamcorderProfile.hasProfile(id, CamcorderProfile.QUALITY_720P)) {
            CamcorderProfile.get(id, CamcorderProfile.QUALITY_720P).videoBitRate
        } else {
            null
        }
    } catch (_: CameraAccessException) {
        null
    } catch (_: IllegalArgumentException) {
        // A camera that was just unplugged is in the list and nowhere else.
        null
    }
}
