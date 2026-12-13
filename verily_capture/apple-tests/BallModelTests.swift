import AVFoundation
import CryptoKit
import LeptosKitBridge

private class ModelTransfer: URLProtocol, @unchecked Sendable {
    var status: Int { 200 }
    override static func canInit(with request: URLRequest) -> Bool { true }
    override static func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let url = request.url!
        precondition(url.absoluteString == "https://storage.googleapis.com/mediapipe-models/"
                     + "object_detector/efficientdet_lite0/int8/1/efficientdet_lite0.tflite")
        precondition(request.httpMethod == "GET" && request.httpBody == nil)
        precondition(request.value(forHTTPHeaderField: "User-Agent") == "Verily")
        precondition(request.value(forHTTPHeaderField: "Cache-Control") == "no-store")
        precondition(request.value(forHTTPHeaderField: "Accept-Encoding") == "identity")
        precondition(request.value(forHTTPHeaderField: "Cookie") == nil)
        precondition(request.value(forHTTPHeaderField: "Authorization") == nil)
        let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data([1, 2]))
        client?.urlProtocol(self, didLoad: Data([3]))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

private final class MissingModel: ModelTransfer, @unchecked Sendable {
    override var status: Int { 404 }
}

extension CameraOperationTests {
    static func ballModels() async throws {
        let cache = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: cache, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: cache) }
        let bytes = Data([1, 2, 3])
        let digest = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        let model = BallModel(length: bytes.count, sha256: digest)
        let pin = BallModel.efficientDet
        precondition(pin.length == 4_602_795)
        precondition(pin.sha256 == "0720bf247bd76e6594ea28fa9c6f7c5242be774818997dbbeffc4da460c723bb")
        func offline(_ transfer: ModelTransfer.Type = ModelTransfer.self) -> URLSessionConfiguration {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [transfer]
            return config
        }
        do {
            _ = try await model.load(cache: cache, config: offline(MissingModel.self))
            preconditionFailure("Accepted a 404 with matching bytes")
        } catch PluginError.unavailable {}
        for invalid in [pin, BallModel(length: 2, sha256: digest), BallModel(length: 3, sha256: pin.sha256)] {
            do {
                _ = try await invalid.load(cache: cache, config: offline())
                preconditionFailure("Accepted missing, oversized or unpinned model")
            } catch PluginError.unavailable {}
            precondition(!FileManager.default.fileExists(atPath: cache.appendingPathComponent(invalid.sha256).path))
        }
        let file = try await model.load(cache: cache, config: offline())
        let stored = try Data(contentsOf: file)
        precondition(stored == bytes && file.lastPathComponent == digest)
        let hit = try await model.load(cache: cache, config: offline(MissingModel.self))
        precondition(hit == file)
        let cancelled = Task { try await model.load(cache: cache, config: offline()) }
        cancelled.cancel()
        do {
            _ = try await cancelled.value
            preconditionFailure("Cancelled model load succeeded")
        } catch is CancellationError {}
        for bad in [Data(), Data([0, 2, 3]), bytes + [4]] {
            try bad.write(to: file)
            do {
                _ = try await model.load(cache: cache, config: offline())
                preconditionFailure("Read corrupt cache")
            } catch PluginError.unavailable {}
            precondition(!FileManager.default.fileExists(atPath: file.path))
        }
    }
}
