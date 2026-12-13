package dev.verily.capture

import android.content.Context
import android.graphics.Bitmap
import com.google.mediapipe.framework.image.BitmapImageBuilder
import com.google.mediapipe.tasks.core.BaseOptions
import com.google.mediapipe.tasks.vision.core.RunningMode
import com.google.mediapipe.tasks.vision.objectdetector.ObjectDetector
import com.google.mediapipe.tasks.vision.poselandmarker.PoseLandmarker
import java.nio.ByteBuffer

/** Uses the Tasks Vision SDK already linked by the mediapipe plugin. */
internal class MovementDetector(
    context: Context,
    poseModel: ByteBuffer,
    ballModel: ByteBuffer?,
) : AutoCloseable {
    private val pose =
        PoseLandmarker.createFromOptions(
            context,
            PoseLandmarker.PoseLandmarkerOptions
                .builder()
                .setBaseOptions(BaseOptions.builder().setModelAssetBuffer(poseModel).build())
                .setRunningMode(RunningMode.VIDEO)
                .setNumPoses(1)
                .build(),
        )
    private val balls: ObjectDetector?

    init {
        var initialized = false
        try {
            balls =
                ballModel?.let {
                    ObjectDetector.createFromOptions(
                        context,
                        ObjectDetector.ObjectDetectorOptions
                            .builder()
                            .setBaseOptions(BaseOptions.builder().setModelAssetBuffer(it).build())
                            .setRunningMode(RunningMode.VIDEO)
                            .setCategoryAllowlist(listOf("sports ball"))
                            .setScoreThreshold(0.3f)
                            .setMaxResults(1)
                            .build(),
                    )
                }
            initialized = true
        } finally {
            if (!initialized) pose.close()
        }
    }

    fun detect(
        bitmap: Bitmap,
        timestampMs: Long,
    ): ByteArray =
        BitmapImageBuilder(bitmap).build().use { image ->
            val joints =
                pose
                    .detectForVideo(image, timestampMs)
                    .landmarks()
                    .firstOrNull()
                    .orEmpty()
                    .map { Joint(it.x(), it.y(), it.z(), it.visibility().orElse(0f)) }
            val ball =
                balls
                    ?.detectForVideo(image, timestampMs)
                    ?.detections()
                    ?.firstOrNull()
                    ?.boundingBox()
                    ?.let { BallBox(it.centerX(), it.centerY(), it.width(), it.height()) }
            movementJson(timestampMs, bitmap.width, bitmap.height, joints, ball)
        }

    override fun close() {
        try {
            balls?.close()
        } finally {
            pose.close()
        }
    }
}
