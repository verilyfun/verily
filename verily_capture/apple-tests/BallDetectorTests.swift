// Standalone macOS test of the generated Swift package calling the app-linked Objective-C API.
// These fixtures model the 0.10.21 selectors only. They never run inference or ship in the app.
#if os(macOS)
import AVFoundation
import LeptosKitBridge

@objc(MPPObjectDetectorOptions)
final class TestOptions: NSObject {
    @objc let baseOptions = TestBase()
    @objc var runningMode: UInt = 0
    @objc var categoryAllowlist = [String]()
    @objc var scoreThreshold: Float = 0
    @objc var maxResults = 0
}

final class TestBase: NSObject {
    @objc var modelAssetPath = ""
}

@objc(MPPImage)
final class TestImage: NSObject {
    let pixels: CVPixelBuffer

    @objc(initWithPixelBuffer:error:)
    init(buffer: CVPixelBuffer, error: NSErrorPointer) {
        pixels = buffer
    }
}

@objc(MPPObjectDetector)
final class TestDetector: NSObject {
    @objc(initWithOptions:error:)
    init?(options: TestOptions, error: NSErrorPointer) {
        guard options.baseOptions.modelAssetPath == "/fixture.tflite" else { return nil }
        precondition(options.runningMode == 1 && options.categoryAllowlist == ["sports ball"])
        precondition(options.scoreThreshold == 0.3 && options.maxResults == 1)
    }

    @objc(detectVideoFrame:timestampInMilliseconds:error:)
    func detect(_ image: TestImage, timestamp: Int, error: NSErrorPointer) -> TestResult? {
        precondition(CVPixelBufferGetWidth(image.pixels) == 72 && CVPixelBufferGetHeight(image.pixels) == 128)
        switch timestamp {
        case 65: return TestResult(found: true)
        case 130: return TestResult(found: false)
        default: return nil
        }
    }
}

final class TestResult: NSObject {
    @objc let detections: [TestBox]

    init(found: Bool) {
        detections = found ? [TestBox()] : []
    }
}

final class TestBox: NSObject {
    @objc let boundingBox = CGRect(x: 12, y: 44, width: 6, height: 12)
}

@main
enum BallDetectorTests {
    static func main() throws {
        var pixels: CVPixelBuffer?
        let status = CVPixelBufferCreate(nil, 72, 128, kCVPixelFormatType_32BGRA, nil, &pixels)
        guard status == kCVReturnSuccess, let pixels else { preconditionFailure() }
        do {
            _ = try BallDetector(model: URL(fileURLWithPath: "/missing"))
            preconditionFailure("Detector accepted bad model")
        } catch PluginError.unavailable {}
        let detector = try BallDetector(model: URL(fileURLWithPath: "/fixture.tflite"))
        let hit = try detector.detect(pixels, at: 65)
        precondition(hit == TestBox().boundingBox)
        let miss = try detector.detect(pixels, at: 130)
        precondition(miss == nil)
        do {
            _ = try detector.detect(pixels, at: 195)
            preconditionFailure("Inference failed silently")
        } catch PluginError.unavailable {}
        print("PASS package to app Objective-C selectors, exact options, timestamps, boxes, misses and failures")
    }
}
#endif
