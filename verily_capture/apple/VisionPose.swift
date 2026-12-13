import AVFoundation
import LeptosKitBridge
import Vision

/// Serial sample-buffer delegate for a single recording. Only encoded
/// observations leave this queue. No camera buffer is retained for polling.
final class VisionPose: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    private let orientation: CGImagePropertyOrientation
    private weak var operation: CameraOperation?
    private let request = VNDetectHumanBodyPoseRequest()
    private var lastTimestamp: Int64?
    private var failed = false

    init?(angle: CGFloat, operation: CameraOperation) {
        guard let orientation = PoseFrame.orientation(for: angle) else { return nil }
        self.orientation = orientation
        self.operation = operation
    }

    func captureOutput(
        _ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer, from connection: AVCaptureConnection
    ) {
        guard !failed, let pixels = sampleBuffer.imageBuffer,
              let timestamp = PoseFrame.timestamp(sampleBuffer.presentationTimeStamp, after: lastTimestamp)
        else { return }
        lastTimestamp = timestamp

        let result: Result<Data, PluginError>
        do {
            let handler = VNImageRequestHandler(cvPixelBuffer: pixels, orientation: orientation)
            try handler.perform([request])
            let points = try request.results?.first?.recognizedPoints(.all) ?? [:]
            result = .success(try PoseFrame.encode(
                timestampMs: timestamp, width: CVPixelBufferGetWidth(pixels), height: CVPixelBufferGetHeight(pixels),
                orientation: orientation, points: points.mapValues { ($0.location, $0.confidence) }
            ))
        } catch {
            failed = true
            result = .failure(.native)
        }
        DispatchQueue.main.async { [weak operation] in operation?.publishPose(result) }
    }
}

enum PoseFrame {
    typealias Joint = VNHumanBodyPoseObservation.JointName

    /// Indices in mediapipe::tasks::PoseJoint. Vision's neck and root have
    /// no equivalent. Missing joints and depth must never be inferred.
    private static let slots: [Joint: Int] = [
        .nose: 0, .leftEye: 2, .rightEye: 5, .leftEar: 7, .rightEar: 8,
        .leftShoulder: 11, .rightShoulder: 12, .leftElbow: 13, .rightElbow: 14,
        .leftWrist: 15, .rightWrist: 16, .leftHip: 23, .rightHip: 24,
        .leftKnee: 25, .rightKnee: 26, .leftAnkle: 27, .rightAnkle: 28
    ]

    // Pace inference by camera time, independent of callback and polling delays.
    static func timestamp(_ presentationTime: CMTime, after previous: Int64?) -> Int64? {
        guard presentationTime.isNumeric, presentationTime >= .zero else { return nil }
        let time = presentationTime.convertScale(1000, method: .roundTowardZero)
        guard time.isNumeric else { return nil }
        if let previous, time.value - previous < 65 { return nil }
        return time.value
    }

    static func orientation(for angle: CGFloat) -> CGImagePropertyOrientation? {
        switch angle {
        case 0: .up
        case 90: .right
        case 180: .down
        case 270: .left
        default: nil
        }
    }

    static func encode(
        timestampMs: Int64, width: Int, height: Int, orientation: CGImagePropertyOrientation,
        points: [Joint: (CGPoint, Float)]
    ) throws -> Data {
        let sideways = orientation == .left || orientation == .right
        var pose = [[Double]]()
        for (joint, slot) in slots {
            guard let (point, confidence) = points[joint], confidence > 0, confidence <= 1,
                  (0...1).contains(point.x), (0...1).contains(point.y) else { continue }
            if pose.isEmpty { pose = Array(repeating: [0, 0, 0, 0], count: 33) }
            // Vision reports upright points relative to the bottom left.
            pose[slot] = [point.x, 1 - point.y, 0, Double(confidence)]
        }
        return try JSONSerialization.data(withJSONObject: [
            "timestampMs": timestampMs, "width": sideways ? height : width, "height": sideways ? width : height,
            "pose": pose, "ball": NSNull()
        ])
    }
}
