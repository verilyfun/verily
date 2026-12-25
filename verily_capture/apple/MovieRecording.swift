import AVFoundation
import LeptosKitBridge
import os

/// AVCaptureMovieFileOutput writes a QuickTime container. Keep the original
/// bytes and report their actual MIME type, including for a stop at a limit.
final class MovieRecording: NSObject, AVCaptureFileOutputRecordingDelegate, Sendable {
    let file = CaptureFile(url: FileManager.default.temporaryDirectory
        .appendingPathComponent("\(UUID().uuidString).mov"))
    private static let limits = [AVError.maximumDurationReached, AVError.maximumFileSizeReached].map(\.rawValue)
    private let limit = OSAllocatedUnfairLock(initialState: false)
    private let seconds: UInt32
    private let audio: Bool
    private let started: @MainActor @Sendable () -> Void
    private let finished: @MainActor @Sendable (Result<CameraResult, PluginError>) -> Void

    init(
        seconds: UInt32, audio: Bool,
        started: @escaping @MainActor @Sendable () -> Void,
        finished: @escaping @MainActor @Sendable (Result<CameraResult, PluginError>) -> Void
    ) {
        self.seconds = seconds
        self.audio = audio
        self.started = started
        self.finished = finished
    }

    /// Whether the movie ended by itself and is complete. AVFoundation says so on
    /// a queue of its own, and a call can come in before the main queue runs.
    var reachedLimit: Bool { limit.withLock { $0 } }

    func fileOutput(
        _ output: AVCaptureFileOutput, didStartRecordingTo url: URL, from connections: [AVCaptureConnection]
    ) {
        DispatchQueue.main.async { self.started() }
    }

    func fileOutput(
        _ output: AVCaptureFileOutput, didFinishRecordingTo url: URL, from connections: [AVCaptureConnection],
        error: Error?
    ) {
        if let error = error as NSError?,
           error.domain != AVFoundationErrorDomain || !Self.limits.contains(error.code)
            || error.userInfo[AVErrorRecordingSuccessfullyFinishedKey] as? Bool != true {
            DispatchQueue.main.async { self.finished(.failure(.native)) }
            return
        }
        if error != nil { limit.withLock { $0 = true } }
        Task {
            do {
                guard url == file.url else { throw PluginError.native }
                let asset = AVURLAsset(url: url)
                let duration = try await asset.load(.duration).seconds
                let videoTracks = try await asset.loadTracks(withMediaType: .video)
                let audioTracks = try await asset.loadTracks(withMediaType: .audio)
                guard duration.isFinite, duration >= 0.001, duration <= Double(seconds),
                      !videoTracks.isEmpty, audio == !audioTracks.isEmpty else { throw PluginError.native }
                let result = CameraResult.media(file, mime: "video/quicktime", milliseconds: UInt32(duration * 1000))
                await finished(.success(result))
            } catch {
                await finished(.failure(.native))
            }
        }
    }
}

extension AVCaptureMovieFileOutput {
    /// Keeps a video of more than a minute near 100 MiB. At the phone's own bit
    /// rate it can pass the server's limit before it ends, and a smaller file is
    /// sent sooner.
    func limitBitRate(forSeconds seconds: UInt32) {
        guard seconds > 60, let video = connection(with: .video),
              supportedOutputSettingsKeys(for: video).contains(AVVideoCompressionPropertiesKey) else { return }
        let settings = outputSettings(for: video)
        guard let codec = settings[AVVideoCodecKey] else { return }
        let audio = 128_000
        let rate = 100 * 1024 * 1024 * 8 / Int(seconds) - audio
        let compression = settings[AVVideoCompressionPropertiesKey] as? [String: Any]
        if let usual = compression?[AVVideoAverageBitRateKey] as? Int, usual <= rate { return }
        // AVFoundation fills in the properties that aren't named here.
        setOutputSettings([
            AVVideoCodecKey: codec,
            AVVideoCompressionPropertiesKey: [AVVideoAverageBitRateKey: rate]
        ], for: video)
    }
}
