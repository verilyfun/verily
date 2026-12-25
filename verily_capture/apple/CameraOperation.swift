import AVFoundation
import CryptoKit
import Foundation
import LeptosKitBridge

enum CameraRequest: Equatable {
    enum Facing: UInt32 {
        case back, front
    }

    case photo(Facing)
    case video(Facing, seconds: UInt32, sessionID: UInt32, audio: Bool)
    case stop
    case scan

    init(method: UInt32, data: Data) throws {
        func word(_ index: Int) -> UInt32 {
            data.withUnsafeBytes { UInt32(littleEndian: $0.loadUnaligned(fromByteOffset: 4 * index, as: UInt32.self)) }
        }
        switch (method, data.count) {
        case (0, 4):
            guard let facing = Facing(rawValue: word(0)) else { throw PluginError.invalidArgument }
            self = .photo(facing)
        case (1, 16):
            guard let facing = Facing(rawValue: word(0)), (1...300).contains(word(1)), word(3) <= 1 else {
                throw PluginError.invalidArgument
            }
            self = .video(facing, seconds: word(1), sessionID: word(2), audio: word(3) == 1)
        case (2, 0): self = .stop
        case (5, 0): self = .scan
        default: throw PluginError.invalidArgument
        }
    }

    var needsMicrophone: Bool {
        if case .video(_, _, _, true) = self { return true }
        return false
    }

    var usesVisionPose: Bool {
        if case .video(_, _, 1, _) = self { return true }
        return tracksBall
    }

    var tracksBall: Bool {
        if case .video(_, _, 2, _) = self { return true }
        return false
    }

    @MainActor
    func authorize(using request: (AVMediaType) async -> Bool) async throws {
        for type in needsMicrophone ? [AVMediaType.video, .audio] : [.video] {
            try Task.checkCancellation()
            guard await request(type) else { throw PluginError.permissionDenied }
        }
    }
}

/// The delegate, pending reply and registry share ownership. Late callbacks
/// after cancellation cannot leave a file behind or register it with a new call.
final class CaptureFile: Sendable {
    let url: URL

    init(url: URL) {
        self.url = url
    }

    func digest() async throws -> (sha: String, count: Int64) {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var hash = SHA256()
        var size: Int64 = 0
        while let chunk = try handle.read(upToCount: 256 * 1024), !chunk.isEmpty {
            guard !Task.isCancelled else { throw PluginError.cancelled }
            hash.update(data: chunk)
            size += Int64(chunk.count)
        }
        guard size > 0 else { throw PluginError.native }
        return (hash.finalize().map { String(format: "%02x", $0) }.joined(), size)
    }

    deinit {
        try? FileManager.default.removeItem(at: url)
    }
}

enum CameraResult: Sendable {
    case started
    case code(String)
    case media(CaptureFile, mime: String, milliseconds: UInt32)
}

@MainActor
protocol CameraDriver: AnyObject {
    func open(_ request: CameraRequest, operation: CameraOperation)
    func stopRecording()
    func close()
}

/// One request owns the camera until its last reply. A movie has two
/// replies: didStartRecording acknowledges start, and stop consumes the
/// finalized movie even when the duration limit fired first.
@MainActor
final class CameraOperation {
    private enum Phase {
        case idle
        case opening(CameraRequest)
        case recording(pose: Result<Data, PluginError>)
        case stopping
        case ready(CameraResult)
        case closed
    }

    private let driver: CameraDriver
    private let openingTimeout: Duration
    private let onClose: () -> Void
    private var pending: CheckedContinuation<CameraResult, Error>?
    private var timeout: Task<Void, Never>?
    private var phase = Phase.idle
    /// Whether something else took the camera before Stop asked for the movie.
    private(set) var lostRecording = false
    /// Whether the movie ended by itself, at its longest or its largest. From
    /// then on it needs neither the screen nor the camera.
    private(set) var reachedLimit = false
    /// By when the app has asked for the movie, counted from its first frame.
    private var deadline = ContinuousClock.now

    init(driver: CameraDriver, openingTimeout: Duration = .seconds(60), onClose: @escaping () -> Void) {
        self.driver = driver
        self.openingTimeout = openingTimeout
        self.onClose = onClose
    }

    func invoke(_ request: CameraRequest) async throws -> CameraResult {
        switch (phase, request) {
        case (.closed, _): throw PluginError.cancelled
        case (.idle, .stop): throw PluginError.invalidArgument
        case (.idle, _): phase = .opening(request)
        case (.recording, .stop): phase = .stopping
        case (.ready(let result), .stop):
            close()
            return result
        default: throw PluginError.busy
        }

        guard !Task.isCancelled else {
            close()
            throw PluginError.cancelled
        }
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { reply in
                pending = reply
                if request == .stop {
                    expire(after: .seconds(10))
                    driver.stopRecording()
                } else {
                    expire(after: openingTimeout)
                    driver.open(request, operation: self)
                }
            }
        } onCancel: {
            Task { @MainActor in self.fail(.cancelled) }
        }
    }

    func started(poseEnabled: Bool = false) {
        guard case .opening(let request) = phase, case .video(_, let seconds, _, _) = request,
              let reply = pending else { return }
        phase = .recording(pose: poseEnabled && request.usesVisionPose ? .success(Data()) : .failure(.unavailable))
        pending = nil
        let longest = Duration.seconds(seconds + 10)
        deadline = ContinuousClock.now.advanced(by: longest)
        expire(after: longest)
        reply.resume(returning: .started)
    }

    // Only the current recording owns a frame. Dropping the phase also
    // drops any unread result, including when the movie ends on its own.
    func publishPose(_ frame: Result<Data, PluginError>) {
        guard case .recording(.success) = phase else { return }
        phase = .recording(pose: frame)
    }

    static func pollPose(_ payload: Data, from camera: CameraOperation?) async throws -> Data {
        guard payload.isEmpty else { throw PluginError.invalidArgument }
        guard let camera, case .recording(let pose) = camera.phase else { throw PluginError.unavailable }
        if try pose.get().isEmpty {
            do {
                try await Task.sleep(for: .milliseconds(70))
            } catch {
                throw PluginError.cancelled
            }
        }
        guard !Task.isCancelled, case .recording(let latest) = camera.phase else { throw PluginError.cancelled }
        let data = try latest.get()
        camera.phase = .recording(pose: .success(Data()))
        return data
    }

    /// How long a movie that ended by itself waits for Stop. The app isn't told
    /// that it ended, for example at the size limit, so its clock runs on.
    static func keepFinished(until deadline: ContinuousClock.Instant, now: ContinuousClock.Instant) -> Duration {
        max(.seconds(30), now.duration(to: deadline))
    }

    /// The movie ended by itself. Its file is still to be read.
    func reachLimit() {
        switch phase {
        case .recording, .stopping: reachedLimit = true
        default: break
        }
    }

    func finish(_ result: CameraResult) {
        switch (phase, result) {
        case (.recording, .media) where reachedLimit:
            phase = .ready(result)
            expire(after: Self.keepFinished(until: deadline, now: ContinuousClock.now))
        case (.stopping, .media), (.opening(.photo), .media), (.opening(.scan), .code):
            pending?.resume(returning: result)
            close()
        case (.ready, _), (.closed, _): break
        default: fail(.native)
        }
    }

    /// Something else took the screen or the camera. A movie that had already
    /// ended by itself is kept.
    func interrupt(_ error: PluginError) {
        if !reachedLimit { fail(error) }
    }

    func fail(_ error: PluginError) {
        switch (phase, error) {
        case (.closed, _): return
        case (.recording, .cancelled), (.ready, .cancelled): lostRecording = true
        default: break
        }
        pending?.resume(throwing: error)
        close()
    }

    private func close() {
        phase = .closed
        pending = nil
        timeout?.cancel()
        driver.close()
        onClose()
    }

    private func expire(after delay: Duration) {
        timeout?.cancel()
        timeout = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled else { return }
            self?.fail(.cancelled)
        }
    }
}
