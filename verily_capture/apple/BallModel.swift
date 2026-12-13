import CryptoKit
import Foundation
import LeptosKitBridge

/// The only network input to ball coaching is the public model, pinned as on Android.
struct BallModel: Sendable {
    static let efficientDet = BallModel(
        length: 4_602_795, sha256: "0720bf247bd76e6594ea28fa9c6f7c5242be774818997dbbeffc4da460c723bb"
    )
    private static let source = "https://storage.googleapis.com/mediapipe-models/"
        + "object_detector/efficientdet_lite0/int8/1/efficientdet_lite0.tflite"
    let length: Int
    let sha256: String

    func load(cache: URL = .cachesDirectory, config: URLSessionConfiguration = .ephemeral) async throws -> URL {
        try Task.checkCancellation()
        let file = cache.appendingPathComponent(sha256)
        if FileManager.default.fileExists(atPath: file.path) {
            let handle = try FileHandle(forReadingFrom: file)
            defer { try? handle.close() }
            guard let bytes = try handle.read(upToCount: length + 1), verified(bytes) else {
                try FileManager.default.removeItem(at: file)
                throw PluginError.unavailable
            }
        } else {
            let bytes = try await download(config)
            try Task.checkCancellation()
            guard verified(bytes) else { throw PluginError.unavailable }
            try bytes.write(to: file, options: .atomic)
        }
        try Task.checkCancellation()
        return file
    }

    private func verified(_ bytes: Data) -> Bool {
        bytes.count == length && SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined() == sha256
    }

    private func download(_ config: URLSessionConfiguration) async throws -> Data {
        guard let url = URL(string: Self.source) else { throw PluginError.unavailable }
        config.urlCache = nil
        config.urlCredentialStorage = nil
        config.httpCookieStorage = nil
        config.timeoutIntervalForRequest = 5
        config.timeoutIntervalForResource = 15
        let session = URLSession(configuration: config)
        defer { session.invalidateAndCancel() }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.setValue("Verily", forHTTPHeaderField: "User-Agent")
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        let (stream, response) = try await session.bytes(for: request, delegate: NoModelRedirects())
        guard let http = response as? HTTPURLResponse, http.statusCode == 200, http.url == url,
              http.expectedContentLength == -1 || http.expectedContentLength == length,
              http.value(forHTTPHeaderField: "Content-Encoding")?.lowercased() ?? "identity" == "identity"
        else { throw PluginError.unavailable }
        var bytes = Data(capacity: length)
        for try await byte in stream {
            guard bytes.count < length else { throw PluginError.unavailable }
            if bytes.count.isMultiple(of: 64 * 1024) { try Task.checkCancellation() }
            bytes.append(byte)
        }
        return bytes
    }
}

private final class NoModelRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}
