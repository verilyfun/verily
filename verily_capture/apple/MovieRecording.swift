import AVFoundation
import LeptosKitBridge

/// AVCaptureMovieFileOutput writes a QuickTime container. Keep the original
/// bytes and report their actual MIME type, including for a duration stop.
final class MovieRecording: NSObject, AVCaptureFileOutputRecordingDelegate, Sendable {
    let file = CaptureFile(url: FileManager.default.temporaryDirectory
        .appendingPathComponent("\(UUID().uuidString).mov"))
    private let seconds: UInt32
    private let audio: Bool
    private let started: @MainActor @Sendable () -> Void
    private let finished: @MainActor @Sendable (Result<CameraResult, PluginError>, Bool) -> Void

    init(
        seconds: UInt32, audio: Bool,
        started: @escaping @MainActor @Sendable () -> Void,
        finished: @escaping @MainActor @Sendable (Result<CameraResult, PluginError>, Bool) -> Void
    ) {
        self.seconds = seconds
        self.audio = audio
        self.started = started
        self.finished = finished
    }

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
           error.domain != AVFoundationErrorDomain || error.code != AVError.maximumDurationReached.rawValue
            || error.userInfo[AVErrorRecordingSuccessfullyFinishedKey] as? Bool != true {
            DispatchQueue.main.async { self.finished(.failure(.native), false) }
            return
        }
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
                await finished(.success(result), error != nil)
            } catch {
                await finished(.failure(.native), false)
            }
        }
    }
}
