package dev.verily.capture

import android.annotation.SuppressLint
import android.content.Context
import android.location.Location
import android.location.LocationListener
import android.location.LocationManager
import android.location.LocationRequest
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import dev.leptoskit.bridge.PluginException
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.suspendCancellableCoroutine
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** How accurate a position has to be, and how long to listen for it. */
internal data class LocationGoal(
    val goodMeters: Int,
    val usableMeters: Int,
    val settleMs: Int,
    val timeoutMs: Int,
) {
    companion object {
        private const val WORDS = 4
        private const val LONGEST_MS = 120_000

        fun decode(payload: ByteArray): LocationGoal {
            if (payload.size != WORDS * Int.SIZE_BYTES) throw PluginException(PluginException.INVALID_ARGUMENT)
            val words = ByteBuffer.wrap(payload).order(ByteOrder.LITTLE_ENDIAN).asIntBuffer()
            val goal = LocationGoal(words.get(), words.get(), words.get(), words.get())
            val valid =
                goal.goodMeters > 0 && goal.usableMeters >= goal.goodMeters &&
                    goal.settleMs >= 0 && goal.timeoutMs in 1..LONGEST_MS
            if (!valid) throw PluginException(PluginException.INVALID_ARGUMENT)
            return goal
        }
    }
}

/**
 * Keeps the most accurate position heard since [startedNanos], and says when
 * to stop listening. Times are the monotonic clock's, so changing the phone's
 * clock can't make an old position look new.
 */
internal class BestLocation<T : Any>(
    private val goal: LocationGoal,
    private val startedNanos: Long,
) {
    var best: T? = null
        private set
    private var accuracy = Float.MAX_VALUE

    /** What to do after hearing a position. */
    sealed interface Next {
        data object Listen : Next

        /** A usable position is in hand: stop after the settling time. */
        data object Settle : Next

        data object Stop : Next
    }

    fun hear(
        position: T,
        accuracyMeters: Float?,
        measuredNanos: Long,
        mock: Boolean,
    ): Next {
        // A position without an accuracy can't be compared or checked.
        if (measuredNanos < startedNanos || accuracyMeters == null) return Next.Listen
        // A mock is reported as one, never passed over for a real position.
        if (mock) {
            best = position
            return Next.Stop
        }
        if (accuracyMeters < accuracy) {
            best = position
            accuracy = accuracyMeters
        }
        return when {
            accuracy <= goal.goodMeters -> Next.Stop
            accuracy <= goal.usableMeters -> Next.Settle
            else -> Next.Listen
        }
    }
}

/**
 * Listens to every location source at its highest accuracy in one session and
 * returns the best new position, or null when none arrives in time. The caller
 * has checked for precise location access.
 */
internal suspend fun liveLocation(
    context: Context,
    goal: LocationGoal,
): Location? {
    val manager =
        context.getSystemService(Context.LOCATION_SERVICE) as? LocationManager
            ?: throw PluginException(PluginException.UNAVAILABLE)
    // The passive source only repeats what other apps ask for.
    val sources = manager.getProviders(true) - LocationManager.PASSIVE_PROVIDER
    if (sources.isEmpty()) throw PluginException(PluginException.PERMISSION_DENIED)
    return suspendCancellableCoroutine { LiveLocationSession(manager, sources, goal, it).start() }
}

private class LiveLocationSession(
    private val manager: LocationManager,
    private val sources: List<String>,
    private val goal: LocationGoal,
    private val continuation: CancellableContinuation<Location?>,
) : LocationListener {
    private val main = Handler(Looper.getMainLooper())
    private val best = BestLocation<Location>(goal, SystemClock.elapsedRealtimeNanos())
    private val finish = Runnable { stop() }
    private var settling = false

    fun start() {
        continuation.invokeOnCancellation { main.post { release() } }
        main.postDelayed(finish, goal.timeoutMs.toLong())
        try {
            sources.forEach(::listen)
        } catch (error: RuntimeException) {
            // Whatever went wrong, the sources that did start must stop.
            release()
            val code =
                if (error is SecurityException) PluginException.PERMISSION_DENIED else PluginException.UNAVAILABLE
            continuation.resumeWithException(PluginException(code))
        }
    }

    @SuppressLint("MissingPermission")
    private fun listen(source: String) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // Without a request, Android 12 and later treat every source but
            // GPS as balanced, and the fused source can leave satellites off.
            val request =
                LocationRequest
                    .Builder(INTERVAL_MS)
                    .setQuality(LocationRequest.QUALITY_HIGH_ACCURACY)
                    .setMinUpdateIntervalMillis(0)
                    .build()
            manager.requestLocationUpdates(source, request, main::post, this)
        } else {
            manager.requestLocationUpdates(source, 0L, 0f, this, Looper.getMainLooper())
        }
    }

    override fun onLocationChanged(location: Location) {
        if (!continuation.isActive) return
        val accuracy = if (location.hasAccuracy()) location.accuracy else null
        when (best.hear(location, accuracy, location.elapsedRealtimeNanos, isMock(location))) {
            BestLocation.Next.Listen -> Unit

            BestLocation.Next.Settle -> settle()

            BestLocation.Next.Stop -> stop()
        }
    }

    /** The first usable position starts the settling time; later ones don't restart it. */
    private fun settle() {
        if (settling) return
        settling = true
        main.postDelayed(finish, goal.settleMs.toLong())
    }

    private fun stop() {
        release()
        if (continuation.isActive) continuation.resume(best.best)
    }

    private fun release() {
        main.removeCallbacks(finish)
        manager.removeUpdates(this)
    }

    override fun onProviderEnabled(provider: String) = Unit

    /** Android 10 and earlier call this, and an interface without it crashes there. */
    override fun onProviderDisabled(provider: String) = Unit

    @Deprecated("Android 9 and earlier call this")
    override fun onStatusChanged(
        provider: String?,
        status: Int,
        extras: Bundle?,
    ) = Unit

    private companion object {
        const val INTERVAL_MS = 1_000L
    }
}

internal fun isMock(location: Location): Boolean =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        location.isMock
    } else {
        @Suppress("DEPRECATION")
        location.isFromMockProvider
    }
