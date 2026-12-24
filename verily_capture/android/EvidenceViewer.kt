package dev.verily.capture

import android.app.Activity
import android.app.Dialog
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Matrix
import android.media.ExifInterface
import android.media.MediaPlayer
import android.view.Gravity
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.Window
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.MediaController
import android.widget.ProgressBar
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.io.FileDescriptor
import java.io.IOException

/** Terminal events win over late decoder callbacks, including during teardown. */
internal class ViewingResult(
    private val expiresAt: Long,
    private val kind: EvidenceKind,
) {
    private val reply = CompletableDeferred<ByteArray>()
    private val presentation = CompletableDeferred<Unit>()
    val viewed get() = presentation.isCompleted
    val active get() = reply.isActive && System.currentTimeMillis() < expiresAt

    fun drawn() {
        if (kind == EvidenceKind.PHOTO && active) presentation.complete(Unit)
    }

    fun playback(
        playing: Boolean,
        positionMs: Int,
        renderedFrame: Boolean,
    ) {
        if (!playing || positionMs <= 0 || kind == EvidenceKind.PHOTO) return
        if (kind == EvidenceKind.VIDEO && !renderedFrame) return
        if (active) presentation.complete(Unit)
    }

    fun dismiss() {
        if (active) reply.complete(byteArrayOf(if (viewed) 1 else 0)) else fail()
    }

    fun fail(code: Int = PluginException.NATIVE) {
        reply.completeExceptionally(PluginException(code))
    }

    suspend fun await(): ByteArray =
        coroutineScope {
            val timeout =
                launch {
                    if (withTimeoutOrNull(60_000) { presentation.await() } == null) fail()
                }
            try {
                if (expiresAt == Long.MAX_VALUE) {
                    reply.await()
                } else {
                    withTimeoutOrNull(expiresAt - System.currentTimeMillis()) { reply.await() }
                        ?: throw PluginException(PluginException.NATIVE)
                }
            } finally {
                timeout.cancel()
            }
        }
}

/** One main-thread dialog. Only on-screen drawing or actual playback can credit a dismissal. */
internal class EvidenceViewer(
    private val activity: Activity,
    private val source: EvidenceSource,
) : AutoCloseable {
    val capture = (source as? EvidenceSource.Capture)?.stored
    private val dialog = Dialog(activity)
    private val content = FrameLayout(activity)
    private val loading = ProgressBar(activity)
    private val result = ViewingResult(source.expiresAt, source.kind)
    private var player: MediaPlayer? = null
    private var controls: MediaController? = null
    private var renderedFrame = false

    suspend fun show(): ByteArray =
        coroutineScope {
            val lifecycle = (activity as? LifecycleOwner)?.lifecycle ?: throw PluginException(PluginException.UNAVAILABLE)
            if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) || activity.isFinishing) {
                throw PluginException(PluginException.CANCELLED)
            }
            val observer =
                LifecycleEventObserver { _, event ->
                    if (event == Lifecycle.Event.ON_PAUSE || event == Lifecycle.Event.ON_DESTROY) close()
                }
            lifecycle.addObserver(observer)
            try {
                showDialog()
                val load =
                    launch {
                        try {
                            source.withDescriptor(activity.cacheDir) { fd ->
                                val bitmap = if (source.kind == EvidenceKind.PHOTO) decodePhoto(fd) else null
                                withContext(Dispatchers.Main.immediate) {
                                    if (!active()) return@withContext
                                    if (bitmap != null) showPhoto(bitmap) else preparePlayer(fd)
                                }
                            }
                            player?.let { awaitPlayback(it) }
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (error: PluginException) {
                            result.fail(error.code)
                        } catch (_: IOException) {
                            result.fail()
                        } catch (_: RuntimeException) {
                            // Decoder, platform and transport messages can include a private URL or path.
                            result.fail()
                        }
                    }
                try {
                    result.await()
                } finally {
                    load.cancel()
                }
            } finally {
                lifecycle.removeObserver(observer)
                close()
            }
        }

    private fun active() = result.active && dialog.isShowing

    private fun showDialog() {
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE)
        dialog.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        content.addView(loading, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
        val layout = LinearLayout(activity)
        layout.orientation = LinearLayout.VERTICAL
        layout.addView(content, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        layout.addView(
            Button(activity).apply {
                setText(android.R.string.ok)
                setOnClickListener { dialog.dismiss() }
            },
            MATCH_PARENT,
            WRAP_CONTENT,
        )
        dialog.setContentView(layout)
        dialog.setOnDismissListener { result.dismiss() }
        dialog.show()
        dialog.window?.setLayout(MATCH_PARENT, MATCH_PARENT)
    }

    private fun showPhoto(bitmap: Bitmap) {
        val photo =
            object : ImageView(activity) {
                override fun onDraw(canvas: Canvas) {
                    super.onDraw(canvas)
                    if (isShown && active() && width > 0 && height > 0) {
                        result.drawn()
                    }
                }
            }
        photo.setImageBitmap(bitmap)
        content.removeView(loading)
        content.addView(photo, MATCH_PARENT, MATCH_PARENT)
    }

    private suspend fun preparePlayer(fd: FileDescriptor) {
        val media = MediaPlayer()
        player = media
        media.setOnErrorListener { _, _, _ ->
            result.fail()
            true
        }
        media.setOnInfoListener { _, info, _ ->
            if (info == MediaPlayer.MEDIA_INFO_VIDEO_RENDERING_START) renderedFrame = true
            true
        }
        val prepared = CompletableDeferred<Unit>()
        media.setOnPreparedListener { prepared.complete(Unit) }
        media.setDataSource(fd)
        val video = source.kind == EvidenceKind.VIDEO
        if (video) attachVideo(media)
        if (!active()) return
        media.prepareAsync()
        prepared.await()
        if (!active()) return
        val tracks = media.trackInfo.map { it.trackType }
        if (video != (MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_VIDEO in tracks) ||
            (!video && MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_AUDIO !in tracks) ||
            (video && (media.videoWidth <= 0 || media.videoHeight <= 0))
        ) {
            throw IOException()
        }
        content.removeView(loading)
        play(media)
    }

    // Prepared, started, and seeked are not playback. Require progress and, for video, a rendered frame.
    private suspend fun awaitPlayback(media: MediaPlayer) {
        while (active() && !result.viewed) {
            result.playback(media.isPlaying, media.currentPosition, renderedFrame)
            delay(50)
        }
    }

    private suspend fun attachVideo(media: MediaPlayer) {
        var videoWidth = 1
        var videoHeight = 1
        val surface =
            object : SurfaceView(activity) {
                override fun onMeasure(
                    widthMeasureSpec: Int,
                    heightMeasureSpec: Int,
                ) {
                    val scale =
                        minOf(
                            MeasureSpec.getSize(widthMeasureSpec).toDouble() / videoWidth,
                            MeasureSpec.getSize(heightMeasureSpec).toDouble() / videoHeight,
                        )
                    setMeasuredDimension((videoWidth * scale).toInt(), (videoHeight * scale).toInt())
                }
            }
        val created = CompletableDeferred<SurfaceHolder>()
        media.setOnVideoSizeChangedListener { _, width, height ->
            if (width > 0 && height > 0) {
                videoWidth = width
                videoHeight = height
                surface.requestLayout()
            }
        }
        surface.setSecure(true)
        surface.holder.addCallback(
            object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {
                    created.complete(holder)
                }

                override fun surfaceChanged(
                    holder: SurfaceHolder,
                    format: Int,
                    width: Int,
                    height: Int,
                ) = Unit

                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    // The window also destroys its surface in the middle of a normal dismiss.
                    content.post { if (active()) close() }
                }
            },
        )
        content.addView(surface, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT, Gravity.CENTER))
        media.setDisplay(created.await())
    }

    private fun play(media: MediaPlayer) {
        val controller = MediaController(activity)
        controls = controller
        controller.setAnchorView(content)
        controller.setMediaPlayer(
            object : MediaController.MediaPlayerControl {
                override fun start() = media.start()

                override fun pause() = media.pause()

                override fun getDuration() = media.duration

                override fun getCurrentPosition() = media.currentPosition

                override fun isPlaying() = media.isPlaying

                override fun getAudioSessionId() = media.audioSessionId

                override fun getBufferPercentage() = 100

                override fun canPause() = true

                override fun canSeekBackward() = true

                override fun canSeekForward() = true

                override fun seekTo(pos: Int) {
                    if (result.viewed) media.seekTo(pos)
                }
            },
        )
        content.setOnClickListener { if (active()) controller.show() }
        media.setOnCompletionListener {
            if (active()) {
                if (!result.viewed) result.fail() else controller.show(0)
            }
        }
        media.start()
        controller.show(if (source.kind == EvidenceKind.AUDIO) 0 else 3000)
    }

    override fun close() {
        result.fail(PluginException.CANCELLED)
        controls?.hide()
        controls = null
        player?.release()
        player = null
        dialog.setOnDismissListener(null)
        dialog.dismiss()
        content.removeAllViews()
    }
}

/** Decode off the UI thread, downsample before allocation, and rotate only the display copy. */
private fun decodePhoto(fd: FileDescriptor): Bitmap {
    val options =
        BitmapFactory.Options().apply {
            inJustDecodeBounds = true
            inSampleSize = 1
        }
    BitmapFactory.decodeFileDescriptor(fd, null, options)
    // Android reports a HEIC photo by the name of its container.
    val type = if (options.outMimeType == "image/heif") "image/heic" else options.outMimeType
    if (options.outWidth <= 0 || options.outHeight <= 0 || type !in EvidenceKind.PHOTO.types) throw IOException()
    while (maxOf(options.outWidth, options.outHeight) / options.inSampleSize > 2048) {
        options.inSampleSize *= 2
    }
    options.inJustDecodeBounds = false
    val bitmap = BitmapFactory.decodeFileDescriptor(fd, null, options) ?: throw IOException()
    if (options.outMimeType != "image/jpeg") return bitmap
    val exif = ExifInterface(fd)
    val transform = Matrix()
    when (exif.getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)) {
        ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> {
            transform.setScale(-1f, 1f)
        }

        ExifInterface.ORIENTATION_FLIP_VERTICAL -> {
            transform.setScale(1f, -1f)
        }

        ExifInterface.ORIENTATION_ROTATE_90 -> {
            transform.setRotate(90f)
        }

        ExifInterface.ORIENTATION_ROTATE_180 -> {
            transform.setRotate(180f)
        }

        ExifInterface.ORIENTATION_ROTATE_270 -> {
            transform.setRotate(270f)
        }

        ExifInterface.ORIENTATION_TRANSPOSE -> {
            transform.setRotate(90f)
            transform.postScale(-1f, 1f)
        }

        ExifInterface.ORIENTATION_TRANSVERSE -> {
            transform.setRotate(270f)
            transform.postScale(-1f, 1f)
        }

        else -> {
            return bitmap
        }
    }
    return Bitmap.createBitmap(bitmap, 0, 0, bitmap.width, bitmap.height, transform, true)
}
