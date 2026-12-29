package dev.verily.capture

import android.app.Activity
import android.app.Dialog
import android.graphics.Canvas
import android.graphics.Paint
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import android.widget.ImageButton
import androidx.camera.core.CameraState
import androidx.camera.core.Preview
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LiveData
import androidx.lifecycle.Observer
import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.CompletableDeferred
import kotlin.math.min
import kotlin.math.roundToInt

/** Photo and QR are modal. Video leaves the guest's coaching and Stop controls interactive. */
internal class CameraViewfinder(
    private val activity: Activity,
    private val owner: LifecycleOwner,
    private val mode: Mode,
) : FrameLayout(activity),
    AutoCloseable {
    enum class Mode { PHOTO, QR, VIDEO }

    private val surface =
        PreviewView(activity).apply {
            implementationMode = PreviewView.ImplementationMode.COMPATIBLE
            scaleType = PreviewView.ScaleType.FIT_CENTER
        }
    val preview: Preview = Preview.Builder().build().apply { setSurfaceProvider(surface.surfaceProvider) }
    private val dialog =
        if (mode == Mode.VIDEO) null else Dialog(activity, android.R.style.Theme_Material_NoActionBar_Fullscreen)
    private val ready = CompletableDeferred<Unit>()
    private val shutter = CompletableDeferred<Unit>()
    private var interrupt: ((Int) -> Unit)? = null
    private val lifecycle =
        LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_PAUSE) interrupt?.invoke(PluginException.CANCELLED)
        }
    private var states: LiveData<CameraState>? = null
    private val stateObserver =
        Observer<CameraState> {
            if (it.error != null) interrupt?.invoke(PluginException.NATIVE)
        }
    private val streamObserver =
        Observer<PreviewView.StreamState> {
            if (it == PreviewView.StreamState.STREAMING) {
                ready.complete(Unit)
            } else if (ready.isCompleted) {
                interrupt?.invoke(PluginException.NATIVE)
            }
        }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()

    init {
        // A phone locks itself when nobody touches it, and that ends the recording.
        keepScreenOn = true
        addView(surface)
        if (mode == Mode.QR) addView(QrGuide(activity))
        if (dialog != null) {
            dialog.setContentView(this)
            dialog.setOnCancelListener { interrupt?.invoke(PluginException.CANCELLED) }
            control(
                android.R.drawable.ic_menu_close_clear_cancel,
                context.getString(android.R.string.cancel),
                Gravity.TOP or Gravity.START,
                48,
            ) {
                dialog.cancel()
            }
        }
        ViewCompat.setOnApplyWindowInsetsListener(this) { _, insets ->
            val safe = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            setPadding(safe.left, safe.top, safe.right, safe.bottom)
            insets
        }
    }

    private fun control(
        icon: Int,
        label: CharSequence,
        position: Int,
        size: Int,
        click: () -> Unit,
    ) {
        val button =
            ImageButton(context, null, android.R.attr.buttonStyle).apply {
                setImageResource(icon)
                contentDescription = label
                setOnClickListener {
                    isEnabled = false
                    click()
                }
            }
        addView(button, LayoutParams(dp(size), dp(size), position).apply { setMargins(dp(16), dp(16), dp(16), dp(16)) })
    }

    suspend fun show(
        cameraState: LiveData<CameraState>,
        onInterrupt: (Int) -> Unit,
    ) {
        interrupt = onInterrupt
        if (dialog != null) {
            dialog.show()
        } else {
            activity.addContentView(this, LayoutParams(MATCH_PARENT, MATCH_PARENT))
        }
        owner.lifecycle.addObserver(lifecycle)
        states = cameraState
        surface.previewStreamState.observe(owner, streamObserver)
        cameraState.observe(owner, stateObserver)
        ready.awaitRecordingEvent()
        if (mode == Mode.PHOTO) {
            val manager = context.packageManager
            val label = manager.getPermissionGroupInfo(android.Manifest.permission_group.CAMERA, 0).loadLabel(manager)
            control(android.R.drawable.ic_menu_camera, label, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL, 72) {
                shutter.complete(Unit)
            }
            shutter.await()
        }
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        if (mode == Mode.VIDEO) {
            val availableWidth = MeasureSpec.getSize(widthMeasureSpec) - paddingLeft - paddingRight
            val availableHeight = MeasureSpec.getSize(heightMeasureSpec) - paddingTop - paddingBottom
            (surface.layoutParams as LayoutParams).apply {
                width = (availableWidth * 0.42).toInt().coerceAtLeast(1)
                height = (availableHeight * 0.38).toInt().coerceAtLeast(1)
                gravity = Gravity.TOP or Gravity.END
                // Not marginEnd: these params are resolved once, before this runs.
                rightMargin = dp(16)
                topMargin = dp(12)
            }
        }
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    override fun onDetachedFromWindow() {
        super.onDetachedFromWindow()
        // Dialog.cancel may still be removing the window. Avoid a reentrant dismiss.
        if (interrupt != null) {
            ContextCompat.getMainExecutor(activity).execute { interrupt?.invoke(PluginException.CANCELLED) }
        }
    }

    override fun close() {
        interrupt = null
        owner.lifecycle.removeObserver(lifecycle)
        surface.previewStreamState.removeObserver(streamObserver)
        states?.removeObserver(stateObserver)
        preview.setSurfaceProvider(null)
        dialog?.dismiss() ?: (parent as? ViewGroup)?.removeView(this)
        val error = PluginException(PluginException.CANCELLED)
        ready.completeExceptionally(error)
        shutter.completeExceptionally(error)
    }
}

private class QrGuide(
    activity: Activity,
) : View(activity) {
    private val pen =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = context.getColor(android.R.color.white)
            strokeWidth = resources.displayMetrics.density * 3
            strokeCap = Paint.Cap.ROUND
            setShadowLayer(strokeWidth, 0f, 0f, context.getColor(android.R.color.black))
        }

    override fun onDraw(canvas: Canvas) {
        val half = min(width, height) * 0.32f
        canvas.translate(width / 2f, height / 2f)
        repeat(4) {
            canvas.drawLine(-half, -half, -half * 0.66f, -half + 1, pen)
            canvas.drawLine(-half, -half, -half - 1, -half * 0.66f, pen)
            canvas.rotate(90f)
        }
    }
}
