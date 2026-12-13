import AVFoundation
import LeptosKitBridge
#if canImport(MediaPipeTasksVision)
import MediaPipeTasksVision
#endif

/// One synchronous Tasks Vision detector per recording, confined to the pose queue.
final class BallDetector {
    private static let label = "sports ball"
    private static let threshold: Float = 0.3

    #if canImport(MediaPipeTasksVision)
    private let detector: ObjectDetector

    init(model: URL) throws {
        let options = ObjectDetectorOptions()
        options.baseOptions.modelAssetPath = model.path
        options.runningMode = .video
        options.categoryAllowlist = [Self.label]
        options.scoreThreshold = Self.threshold
        options.maxResults = 1
        detector = try ObjectDetector(options: options)
    }

    func detect(_ pixels: CVPixelBuffer, at timestamp: Int64) throws -> CGRect? {
        let image = try MPImage(pixelBuffer: pixels)
        let result = try detector.detect(videoFrame: image, timestampInMilliseconds: Int(timestamp))
        return result.detections.first?.boundingBox
    }
    #else
    // LeptosKit 0.5 compiles VerilyCapture as a Swift package and links
    // the static pod (-ObjC) in App. Its headers are only visible to App.
    // Resolve the same Objective-C API in that process, never a second model.
    private let detector: AnyObject

    init(model: URL) throws {
        guard let type = NSClassFromString("MPPObjectDetectorOptions") as? NSObject.Type,
              let options = type.perform(NSSelectorFromString("new"))?.takeRetainedValue() as? NSObject,
              let base = (options as AnyObject).mpBaseOptions?(),
              base.mpModelPath?(model.path) != nil,
              (options as AnyObject).mpMode?(1) != nil, // MPPRunningModeVideo
              (options as AnyObject).mpLabels?([Self.label]) != nil,
              (options as AnyObject).mpThreshold?(Self.threshold) != nil,
              (options as AnyObject).mpLimit?(1) != nil else { throw PluginError.unavailable }
        detector = try Self.make("MPPObjectDetector", "initWithOptions:error:", options)
    }

    func detect(_ pixels: CVPixelBuffer, at timestamp: Int64) throws -> CGRect? {
        let image = try Self.make("MPPImage", "initWithPixelBuffer:error:", pixels)
        guard let result = detector.mpDetect?(image, at: Int(timestamp), error: nil),
              let detections = result.mpDetections?() else { throw PluginError.unavailable }
        guard let first = detections.first else { return nil }
        guard let box = first.mpBox?() else { throw PluginError.unavailable }
        return box
    }

    // Both initializers accept a nullable NSError**. init consumes the +1
    // from alloc, returning a retained object or nil on failure.
    private static func make(_ name: String, _ initializer: String, _ argument: AnyObject) throws -> NSObject {
        let selector = NSSelectorFromString(initializer)
        guard let type = NSClassFromString(name) as? NSObject.Type, type.instancesRespond(to: selector),
              let allocated = type.perform(NSSelectorFromString("alloc")),
              let object = allocated.takeUnretainedValue().perform(selector, with: argument, with: nil)?
                .takeRetainedValue() as? NSObject else { throw PluginError.unavailable }
        return object
    }
    #endif
}

#if !canImport(MediaPipeTasksVision)
/// Typed selectors for Swift's checked AnyObject dispatch across the app/package boundary.
@objc private protocol MediaPipeSelectors {
    @objc(baseOptions) func mpBaseOptions() -> AnyObject
    @objc(setModelAssetPath:) func mpModelPath(_ path: String)
    @objc(setRunningMode:) func mpMode(_ mode: UInt)
    @objc(setCategoryAllowlist:) func mpLabels(_ labels: [String])
    @objc(setScoreThreshold:) func mpThreshold(_ score: Float)
    @objc(setMaxResults:) func mpLimit(_ count: Int)
    @objc(detectVideoFrame:timestampInMilliseconds:error:)
    func mpDetect(_ image: NSObject, at timestamp: Int, error: NSErrorPointer) -> AnyObject?
    @objc(detections) func mpDetections() -> [AnyObject]
    @objc(boundingBox) func mpBox() -> CGRect
}
#endif
