package dev.verily.capture

import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.delay

/** One lossy slot per recording. The guest consumes each camera timestamp at most once. */
internal class MovementFrames {
    private var latest: ByteArray? = null
    private var unavailable = false

    @Synchronized
    fun publish(frame: ByteArray) {
        if (!unavailable) latest = frame
    }

    @Synchronized
    fun disable() {
        unavailable = true
        latest = null
    }

    @Synchronized
    fun take(): ByteArray? {
        if (unavailable) throw PluginException(PluginException.UNAVAILABLE)
        return latest.also { latest = null }
    }
}

internal suspend fun pollMovement(
    payload: ByteArray,
    frames: MovementFrames?,
): ByteArray {
    if (payload.isNotEmpty()) throw PluginException(PluginException.INVALID_ARGUMENT)
    if (frames == null) throw PluginException(PluginException.UNAVAILABLE)
    frames.take()?.let { return it }
    delay(65)
    return frames.take() ?: ByteArray(0)
}

internal data class Joint(
    val x: Float,
    val y: Float,
    val z: Float,
    val visibility: Float,
)

internal data class BallBox(
    val centerX: Float,
    val centerY: Float,
    val width: Float,
    val height: Float,
)

/** The input bitmap has already been rotated by CameraX. Never mirror the underlying observations. */
internal fun movementJson(
    timestampMs: Long,
    width: Int,
    height: Int,
    pose: List<Joint>,
    ball: BallBox?,
): ByteArray {
    require(timestampMs >= 0 && width > 0 && height > 0)
    require(pose.isEmpty() || pose.size == 33)
    return buildString {
        append("{\"timestampMs\":$timestampMs,\"width\":$width,\"height\":$height,\"pose\":[")
        pose.forEachIndexed { index, joint ->
            require(joint.x.isFinite() && joint.y.isFinite() && joint.z.isFinite() && joint.visibility in 0f..1f)
            if (index > 0) append(',')
            append("[${joint.x},${joint.y},${joint.z},${joint.visibility}]")
        }
        append("],\"ball\":")
        if (ball == null) {
            append("null")
        } else {
            val x = ball.centerX / width
            val y = ball.centerY / height
            val radius = maxOf(ball.width, ball.height) / 2 / width
            require(x in 0f..1f && y in 0f..1f && radius.isFinite() && radius > 0)
            append("[$x,$y,$radius]")
        }
        append('}')
    }.encodeToByteArray()
}
