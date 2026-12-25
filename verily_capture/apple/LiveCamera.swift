import AVFoundation
import LeptosKitBridge
import UIKit

/// Configure once before starting. Only the serial queue runs the blocking
/// start/stop calls, including when cancellation races startup.
private final class RunningSession: @unchecked Sendable {
    let session = AVCaptureSession()
    private let queue = DispatchQueue(label: "verily.capture.session")

    @MainActor
    func start() async -> Bool {
        await withCheckedContinuation { ready in
            queue.async { [self] in
                session.startRunning()
                ready.resume(returning: session.isRunning)
            }
        }
    }

    func stop() {
        queue.async { [self] in session.stopRunning() }
    }
}

@MainActor
final class LiveCamera: NSObject, CameraDriver {
    private let runner = RunningSession()
    private weak var operation: CameraOperation?
    private weak var window: UIWindow?
    private var preview: CameraPreview?
    private var startup: Task<Void, Never>?
    private var observers: [NSObjectProtocol] = []
    private var movie: AVCaptureMovieFileOutput?
    private var recording: MovieRecording?
    private var poseOutput: AVCaptureVideoDataOutput?
    private var poseDelegate: VisionPose?
    private var poseStartup: Task<Void, Never>?
    private var photo: CaptureFile?

    func open(_ request: CameraRequest, operation: CameraOperation) {
        // The generated, no-argument plugin belongs to Verily's single scene.
        // Refuse an ambiguous owner instead of presenting on another window.
        let windows = UIApplication.shared.connectedScenes.compactMap { scene in
            scene.activationState == .foregroundActive ? (scene as? UIWindowScene)?.keyWindow : nil
        }
        guard windows.count == 1, let window = windows.first, let scene = window.windowScene else {
            operation.fail(.unavailable)
            return
        }
        self.window = window
        self.operation = operation
        observe(UIScene.didEnterBackgroundNotification, object: scene)
        observe(UIScene.didDisconnectNotification, object: scene)
        startup = Task { [weak self] in
            do {
                try await request.authorize { await AVCaptureDevice.requestAccess(for: $0) }
                // System permission prompts temporarily deactivate the scene.
                while scene.activationState == .foregroundInactive {
                    try await Task.sleep(for: .milliseconds(50))
                }
                try Task.checkCancellation()
                try await self?.configure(request)
            } catch let error as PluginError {
                self?.operation?.fail(error)
            } catch {
                self?.operation?.fail(.native)
            }
        }
    }

    private func observe(_ name: Notification.Name, object: AnyObject, failsWith error: PluginError = .cancelled) {
        let token = NotificationCenter.default.addObserver(
            forName: name, object: object, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.operation?.interrupt(error) }
        }
        observers.append(token)
    }

    private func configure(_ request: CameraRequest) async throws {
        guard let window, window.isKeyWindow, let scene = window.windowScene,
              scene.activationState == .foregroundActive, let owner = window.rootViewController,
              owner.presentedViewController == nil, let host = owner.viewIfLoaded, host.window === window
        else { throw PluginError.unavailable }
        observe(UIScene.willDeactivateNotification, object: scene)
        observe(UIWindow.didResignKeyNotification, object: window)
        let session = runner.session
        observe(AVCaptureSession.wasInterruptedNotification, object: session)
        // The camera itself failed, so nobody left.
        observe(AVCaptureSession.runtimeErrorNotification, object: session, failsWith: .native)
        let (device, video) = try configureSession(request)
        let view = CameraPreview(in: host, video: video) { [weak self] in self?.operation?.fail(.cancelled) }
        preview = view
        view.attach(session, device: device)
        if request.usesVisionPose { configurePoseOutput(ball: request.tracksBall) }
        guard await runner.start() else { throw PluginError.unavailable }
        while visible && !view.isPreviewing {
            try await Task.sleep(for: .milliseconds(50))
        }
        try Task.checkCancellation()
        guard visible else { throw PluginError.cancelled }
        switch request {
        case .photo:
            view.enableShutter { [weak self] in self?.takePhoto() }
        case let .video(_, seconds, _, audio):
            record(seconds: seconds, audio: audio, ball: request.tracksBall)
        case .scan, .stop: break
        }
    }

    private var visible: Bool {
        guard let window else { return false }
        return window.isKeyWindow && window.windowScene?.activationState == .foregroundActive
            && preview?.window === window && window.rootViewController?.presentedViewController == nil
    }

    private func configureSession(_ request: CameraRequest) throws -> (AVCaptureDevice, Bool) {
        let facing: CameraRequest.Facing
        let output: AVCaptureOutput
        let preset: AVCaptureSession.Preset
        let session = runner.session
        switch request {
        case .photo(let lens):
            facing = lens
            output = AVCapturePhotoOutput()
            preset = .photo
        case .video(let lens, let seconds, _, _):
            facing = lens
            let recorder = AVCaptureMovieFileOutput()
            recorder.maxRecordedDuration = CMTime(value: Int64(seconds), timescale: 1)
            recorder.maxRecordedFileSize = Int64(ReviewLink.byteLimit)
            movie = recorder
            output = recorder
            preset = .hd1280x720
        case .scan:
            facing = .back
            output = AVCaptureMetadataOutput()
            preset = .high
        case .stop: throw PluginError.invalidArgument
        }
        guard let camera = AVCaptureDevice.default(
            .builtInWideAngleCamera, for: .video, position: facing == .front ? .front : .back
        ) else { throw PluginError.unavailable }
        try addInput(camera)
        guard session.canSetSessionPreset(preset) else { throw PluginError.unavailable }
        session.sessionPreset = preset
        if request.needsMicrophone {
            try addInput(AVCaptureDevice.default(for: .audio))
        }
        guard session.canAddOutput(output) else { throw PluginError.unavailable }
        session.addOutput(output)
        if let scanner = output as? AVCaptureMetadataOutput {
            guard scanner.availableMetadataObjectTypes.contains(.qr) else { throw PluginError.unavailable }
            scanner.setMetadataObjectsDelegate(self, queue: .main)
            scanner.metadataObjectTypes = [.qr]
        }
        return (camera, movie != nil)
    }

    private func addInput(_ device: AVCaptureDevice?) throws {
        guard let device else { throw PluginError.unavailable }
        let input = try AVCaptureDeviceInput(device: device)
        guard runner.session.canAddInput(input) else { throw PluginError.unavailable }
        runner.session.addInput(input)
    }

    // Advisory only. A device unable to stream both outputs can still record.
    private func configurePoseOutput(ball: Bool) {
        let session = runner.session
        let output = AVCaptureVideoDataOutput()
        output.alwaysDiscardsLateVideoFrames = true
        guard session.canAddOutput(output) else { return }
        session.addOutput(output)
        if ball {
            guard output.availableVideoPixelFormatTypes.contains(kCVPixelFormatType_32BGRA) else {
                session.removeOutput(output)
                return
            }
            output.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]
        }
        guard session.hardwareCost <= 1, let connection = output.connection(with: .video),
              connection.isVideoRotationAngleSupported(0) else {
            session.removeOutput(output)
            return
        }
        // Vision alone applies the movie's rotation in mode 1.
        connection.videoRotationAngle = 0
        if connection.isVideoMirroringSupported {
            connection.automaticallyAdjustsVideoMirroring = false
            connection.isVideoMirrored = false
        }
        poseOutput = output
    }

    private func startPose(for operation: CameraOperation, ball: Bool) {
        guard let poseOutput, let connection = poseOutput.connection(with: .video), connection.isActive,
              let angle = movie?.connection(with: .video)?.videoRotationAngle,
              PoseFrame.orientation(for: angle) != nil else { return }
        if ball {
            // MediaPipe returns boxes in the underlying buffer coordinates.
            // Rotate this output once so both tasks see upright pixels.
            guard connection.isVideoRotationAngleSupported(angle) else { return }
            connection.videoRotationAngle = angle
        }
        poseStartup = Task { [weak self, weak operation] in
            do {
                let model = ball ? try await BallModel.efficientDet.load() : nil
                guard !Task.isCancelled, let self, let operation, let output = self.poseOutput,
                      let delegate = VisionPose(angle: ball ? 0 : angle, operation: operation, model: model)
                else { return }
                self.poseDelegate = delegate
                output.setSampleBufferDelegate(delegate, queue: DispatchQueue(label: "verily.capture.pose"))
            } catch {
                if !Task.isCancelled { operation?.publishPose(.failure(.unavailable)) }
            }
        }
    }

    private func orient(_ output: AVCaptureOutput) -> Bool {
        guard visible, preview?.isPreviewing == true,
              let connection = output.connection(with: .video), connection.isActive,
              let angle = preview?.captureAngle, connection.isVideoRotationAngleSupported(angle)
        else { return false }
        connection.videoRotationAngle = angle
        return true
    }

    private func takePhoto() {
        guard let output = runner.session.outputs.first as? AVCapturePhotoOutput,
              orient(output), output.availablePhotoCodecTypes.contains(.jpeg)
        else {
            operation?.fail(.unavailable)
            return
        }
        output.capturePhoto(with: AVCapturePhotoSettings(format: [AVVideoCodecKey: AVVideoCodecType.jpeg]),
                            delegate: self)
    }

    private func record(seconds: UInt32, audio: Bool, ball: Bool) {
        guard let movie, orient(movie), !audio || movie.connection(with: .audio)?.isActive == true else {
            operation?.fail(.unavailable)
            return
        }
        let delegate = MovieRecording(seconds: seconds, audio: audio, started: { [weak self] in
            guard let self, let operation = self.operation else { return }
            guard self.visible else { return operation.fail(.cancelled) }
            self.startPose(for: operation, ball: ball)
            operation.started(poseEnabled: self.poseStartup != nil)
        }, reachedLimit: { [weak self] in
            self?.operation?.reachLimit()
        }, finished: { [weak self] result in
            guard let self, let operation = self.operation else { return }
            guard operation.reachedLimit || self.visible else { return operation.fail(.cancelled) }
            self.releaseCamera()
            switch result {
            case .success(let media): operation.finish(media)
            case .failure(let error): operation.fail(error)
            }
        })
        recording = delegate
        movie.limitBitRate(forSeconds: seconds)
        // A phone locks itself when nobody touches it, and that ends the recording.
        UIApplication.shared.isIdleTimerDisabled = true
        movie.startRecording(to: delegate.file.url, recordingDelegate: delegate)
    }

    func stopRecording() {
        poseStartup?.cancel()
        if let movie, movie.isRecording { movie.stopRecording() }
    }

    private func releaseCamera() {
        poseStartup?.cancel()
        poseStartup = nil
        poseOutput?.setSampleBufferDelegate(nil, queue: nil)
        poseDelegate = nil
        poseOutput = nil
        preview?.dismiss()
        preview = nil
        runner.stop()
    }

    func close() {
        // A movie that ended by itself still waits for Stop, and a locked phone
        // would lose it.
        UIApplication.shared.isIdleTimerDisabled = false
        operation = nil
        startup?.cancel()
        for token in observers { NotificationCenter.default.removeObserver(token) }
        observers.removeAll()
        stopRecording()
        if preview != nil { releaseCamera() }
        recording = nil
    }
}

extension LiveCamera: @preconcurrency AVCaptureMetadataOutputObjectsDelegate {
    func metadataOutput(
        _ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection
    ) {
        guard visible, preview?.isPreviewing == true else { return }
        for case let code as AVMetadataMachineReadableCodeObject in objects where code.type == .qr {
            if let value = code.stringValue, !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                operation?.finish(.code(value))
                return
            }
        }
    }
}

extension LiveCamera: AVCapturePhotoCaptureDelegate {
    nonisolated func photoOutput(
        _ output: AVCapturePhotoOutput, didFinishProcessingPhoto photo: AVCapturePhoto, error: Error?
    ) {
        guard error == nil, let data = photo.fileDataRepresentation(), !data.isEmpty else {
            DispatchQueue.main.async { self.operation?.fail(.native) }
            return
        }
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("\(UUID().uuidString).jpg")
        let file = CaptureFile(url: url)
        do {
            try data.write(to: url, options: [.atomic, .completeFileProtection])
            DispatchQueue.main.async { self.photo = file }
        } catch {
            DispatchQueue.main.async { self.operation?.fail(.native) }
        }
    }

    nonisolated func photoOutput(
        _ output: AVCapturePhotoOutput, didFinishCaptureFor settings: AVCaptureResolvedPhotoSettings, error: Error?
    ) {
        DispatchQueue.main.async {
            guard let operation = self.operation else { return }
            guard error == nil, self.visible, let file = self.photo else {
                return operation.fail(.native)
            }
            operation.finish(.media(file, mime: "image/jpeg", milliseconds: 0))
        }
    }
}
