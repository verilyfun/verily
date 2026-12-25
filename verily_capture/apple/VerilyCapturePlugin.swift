import AVFoundation
import CoreMotion
import Foundation
import LeptosKitBridge
import UIKit

/// Verily live capture plugin for iOS (`"verily-capture"`).
///
/// Supports fresh photo, video, microphone audio, QR scanning, motion trace,
/// and streaming upload of SHA-256-verified captures. Method 7, a live
/// position, is Android's alone: Apple devices use LeptosKit's location plugin.
/// Never opens the photo library or document picker.
@MainActor
public final class VerilyCapturePlugin: NSObject, NativePlugin {
    public let name = "verily-capture"
    public let methods: [UInt32] = [0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13]

    private struct StoredCapture {
        let file: CaptureFile
        let sha256Hex: String
        let mimeType: String
    }

    private var captures: [String: StoredCapture] = [:]
    private var camera: CameraOperation?
    private var viewer: EvidenceViewer?
    private var audioRecorder: AVAudioRecorder?
    private var audioFile: CaptureFile?
    private var audioObservers: [NSObjectProtocol] = []
    /// Whether leaving the app ended the last recording. The next Stop says so.
    private var interrupted = false
    private var closed = false

    public override init() {
        super.init()
    }

    public func invoke(method: UInt32, payload: NativeBuffer) async throws -> Data {
        guard !closed else { throw PluginError.cancelled }
        if method == 10 || method == 11 { return try await viewEvidence(method, payload) }
        let data = payload.withUnsafeBytes { Data($0) }
        switch method {
        case 0, 1, 2, 5, 12:
            return try await handleCamera(method, data)
        case 3:
            return try await handleStartAudio(data)
        case 4:
            return try await handleStopAudio(data)
        case 6:
            return try await handleMotionTrace(data)
        case 8:
            return try await handleUploadCapture(data)
        case 9:
            return try handleDeleteCapture(data)
        case 13:
            return try soundLevel(data)
        default:
            throw PluginError.unavailable
        }
    }

    private func handleCamera(_ method: UInt32, _ data: Data) async throws -> Data {
        if method == 12 { return try await CameraOperation.pollPose(data, from: camera) }
        let request = try CameraRequest(method: method, data: data)
        let operation: CameraOperation
        if request == .stop {
            guard let camera else { throw nothingToStop() }
            operation = camera
        } else {
            guard camera == nil, audioRecorder == nil, viewer == nil else { throw PluginError.busy }
            interrupted = false
            operation = CameraOperation(driver: LiveCamera()) { [weak self] in
                guard let self else { return }
                self.interrupted = self.camera?.lostRecording ?? false
                self.camera = nil
            }
            camera = operation
        }
        let result = try await operation.invoke(request)
        guard !closed, !Task.isCancelled else {
            operation.fail(.cancelled)
            throw PluginError.cancelled
        }
        switch result {
        case .started: return Data()
        case .code(let value):
            var out = Data()
            appendBytes(&out, Data(value.utf8))
            return out
        case let .media(file, mime, milliseconds):
            return try await registerCapture(file: file, mimeType: mime, durationMs: milliseconds)
        }
    }

    private func handleStartAudio(_ data: Data) async throws -> Data {
        var offset = 0
        let seconds = try readU32(data, &offset)
        guard offset == data.count, (1...300).contains(seconds) else { throw PluginError.invalidArgument }
        guard camera == nil, audioRecorder == nil, viewer == nil else { throw PluginError.busy }
        guard await AVCaptureDevice.requestAccess(for: .audio) else { throw PluginError.permissionDenied }
        guard !closed, !Task.isCancelled else { throw PluginError.cancelled }
        guard camera == nil, audioRecorder == nil, viewer == nil else { throw PluginError.busy }
        // The person may have left while the phone asked for the microphone.
        guard UIApplication.shared.applicationState != .background else { throw PluginError.cancelled }
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playAndRecord, mode: .default)
        try session.setActive(true)
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("audio_\(UUID().uuidString).m4a")
        let settings: [String: Any] = [
            AVFormatIDKey: Int(kAudioFormatMPEG4AAC),
            AVSampleRateKey: 44_100,
            AVNumberOfChannelsKey: 1,
            AVEncoderAudioQualityKey: AVAudioQuality.high.rawValue
        ]
        let file = CaptureFile(url: url)
        let recorder = try AVAudioRecorder(url: file.url, settings: settings)
        recorder.isMeteringEnabled = true
        guard recorder.record(forDuration: Double(seconds)) else { throw PluginError.native }
        audioRecorder = recorder
        audioFile = file
        interrupted = false
        watchAudio()
        // A phone locks itself when nobody touches it, and that ends the recording.
        UIApplication.shared.isIdleTimerDisabled = true
        return Data()
    }

    /// How many decibels the loudest moment is below the loudest one possible.
    private func soundLevel(_ data: Data) throws -> Data {
        guard data.isEmpty, let audioRecorder else { throw PluginError.invalidArgument }
        audioRecorder.updateMeters()
        let peak = audioRecorder.peakPower(forChannel: 0)
        var out = Data()
        appendU32(&out, peak.isFinite ? UInt32(max(0, min(160, -peak))) : 160)
        return out
    }

    private func handleStopAudio(_ data: Data) async throws -> Data {
        guard data.isEmpty, let recorder = audioRecorder, let file = audioFile else {
            throw nothingToStop()
        }
        recorder.stop()
        releaseAudio()
        let asset = AVURLAsset(url: file.url)
        let duration = try await asset.load(.duration).seconds
        guard duration.isFinite, (0.001...300).contains(duration) else { throw PluginError.native }
        let durationMs = UInt32(duration * 1000)
        return try await registerCapture(file: file, mimeType: "audio/mp4", durationMs: durationMs)
    }

    private func nothingToStop() -> PluginError {
        defer { interrupted = false }
        return interrupted ? .cancelled : .invalidArgument
    }

    /// A sound recording that went on elsewhere, or that a call took the
    /// microphone from, is not one continuous capture.
    private func watchAudio() {
        let center = NotificationCenter.default
        audioObservers = [
            center.addObserver(
                forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.interruptAudio() }
            },
            center.addObserver(
                forName: AVAudioSession.interruptionNotification, object: AVAudioSession.sharedInstance(), queue: .main
            ) { [weak self] notification in
                let type = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
                guard type == AVAudioSession.InterruptionType.began.rawValue else { return }
                MainActor.assumeIsolated { self?.interruptAudio() }
            }
        ]
    }

    private func interruptAudio() {
        guard let audioRecorder else { return }
        audioRecorder.stop()
        releaseAudio()
        interrupted = true
    }

    /// The file deletes itself unless Stop still holds it.
    private func releaseAudio() {
        UIApplication.shared.isIdleTimerDisabled = false
        for token in audioObservers { NotificationCenter.default.removeObserver(token) }
        audioObservers.removeAll()
        audioRecorder = nil
        audioFile = nil
    }

    private func handleUploadCapture(_ data: Data) async throws -> Data {
        var offset = 0
        let fileId = try readString(data, &offset)
        let uploadUrlStr = try readString(data, &offset)
        let mimeType = try readString(data, &offset)
        let expectedSha = try readString(data, &offset)
        guard offset == data.count,
              let stored = captures[fileId],
              stored.sha256Hex == expectedSha,
              stored.mimeType == mimeType,
              let url = URL(string: uploadUrlStr)
        else {
            throw PluginError.invalidArgument
        }
        let digest = try await stored.file.digest()
        guard !closed, captures[fileId] != nil else { throw PluginError.cancelled }
        guard digest.sha == expectedSha else { throw PluginError.native }
        var req = URLRequest(url: url)
        req.httpMethod = "PUT"
        req.setValue(mimeType, forHTTPHeaderField: "Content-Type")
        let (_, resp) = try await URLSession.shared.upload(for: req, fromFile: stored.file.url)
        guard let http = resp as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
            throw PluginError.native
        }
        let versionId = http.value(forHTTPHeaderField: "x-amz-version-id") ?? ""
        var out = Data()
        appendBytes(&out, Data(versionId.utf8))
        return out
    }

    private func handleDeleteCapture(_ data: Data) throws -> Data {
        var offset = 0
        let fileId = try readString(data, &offset)
        guard offset == data.count else { throw PluginError.invalidArgument }
        captures.removeValue(forKey: fileId)
        return Data()
    }

    public func close() {
        closed = true
        viewer?.cancel()
        camera?.fail(.cancelled)
        if let audioRecorder {
            audioRecorder.stop()
            releaseAudio()
        }
        captures.removeAll()
    }

    private func registerCapture(file: CaptureFile, mimeType: String, durationMs: UInt32) async throws -> Data {
        let digest = try await file.digest()
        guard !closed, !Task.isCancelled else { throw PluginError.cancelled }
        let fileId = UUID().uuidString
        captures[fileId] = StoredCapture(file: file, sha256Hex: digest.sha, mimeType: mimeType)
        var out = Data()
        appendBytes(&out, Data(fileId.utf8))
        appendBytes(&out, Data(digest.sha.utf8))
        appendI64(&out, digest.count)
        appendBytes(&out, Data(mimeType.utf8))
        appendU32(&out, durationMs)
        return out
    }
}

extension VerilyCapturePlugin {
    private func handleMotionTrace(_ data: Data) async throws -> Data {
        var offset = 0
        let durationMs = max(500, min(30_000, Int(try readU32(data, &offset))))
        guard offset == data.count else { throw PluginError.invalidArgument }
        let motion = CMMotionManager()
        guard motion.isDeviceMotionAvailable else { throw PluginError.unavailable }
        motion.deviceMotionUpdateInterval = 0.02
        // Spread the 1,000 real samples over the recording. At 50 Hz,
        // taking only the first 1,000 ends the trace at 19.98 seconds.
        let sampleLimit = 1_000
        let durationUs = Int64(durationMs) * 1_000
        let bucketUs = durationUs / Int64(sampleLimit)
        var rows: [[Int64]] = []
        var startTime: TimeInterval?
        motion.startDeviceMotionUpdates(to: .main) { motionData, _ in
            guard let motionData else { return }
            let startedAt = startTime ?? {
                startTime = motionData.timestamp
                return motionData.timestamp
            }()
            let elapsedUs = max(0, Int64((motionData.timestamp - startedAt) * 1_000_000))
            guard elapsedUs < durationUs else { return }
            if rows.count < sampleLimit && (rows.isEmpty || elapsedUs / bucketUs > rows.last![0] / bucketUs) {
                let rotation = motionData.rotationRate
                let acceleration = motionData.userAcceleration
                let gravity = motionData.gravity
                rows.append([
                    elapsedUs,
                    Int64((rotation.x * 1_000_000).rounded()),
                    Int64((rotation.y * 1_000_000).rounded()),
                    Int64((rotation.z * 1_000_000).rounded()),
                    Int64(((acceleration.x + gravity.x) * 9.80665 * 1_000_000).rounded()),
                    Int64(((acceleration.y + gravity.y) * 9.80665 * 1_000_000).rounded()),
                    Int64(((acceleration.z + gravity.z) * 9.80665 * 1_000_000).rounded())
                ])
            }
        }
        // Holding still can outlast the time a phone waits before it locks itself.
        UIApplication.shared.isIdleTimerDisabled = true
        defer {
            motion.stopDeviceMotionUpdates()
            UIApplication.shared.isIdleTimerDisabled = false
        }
        try await Task.sleep(nanoseconds: UInt64(durationMs) * 1_000_000)
        let jsonObj: [String: Any] = ["version": 1, "samples": rows]
        let jsonData = try JSONSerialization.data(withJSONObject: jsonObj)
        var out = Data()
        appendBytes(&out, jsonData)
        return out
    }
}

extension VerilyCapturePlugin {
    private func appendU32(_ out: inout Data, _ value: UInt32) {
        var littleEndian = value.littleEndian
        withUnsafeBytes(of: &littleEndian) { out.append(contentsOf: $0) }
    }

    private func appendI64(_ out: inout Data, _ value: Int64) {
        var littleEndian = value.littleEndian
        withUnsafeBytes(of: &littleEndian) { out.append(contentsOf: $0) }
    }

    private func appendBytes(_ out: inout Data, _ bytes: Data) {
        appendU32(&out, UInt32(bytes.count))
        out.append(bytes)
    }

    private func readU32(_ data: Data, _ offset: inout Int) throws -> UInt32 {
        guard offset + 4 <= data.count else { throw PluginError.invalidArgument }
        let value = data.subdata(in: offset..<(offset + 4)).withUnsafeBytes {
            $0.loadUnaligned(as: UInt32.self).littleEndian
        }
        offset += 4
        return value
    }

    private func readString(_ data: Data, _ offset: inout Int) throws -> String {
        let len = Int(try readU32(data, &offset))
        guard len >= 0, offset + len <= data.count else { throw PluginError.invalidArgument }
        let slice = data.subdata(in: offset..<(offset + len))
        offset += len
        guard let str = String(data: slice, encoding: .utf8) else {
            throw PluginError.invalidArgument
        }
        return str
    }
}

extension VerilyCapturePlugin {
    private func viewEvidence(_ method: UInt32, _ payload: NativeBuffer) async throws -> Data {
        guard payload.count <= EvidenceRequest.maxPayloadBytes else { throw PluginError.invalidArgument }
        guard viewer == nil, camera == nil, audioRecorder == nil else { throw PluginError.busy }
        let request = try EvidenceRequest(method: method, data: payload.withUnsafeBytes { Data($0) }) { id in
            captures[id].map { ($0.file, $0.mimeType) }
        }
        let viewer = EvidenceViewer(request: request)
        self.viewer = viewer
        defer { self.viewer = nil }
        let result = try await viewer.show()
        guard !closed, !Task.isCancelled else { throw PluginError.cancelled }
        return result
    }
}
