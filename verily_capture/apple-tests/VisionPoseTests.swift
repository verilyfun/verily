import AVFoundation
import LeptosKitBridge
import Vision

@MainActor
extension CameraOperationTests {
    static func poseFrames() throws {
        let time = CMTime(value: 100, timescale: 600)
        precondition(PoseFrame.timestamp(.invalid, after: nil) == nil)
        precondition(PoseFrame.timestamp(.negativeInfinity, after: nil) == nil)
        precondition(PoseFrame.timestamp(time, after: nil) == 166)
        precondition(PoseFrame.timestamp(time, after: 101) == 166)
        precondition(PoseFrame.timestamp(time, after: 102) == nil)
        precondition(PoseFrame.timestamp(time, after: 166) == nil)
        precondition(PoseFrame.timestamp(time, after: 300) == nil)
        let angles: [(CGFloat, CGImagePropertyOrientation)] = [(0, .up), (90, .right), (180, .down), (270, .left)]
        precondition(PoseFrame.orientation(for: 45) == nil)
        for (angle, orientation) in angles {
            precondition(PoseFrame.orientation(for: angle) == orientation)
            let bytes = try PoseFrame.encode(
                timestampMs: 123, width: 1280, height: 720, orientation: orientation, points: [:]
            )
            guard let frame = try JSONSerialization.jsonObject(with: bytes) as? [String: Any],
                  let pose = frame["pose"] as? [Any] else { preconditionFailure("Expected raw JSON") }
            let sideways = angle == 90 || angle == 270
            precondition(frame.count == 5 && frame["timestampMs"] as? Int == 123)
            precondition(frame["width"] as? Int == (sideways ? 720 : 1280))
            precondition(frame["height"] as? Int == (sideways ? 1280 : 720))
            precondition(pose.isEmpty && frame["ball"] is NSNull)
        }

        let bytes = try PoseFrame.encode(
            timestampMs: 124, width: 1280, height: 720, orientation: .right,
            points: [
                .nose: (CGPoint(x: 0.75, y: 0.25), 1), .leftShoulder: (CGPoint(x: 0.25, y: 0.75), 0.875),
                .rightWrist: (CGPoint(x: 0.5, y: 0.25), 0.5), .leftHip: (.zero, 1),
                .rightKnee: (CGPoint(x: 1, y: 0.25), 1), .leftAnkle: (CGPoint(x: 1, y: 0.5), 1),
                .rightAnkle: (.zero, 0), .leftKnee: (.zero, .nan), .rightHip: (CGPoint(x: -1, y: 0), 1),
                .root: (.zero, 1), .neck: (.zero, 1)
            ]
        )
        guard let frame = try JSONSerialization.jsonObject(with: bytes) as? [String: Any],
              let pose = frame["pose"] as? [[Double]] else { preconditionFailure("Expected landmark rows") }
        var expected = Array(repeating: [0.0, 0, 0, 0], count: 33)
        expected[0] = [0.75, 0.75, 0, 1]
        expected[11] = [0.25, 0.25, 0, 0.875]
        expected[16] = [0.5, 0.75, 0, 0.5]
        expected[23] = [0, 1, 0, 1]
        expected[26] = [1, 0.75, 0, 1]
        expected[27] = [1, 0.5, 0, 1]
        precondition(pose == expected && frame["ball"] is NSNull)
    }

    static func posePolling() async throws {
        try await expectPoseError(.invalidArgument, from: nil, payload: Data([1]))
        try await expectPoseError(.unavailable, from: nil)
        let driver = Driver()
        for mode: UInt32 in [0, 1, 2, 3] {
            let request = CameraRequest.video(.back, seconds: 10, sessionID: mode, audio: false)
            precondition(request.usesVisionPose == (mode == 1 || mode == 2))
            precondition(request.tracksBall == (mode == 2))
            driver.onOpen = { $0.started(poseEnabled: !request.usesVisionPose) }
            let operation = CameraOperation(driver: driver) {}
            _ = try await operation.invoke(request)
            operation.publishPose(.success(Data([1])))
            try await expectPoseError(.unavailable, from: operation)
            operation.fail(.cancelled)
        }

        let camera = CameraOperation(driver: driver) {}
        driver.onOpen = { $0.started(poseEnabled: true) }
        _ = try await camera.invoke(video)
        camera.publishPose(.success(Data([1])))
        camera.publishPose(.success(Data([2])))
        try await expectPoseError(.invalidArgument, from: camera, payload: Data([0]))
        let latest = try await CameraOperation.pollPose(Data(), from: camera)
        precondition(latest == Data([2]))
        let start = ContinuousClock.now
        let empty = try await CameraOperation.pollPose(Data(), from: camera)
        precondition(empty.isEmpty && start.duration(to: .now) >= .milliseconds(65))

        Task { camera.fail(.cancelled) }
        try await expectPoseError(.cancelled, from: camera)
        camera.publishPose(.success(Data([3])))
        try await expectPoseError(.unavailable, from: camera)

        let failed = CameraOperation(driver: driver) {}
        _ = try await failed.invoke(video)
        failed.publishPose(.failure(.native))
        try await expectPoseError(.native, from: failed)
        let media = CameraResult.media(temporaryFile(), mime: "video/quicktime", milliseconds: 3000)
        driver.reachedLimit = true
        failed.finish(media)
        try await expectPoseError(.unavailable, from: failed)
        guard case .media = try await failed.invoke(.stop) else { preconditionFailure("Analysis lost recording") }
    }

    static func ballFrames() async throws {
        let request = CameraRequest.video(.front, seconds: 10, sessionID: 2, audio: false)
        let driver = Driver()
        driver.onOpen = { $0.started(poseEnabled: true) }
        let camera = CameraOperation(driver: driver) {}
        _ = try await camera.invoke(request)
        for (width, height) in [(720, 1280), (1280, 720)] {
            let box = CGRect(x: width / 4 - 40, y: height * 3 / 4 - 90, width: 80, height: 180)
            let data = try PoseFrame.encode(
                timestampMs: 123, width: width, height: height, orientation: .up,
                points: [.leftKnee: (CGPoint(x: 0.25, y: 0.25), 1)], ball: box
            )
            camera.publishPose(.success(data))
            let poll = try await CameraOperation.pollPose(Data(), from: camera)
            guard let frame = try JSONSerialization.jsonObject(with: poll) as? [String: Any],
                  let pose = frame["pose"] as? [[Double]], let ball = frame["ball"] as? [Double]
            else { preconditionFailure("Missing combined observation") }
            precondition(frame.count == 5 && frame["timestampMs"] as? Int == 123)
            precondition(frame["width"] as? Int == width && frame["height"] as? Int == height)
            precondition(pose[25] == [0.25, 0.75, 0, 1] && ball == [0.25, 0.75, 90 / Double(width)])
        }
        for box in [CGRect.zero, CGRect(x: -80, y: 0, width: 10, height: 10),
                    CGRect(x: 0, y: 0, width: -1, height: 20), CGRect(x: CGFloat.nan, y: 0, width: 5, height: 5),
                    CGRect(x: 0, y: 0, width: 10, height: 1500)] {
            do {
                _ = try PoseFrame.encode(timestampMs: 123, width: 720, height: 1280, orientation: .up,
                                         points: [:], ball: box)
                preconditionFailure("Accepted invalid ball geometry")
            } catch PluginError.native {}
        }
        camera.publishPose(.failure(.unavailable))
        camera.publishPose(.success(Data([1])))
        try await expectPoseError(.unavailable, from: camera)
        let movie = CameraResult.media(temporaryFile(), mime: "video/quicktime", milliseconds: 1200)
        driver.onStop = { [weak camera] in camera?.finish(movie) }
        guard case .media = try await camera.invoke(.stop) else { preconditionFailure("Coaching lost movie") }
        try await expectPoseError(.unavailable, from: camera)
    }

    private static func expectPoseError(
        _ expected: PluginError, from camera: CameraOperation?, payload: Data = Data()
    ) async throws {
        do {
            _ = try await CameraOperation.pollPose(payload, from: camera)
            preconditionFailure("Unexpected pose response")
        } catch let error as PluginError {
            precondition(error == expected)
        }
    }
}
