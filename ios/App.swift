import UIKit
import LeptosKitBridge
#if canImport(LeptosKitAppShortcuts)
import LeptosKitAppShortcuts
#endif

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        configurationForConnecting session: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let configuration = UISceneConfiguration(name: "Main", sessionRole: session.role)
        configuration.delegateClass = SceneDelegate.self
        return configuration
    }

    func application(
        _ application: UIApplication,
        performActionFor shortcutItem: UIApplicationShortcutItem,
        completionHandler: @escaping (Bool) -> Void
    ) {
        #if canImport(LeptosKitAppShortcuts)
        AppShortcutsPlugin.noteLaunchIfPresent(id: shortcutItem.type)
        #endif
        completionHandler(true)
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private var links = PhoneLinks()

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options: UIScene.ConnectionOptions
    ) {
        guard let scene = scene as? UIWindowScene else { return }

        links = PhoneLinks(options)

        let window = UIWindow(windowScene: scene)
        installController(in: window)
        self.window = window
        window.makeKeyAndVisible()

        #if canImport(LeptosKitAppShortcuts)
        if let shortcut = options.shortcutItem {
            AppShortcutsPlugin.noteLaunchIfPresent(id: shortcut.type)
        }
        #endif
    }

    func scene(_ scene: UIScene, openURLContexts contexts: Set<UIOpenURLContext>) {
        for context in contexts { links.offer(context.url) }
    }

    func scene(_ scene: UIScene, continue userActivity: NSUserActivity) {
        if userActivity.activityType == NSUserActivityTypeBrowsingWeb,
           let url = userActivity.webpageURL, url.scheme == "https" {
            links.offer(url)
        }
    }

    func windowScene(
        _ windowScene: UIWindowScene,
        performActionFor shortcutItem: UIApplicationShortcutItem,
        completionHandler: @escaping (Bool) -> Void
    ) {
        #if canImport(LeptosKitAppShortcuts)
        AppShortcutsPlugin.noteLaunchIfPresent(id: shortcutItem.type)
        #endif
        completionHandler(true)
    }

    private func installController(in window: UIWindow) {
        do {
            window.rootViewController = try applicationController()
        } catch {
            let controller = UIViewController()
            let label = UILabel()
            label.text = error.localizedDescription
            label.numberOfLines = 0
            label.accessibilityIdentifier = "leptoskit-error"
            controller.view = label
            window.rootViewController = controller
        }
    }

    private func applicationController() throws -> LeptosKitApplicationController {
        guard let embedded = Bundle.main.url(forResource: "app", withExtension: "lkb"),
              let configuration = Bundle.main.url(
                  forResource: "codepush", withExtension: "json"
              ) else {
            throw CocoaError(.fileNoSuchFile)
        }

        // The first guest inherits any cold activation. Replacement guests
        // need a fresh stream because teardown cancels the previous receiver.
        var initial: PhoneLinks? = links
        return try LeptosKitApplicationController(
            embedded: Data(contentsOf: embedded), configuration: Data(contentsOf: configuration),
            register: { [weak self] bridge, dispatcher, context in
                try GeneratedPlugins.register(bridge, dispatcher, context)
                let inbox = initial ?? PhoneLinks()
                try dispatcher.register(inbox, on: bridge)
                self?.links = inbox
                initial = nil
            }
        )
    }

    func sceneDidDisconnect(_ scene: UIScene) {
        links.close()
        (window?.rootViewController as? LeptosKitApplicationController)?.close()
        window = nil
    }
}

/// First drain reports launch, even when empty. Later calls suspend until UIKit delivers a URL.
@MainActor
private final class PhoneLinks: NativePlugin {
    let name = "deep-link"
    let methods: [UInt32] = [0, 2, 3]
    private let urls = AsyncStream<Data>.makeStream(bufferingPolicy: .bufferingNewest(64))
    private var launch: Data?
    private var first = true

    init(_ options: UIScene.ConnectionOptions? = nil) {
        guard let options else { return }
        let universal = options.userActivities.first {
            $0.activityType == NSUserActivityTypeBrowsingWeb && $0.webpageURL?.scheme == "https"
        }?.webpageURL
        launch = (options.urlContexts.first?.url ?? universal).flatMap(Self.bytes)
    }

    private static func bytes(_ url: URL) -> Data? {
        let text = url.absoluteString
        guard text.hasPrefix("verily://") || text.hasPrefix("https://verily.fun/"),
              text.utf8.count <= 8192 else { return nil }
        return Data(text.utf8)
    }

    func offer(_ url: URL) {
        if let bytes = Self.bytes(url) { urls.continuation.yield(bytes) }
    }

    func invoke(method: UInt32, payload: NativeBuffer) async throws -> Data {
        if method == 2 || method == 3 {
            guard (1...1400).contains(payload.count),
                  let url = partnerCallback(method, try payload.utf8()) else { throw PluginError.invalidArgument }
            guard !Task.isCancelled, UIApplication.shared.applicationState == .active else {
                throw PluginError.cancelled
            }
            guard await UIApplication.shared.open(url) else { throw PluginError.unavailable }
            return Data()
        }
        guard method == 0, payload.count == 0 else { throw PluginError.invalidArgument }
        let url: Data
        if first {
            first = false
            guard let launch else { return Data(count: 12) }
            url = launch
            self.launch = nil
        } else {
            var receiver = urls.stream.makeAsyncIterator()
            guard let next = await receiver.next() else { throw PluginError.cancelled }
            url = next
        }
        // LeptosKit EVENTS: loss counter, count, length-prefixed Activation::Url.
        let size = UInt32(url.count)
        let header: [UInt32] = [0, 0, 1, 8 + size, 1, size]
        var reply = header.map(\.littleEndian).withUnsafeBytes { Data($0) }
        reply.append(url)
        return reply
    }

    func close() {
        urls.continuation.finish()
    }
}

// Keep the guest's exact spelling. An account decision (2) and a request's
// outcome (3) go only to an HTTPS page or a partner app's own scheme.
private func partnerCallback(_ method: UInt32, _ value: String) -> URL? {
    guard value.utf8.allSatisfy({ (33...126).contains($0) }),
          value.range(of: #"%(?:0.|1.|7[fF]|5[cC])"#, options: .regularExpression) == nil,
          let parts = URLComponents(string: value), let url = parts.url, url.absoluteString == value,
          let scheme = parts.scheme, let query = parts.percentEncodedQuery,
          parts.user == nil, parts.password == nil, parts.fragment == nil,
          !parts.path.split(separator: "/").contains(where: { $0 == "." || $0 == ".." }) else { return nil }
    if scheme == "https" {
        guard let host = parts.percentEncodedHost?.lowercased(), host != "verily.fun",
              parts.port == nil || parts.port == 443,
              host.range(of: #"^(?:[a-z0-9-]+\.)+[a-z]+$"#, options: .regularExpression) != nil,
              let suffix = host.split(separator: ".").last,
              !["local", "internal", "localhost"].contains(suffix) else { return nil }
    } else {
        guard parts.port == nil, value.hasPrefix(scheme + ":/"),
              scheme.range(of: #"^[a-z][a-z0-9-]*(?:\.[a-z0-9-]+){2,}$"#, options: .regularExpression) != nil,
              !["com.apple.", "com.android.", "com.google.android.", "fun.verily."].contains(where: scheme.hasPrefix)
        else { return nil }
    }
    let pattern: String
    switch method {
    case 2:
        pattern = #"(?:^|&)(?:code=vlc_[A-Za-z0-9_-]{32}|error=access_denied)(?:&state=[A-Za-z0-9*_.%+-]{1,768})?$"#
    case 3:
        pattern = #"(?:^|&)request_id=[0-9a-f-]{36}(?:&state=[A-Za-z0-9*_.%+-]{1,768})?&"#
            + #"(?:code=[A-Za-z0-9_-]{43}|status=declined)$"#
    default: return nil
    }
    return query.range(of: pattern, options: .regularExpression) == nil ? nil : url
}
