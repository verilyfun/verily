// Standalone macOS checks. Compile with CameraOperation and Evidence*.swift except EvidenceViewer.
import AVFoundation
import ImageIO
import LeptosKitBridge
import UniformTypeIdentifiers

/// Intercept every request, including any unexpected attempt to follow a redirect.
private final class FixtureProtocol: URLProtocol, @unchecked Sendable {
    override static func canInit(with request: URLRequest) -> Bool { true }
    override static func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let url = request.url!
        precondition(request.value(forHTTPHeaderField: "Cache-Control") == "no-store")
        precondition(request.value(forHTTPHeaderField: "Accept-Encoding") == "identity")
        var headers = ["Content-Type": "image/png", "x-amz-version-id": "v1", "Content-Length": "4"]
        var status = 200
        switch url.deletingPathExtension().lastPathComponent {
        case "ok": break
        case "empty": headers["Content-Length"] = "0"
        case "large": headers["Content-Length"] = String(ReviewLink.byteLimit + 1)
        case "partial": headers["Content-Length"] = "5"
        case "type": headers["Content-Type"] = "video/mp4"
        case "version": headers["x-amz-version-id"] = "v2"
        case "redirect":
            let destination = url.deletingLastPathComponent().appendingPathComponent("forbidden.png")
            headers["Location"] = destination.absoluteString
            let response = HTTPURLResponse(url: url, statusCode: 302, httpVersion: nil, headerFields: headers)!
            client?.urlProtocol(self, wasRedirectedTo: URLRequest(url: destination), redirectResponse: response)
            return
        case "expired": status = 403
        case "hang": return
        default: preconditionFailure("Unexpected request")
        }
        let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: headers)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data([1, 2]))
        client?.urlProtocol(self, didLoad: Data([3, 4]))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

@main
@MainActor
struct EvidenceTests {
    static func main() async throws {
        try localRequests()
        try remoteRequests()
        try await transfer()
        try await media()
        try await recording()
        try await lifecycle()
        print("PASS evidence wire, registry, signed links, offline transfer, decode, dismissal, expiry and cleanup")
    }

    static func string(_ value: String) -> Data {
        withUnsafeBytes(of: UInt32(value.utf8.count).littleEndian) { Data($0) } + Data(value.utf8)
    }

    static func localRequests() throws {
        let file = CaptureFile(url: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        let identifier = UUID().uuidString
        let payload = string(identifier)
        func read(_ data: Data) throws -> EvidenceRequest {
            try EvidenceRequest(method: 10, data: data) { $0 == identifier ? (file, "video/quicktime") : nil }
        }
        guard case .local(let result, .video) = try read(payload), result === file else { preconditionFailure() }
        for bad in [string(UUID().uuidString), string(file.url.path), string(""), Data([1, 0, 0, 0, 255]),
                    payload.dropLast(), payload + [0], Data([255, 255, 255, 255])] {
            do {
                _ = try read(bad)
                preconditionFailure("Accepted invalid capture")
            } catch PluginError.invalidArgument {}
        }
    }

    static func signedURL(_ name: String = "ok") -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        let stamp = formatter.string(from: Date().addingTimeInterval(-2))
        return "https://s3.us-west-004.backblazeb2.com/test/action-evidence/a/b/c/\(name).png?"
            + "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date=\(stamp)&X-Amz-Expires=300"
            + "&X-Amz-Credential=example%2F\(stamp.prefix(8))%2Fus-west-004%2Fs3%2Faws4_request"
            + "&X-Amz-SignedHeaders=host&versionId=v1&X-Amz-Signature=" + String(repeating: "a", count: 64)
    }

    static var expiry: UInt64 { UInt64(Date().addingTimeInterval(240).timeIntervalSince1970 * 1000) }

    static func remoteRequests() throws {
        let url = signedURL()
        let deadline = expiry
        func wire(_ value: String, _ kind: UInt8 = 0, _ end: UInt64 = deadline) -> Data {
            string(value) + [kind, 0, 0, 0] + withUnsafeBytes(of: end.littleEndian) { Data($0) }
        }
        func read(_ data: Data) throws -> ReviewLink {
            let request = try EvidenceRequest(method: 11, data: data) { _ in preconditionFailure() }
            guard case .remote(let link) = request else { preconditionFailure() }
            return link
        }
        for kind in [EvidenceKind.photo, .video, .audio] {
            let decoded = try read(wire(url, UInt8(kind.rawValue)))
            precondition(decoded.kind == kind && decoded.url.absoluteString == url)
            precondition(decoded.expires == Date(timeIntervalSince1970: Double(deadline) / 1000))
        }
        let unsigned = "http://127.0.0.1:8184/_verily/local-evidence/action-evidence/a/b/c/file.png?versionId=v1"
        let expiring = unsigned + "&expires=\(deadline)"
        let local = expiring + "&signature=-_" + String(repeating: "a", count: 41)
        var bad = [wire(url, 3), wire(url, 0, 0), wire(url, 0, .max), wire(url).dropLast(), wire(url) + [0],
                   wire(url + "&versionId=v2"), wire(url + "#fragment"), wire(String(url.dropLast())),
                   wire(unsigned), wire(expiring), wire(local, 0, deadline + 1), wire(String(local.dropLast())),
                   wire(String(local.dropLast()) + "="), wire(local + "&expires=\(deadline)")]
        #if DEBUG
        _ = try read(wire(local))
        #else
        bad.append(wire(local))
        #endif
        bad.append(wire(local.replacingOccurrences(of: "/a/", with: "/../")))
        for (before, after) in [
            ("https:", "http:"), ("https:", "file:"), ("//", "//user@"), ("b2.com", "b2.com.invalid"),
            ("b2.com", "b2.com:8080"), ("b2.com", "example.net"), ("/a/", "/%2e%2e/"),
            ("versionId=v1", "versionId="), ("versionId=v1", "versionId=null"), ("versionId=v1&", ""),
            ("X-Amz-Signature", "unsigned"), ("Expires=300", "Expires=1"), ("SHA256", "SHA1"),
            (".png", ".m3u8"), ("s3.", "%733."), ("action-evidence", "evidence")
        ] {
            bad.append(wire(url.replacingOccurrences(of: before, with: after)))
        }
        for payload in bad {
            do {
                _ = try read(payload)
                preconditionFailure("Accepted invalid review request")
            } catch PluginError.invalidArgument {}
        }
    }

    static func transfer() async throws {
        func fetch(_ name: String) async throws -> CaptureFile {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [FixtureProtocol.self]
            let link = try ReviewLink(signedURL(name), kind: .photo, milliseconds: expiry)
            return try await link.download(config: config)
        }
        let path: URL
        do {
            let file = try await fetch("ok")
            path = file.url
            let bytes = try Data(contentsOf: path)
            let info = try FileManager.default.attributesOfItem(atPath: path.path)
            precondition(info[.posixPermissions] as? Int == 0o600 && bytes == Data([1, 2, 3, 4]))
        }
        precondition(!FileManager.default.fileExists(atPath: path.path))
        for name in ["empty", "large", "partial", "type", "version", "redirect", "expired"] {
            let start = ContinuousClock.now
            do {
                _ = try await fetch(name)
                preconditionFailure("Accepted invalid response")
            } catch PluginError.native {}
            precondition(start.duration(to: .now) < .seconds(5))
        }
        let task = Task { try await fetch("hang") }
        try await Task.sleep(for: .milliseconds(30))
        task.cancel()
        do {
            _ = try await task.value
            preconditionFailure("Cancelled download succeeded")
        } catch PluginError.native {} catch is CancellationError {}
    }

    static func media() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".png")
        defer { try? FileManager.default.removeItem(at: url) }
        let context = CGContext(
            data: nil, width: 8, height: 6, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
        )!
        let destination = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil)!
        CGImageDestinationAddImage(destination, context.makeImage()!, nil)
        precondition(CGImageDestinationFinalize(destination))
        let original = try Data(contentsOf: url)
        let photo = try await EvidenceMedia.photo(url)
        let after = try Data(contentsOf: url)
        precondition(photo.width == 8 && photo.height == 6 && original == after)
        try Data([0, 1]).write(to: url)
        do {
            _ = try await EvidenceMedia.photo(url)
            preconditionFailure("Decoded corrupt photo")
        } catch PluginError.native {}
    }

    static func recording() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".wav")
        defer { try? FileManager.default.removeItem(at: url) }
        do {
            let format = AVAudioFormat(standardFormatWithSampleRate: 44_100, channels: 1)!
            let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 4_410)!
            buffer.frameLength = buffer.frameCapacity
            buffer.floatChannelData![0].initialize(repeating: 0, count: Int(buffer.frameLength))
            let audio = try AVAudioFile(forWriting: url, settings: format.settings)
            try audio.write(from: buffer)
        }
        let recording = try await EvidenceMedia.recording(url, kind: .audio)
        precondition(recording.referenceRestrictions == .forbidAll)
        do {
            _ = try await EvidenceMedia.recording(url, kind: .video)
            preconditionFailure("Accepted audio as video")
        } catch PluginError.native {}
    }

    static func lifecycle() async throws {
        var cleanups = 0
        for viewed in [false, true] {
            let session = EvidenceSession(deadline: Date().addingTimeInterval(10))
            let result = try await session.run(open: {
                if viewed { session.displayed() }
                session.finish()
                session.displayed()
                session.finish(.cancelled)
            }, cleanup: { cleanups += 1 })
            precondition(result == Data([viewed ? 1 : 0]))
        }
        for cancel in [false, true] {
            let session = EvidenceSession(deadline: Date().addingTimeInterval(cancel ? 20 : 0.05))
            let (opened, signal) = AsyncStream<Void>.makeStream()
            let task = Task {
                try await session.run(open: {
                    session.displayed()
                    signal.finish()
                }, cleanup: { cleanups += 1 })
            }
            for await _ in opened {}
            if cancel { task.cancel() }
            do {
                _ = try await task.value
                preconditionFailure("Interrupted viewer returned success")
            } catch PluginError.cancelled {}
        }
        precondition(cleanups == 4)
        let closed = EvidenceSession(deadline: Date().addingTimeInterval(10))
        do {
            _ = try await closed.run(open: {
                closed.displayed()
                closed.finish(.cancelled)
                closed.finish()
            }, cleanup: { cleanups += 1 })
            preconditionFailure("Host close reported a view")
        } catch PluginError.cancelled {}
        precondition(cleanups == 5)
    }
}
