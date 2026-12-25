package `fun`.verily.app

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.window.OnBackInvokedDispatcher
import androidx.activity.ComponentActivity
import dev.leptoskit.bridge.NativeActivityResult
import dev.leptoskit.bridge.NativeActivityResultBroker
import dev.leptoskit.bridge.NativeActivityResultHost
import dev.leptoskit.bridge.NativePermissionBroker
import dev.leptoskit.bridge.NativePermissionHost
import dev.leptoskit.bridge.NativePlugin
import dev.leptoskit.bridge.PluginException
import dev.leptoskit.mobile.GeneratedPlugins
import dev.leptoskit.mobile.LeptosKitApplicationView
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ReceiveChannel
import java.net.URI
import java.net.URISyntaxException
import java.nio.ByteBuffer
import java.nio.ByteOrder

class MainActivity :
    ComponentActivity(),
    NativePermissionHost,
    NativeActivityResultHost {
    private var content: LeptosKitApplicationView? = null
    private val requests = NativeRequests(this)
    private val links = Channel<ByteArray>(64, BufferOverflow.DROP_OLDEST)

    override suspend fun requestNativePermissions(permissions: Array<String>): IntArray = requests.permissions.request(permissions)

    override suspend fun launchPluginActivity(intent: Intent): NativeActivityResult = requests.activityResults.launch(intent)

    @Deprecated("Android platform callback; delegated to the owned activity-result broker")
    override fun onActivityResult(
        requestCode: Int,
        resultCode: Int,
        data: Intent?,
    ) {
        super.onActivityResult(requestCode, resultCode, data)
        requests.activityResults.onResult(requestCode, resultCode, data)
    }

    @Deprecated("Android platform callback; delegated to the owned permission broker")
    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        requests.permissions.onResult(requestCode, permissions, grantResults)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requests.restoreState(savedInstanceState)
        val launch = if (savedInstanceState == null) phoneLink(intent) else null
        content = applicationView(this, launch, links)
        setContentView(content)
        noteAppShortcutLaunch(intent)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            // Android 13 and later deliver Back only here: the manifest opts in
            // with enableOnBackInvokedCallback, and Android 16 requires it.
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
                offerSystemBack()
            }
        }
    }

    @Deprecated("Android 12 and earlier deliver Back here; later versions use the callback registered in onCreate")
    override fun onBackPressed() = offerSystemBack()

    /**
     * Offers Back to the app's file router first, and leaves only when it has
     * nothing to go back to. The router answers from the guest thread, a moment
     * later. Only it knows whether it can go back, so the Back callback stays
     * registered and Android never previews going home; a Back that arrives
     * while the router is still answering the last one waits its turn.
     */
    private fun offerSystemBack() {
        val view = content ?: return leave()

        view.offerSystemBack { wentBack -> if (!wentBack) leave() }
    }

    /** Does what Back does when nothing handles it: finishes, or moves a root task to the back. */
    private fun leave() {
        if (isFinishing || isDestroyed) return

        @Suppress("DEPRECATION")
        super.onBackPressed()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        noteAppShortcutLaunch(intent)
        phoneLink(intent)?.let { links.trySend(it) }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        requests.saveState(outState)
        super.onSaveInstanceState(outState)
    }

    override fun onResume() {
        super.onResume()
        requests.setActive(true)
    }

    override fun onPause() {
        requests.setActive(false)
        super.onPause()
    }

    override fun onDestroy() {
        requests.close()
        content?.close()
        links.cancel()
        content = null
        super.onDestroy()
    }
}

private class NativeRequests(
    private val activity: Activity,
) {
    val permissions by lazy { NativePermissionBroker(activity) }
    val activityResults by lazy { NativeActivityResultBroker(activity) }

    fun restoreState(state: Bundle?) {
        permissions.restoreState(state)
        activityResults.restoreState(state)
    }

    fun saveState(state: Bundle) {
        permissions.saveState(state)
        activityResults.saveState(state)
    }

    fun setActive(active: Boolean) {
        permissions.setActive(active)
        activityResults.setActive(active)
    }

    fun close() {
        permissions.close()
        activityResults.close()
    }
}

private fun applicationView(
    activity: Activity,
    launch: ByteArray?,
    links: ReceiveChannel<ByteArray>,
): LeptosKitApplicationView {
    val embedded = activity.assets.open("app.lkb").use { it.readBytes() }
    val configuration = activity.assets.open("codepush.json").use { it.readBytes() }

    var initial = launch
    return LeptosKitApplicationView(activity, embedded, configuration) { bridge, dispatcher ->
        GeneratedPlugins.register(activity, bridge, dispatcher)
        dispatcher.register(bridge, PhoneLinks(activity, initial, links))
        initial = null
    }
}

private fun noteAppShortcutLaunch(intent: Intent?) {
    // Soft-resolve so apps that omit `app-shortcuts` still compile.
    try {
        val plugin =
            Class.forName("dev.leptoskit.plugins.appshortcuts.AppShortcutsPlugin")
        plugin.getMethod("noteLaunchIfPresent", Intent::class.java).invoke(null, intent)
    } catch (_: ClassNotFoundException) {
    } catch (_: ReflectiveOperationException) {
    }
}

private fun phoneLink(intent: Intent?): ByteArray? {
    if (intent?.action != Intent.ACTION_VIEW) return null
    if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return null
    val url = intent.dataString ?: return null
    if (url.length > 8192 || !(url.startsWith("verily://") || url.startsWith("https://verily.fun/"))) return null
    return url.toByteArray(Charsets.UTF_8).takeIf { it.size <= 8192 }
}

/** First drain reports launch, even when empty. Later calls sleep until onNewIntent. */
private class PhoneLinks(
    private val activity: Activity,
    private var launch: ByteArray?,
    private val urls: ReceiveChannel<ByteArray>,
) : NativePlugin {
    override val name = "deep-link"
    override val methods = intArrayOf(0, 2, 3)
    private var first = true

    override suspend fun invoke(
        method: Int,
        payload: ByteBuffer,
    ): ByteArray {
        if (method == 2 || method == 3) {
            if (payload.remaining() !in 1..1400) throw PluginException(PluginException.INVALID_ARGUMENT)
            val value = Charsets.US_ASCII.decode(payload).toString()
            if (!partnerCallback(method, value)) throw PluginException(PluginException.INVALID_ARGUMENT)
            if (!activity.hasWindowFocus() || activity.isFinishing || activity.isDestroyed) {
                throw PluginException(PluginException.CANCELLED)
            }
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(value)).addCategory(Intent.CATEGORY_BROWSABLE)
            try {
                activity.startActivity(intent)
            } catch (_: ActivityNotFoundException) {
                throw PluginException(PluginException.UNAVAILABLE)
            } catch (_: SecurityException) {
                throw PluginException(PluginException.PERMISSION_DENIED)
            }
            return byteArrayOf()
        }
        if (method != 0 || payload.hasRemaining()) throw PluginException(PluginException.INVALID_ARGUMENT)
        val url =
            if (first) {
                first = false
                launch.also { launch = null } ?: return ByteArray(12)
            } else {
                urls.receive()
            }
        // LeptosKit EVENTS: loss counter, count, length-prefixed Activation::Url.
        return ByteBuffer
            .allocate(24 + url.size)
            .order(ByteOrder.LITTLE_ENDIAN)
            .putLong(0L)
            .putInt(1)
            .putInt(8 + url.size)
            .putInt(1)
            .putInt(url.size)
            .put(url)
            .array()
    }
}

// The guest binds the exact registration and decision. Independently constrain
// each method at the OS boundary. Never interpret an intent URI or extras.
private fun partnerCallback(
    method: Int,
    value: String,
): Boolean {
    if (value.any { it.code !in 33..126 } || Regex("""%(?:0.|1.|7[fF]|5[cC])""").containsMatchIn(value)) return false
    val uri =
        try {
            URI(value)
        } catch (_: URISyntaxException) {
            return false
        }
    if (uri.rawFragment != null || uri.rawUserInfo != null || uri.normalize() != uri) return false
    val query = uri.rawQuery ?: return false
    val web = uri.scheme == "https"
    if (web) {
        val host = uri.host?.lowercase() ?: return false
        if (uri.port !in listOf(-1, 443) || host == "verily.fun" || !host.contains('.')) return false
        val suffix = host.substringAfterLast('.')
        if (!suffix.matches(Regex("[a-z]+")) || suffix in listOf("local", "internal", "localhost")) return false
    } else {
        val scheme = uri.scheme ?: return false
        if (!scheme.matches(Regex("""[a-z][a-z0-9-]*(?:\.[a-z0-9-]+){2,}"""))) return false
        if (listOf("com.apple.", "com.android.", "com.google.android.", "fun.verily.").any(scheme::startsWith)) return false
        if (uri.rawAuthority != null && (uri.host == null || uri.port != -1)) return false
    }
    val pattern =
        when (method) {
            2 -> {
                """(?:^|&)(?:code=vlc_[A-Za-z0-9_-]{32}|error=access_denied)(?:&state=[A-Za-z0-9*_.%+-]{1,768})?$"""
            }

            3 -> {
                """(?:^|&)request_id=[0-9a-f-]{36}(?:&state=[A-Za-z0-9*_.%+-]{1,768})?&""" +
                    """(?:code=[A-Za-z0-9_-]{43}|status=declined)$"""
            }

            else -> {
                return false
            }
        }
    return Regex(pattern).containsMatchIn(query)
}
