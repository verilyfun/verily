import Foundation
import LeptosKitBridge

extension ReviewLink {
    /// The largest file the server accepts: `MAX_BYTES` in `verily_verification::evidence`.
    static let byteLimit = 150 * 1024 * 1024

    func accepts(_ response: URLResponse?) -> Bool {
        guard let http = response as? HTTPURLResponse, http.statusCode == 200, http.url == url,
              let mime = http.mimeType, EvidenceKind(mime: mime) == kind,
              http.expectedContentLength == -1 || (1...Self.byteLimit).contains(Int(http.expectedContentLength)),
              http.value(forHTTPHeaderField: "Content-Encoding")?.lowercased() ?? "identity" == "identity",
              expires > Date() else { return false }
        return url.scheme == "http" || http.value(forHTTPHeaderField: "x-amz-version-id") == version
    }

    func download(config: URLSessionConfiguration = .ephemeral) async throws -> CaptureFile {
        try Task.checkCancellation()
        guard expires > Date() else { throw PluginError.cancelled }
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString).appendingPathExtension(url.pathExtension)
        try Data().write(to: destination, options: [.withoutOverwriting, .completeFileProtection])
        let file = CaptureFile(url: destination)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: destination.path)
        let handle = try FileHandle(forWritingTo: destination)
        defer { try? handle.close() }

        config.urlCache = nil
        config.urlCredentialStorage = nil
        config.httpCookieStorage = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 15
        config.timeoutIntervalForResource = min(60, max(1, expires.timeIntervalSinceNow))
        let session = URLSession(configuration: config)
        defer { session.invalidateAndCancel() }
        var request = URLRequest(url: url)
        request.setValue("Verily", forHTTPHeaderField: "User-Agent")
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        let task = session.dataTask(with: request)
        try await receive(task, output: handle)
        try Task.checkCancellation()
        return file
    }

    // Serialize installing the delegate and cancelling the task. A cancellation
    // before installation would otherwise lose the only completion callback.
    @MainActor
    private func receive(_ task: URLSessionDataTask, output: FileHandle) async throws {
        try Task.checkCancellation()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { reply in
                task.delegate = EvidenceDownload(link: self, output: output, reply: reply)
                task.resume()
            }
        } onCancel: {
            Task { @MainActor in task.cancel() }
        }
    }
}

/// URLSession's serial delegate queue streams to one protected file. Never hand a URL to AVFoundation.
private final class EvidenceDownload: NSObject, URLSessionDataDelegate {
    let link: ReviewLink
    let output: FileHandle
    let reply: CheckedContinuation<Void, Error>

    init(link: ReviewLink, output: FileHandle, reply: CheckedContinuation<Void, Error>) {
        self.link = link
        self.output = output
        self.reply = reply
    }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        task.cancel()
        completionHandler(nil)
    }

    func urlSession(
        _ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
        completionHandler: @escaping @Sendable (URLSession.ResponseDisposition) -> Void
    ) {
        completionHandler(link.accepts(response) ? .allow : .cancel)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        do {
            guard link.expires > Date(), try output.offset() + UInt64(data.count) <= ReviewLink.byteLimit else {
                throw PluginError.tooLarge
            }
            try output.write(contentsOf: data)
        } catch {
            try? output.close()
            dataTask.cancel()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard error == nil, let response = task.response, link.accepts(response),
              let size = try? output.offset(), size > 0,
              response.expectedContentLength == -1 || response.expectedContentLength == size else {
            reply.resume(throwing: PluginError.native)
            return
        }
        reply.resume()
    }
}
