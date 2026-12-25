// Standalone macOS checks for the Swift camera bridge. Compile alongside
// CameraOperation, VisionPose, BallDetector, BallModel and their tests with
// LeptosKitBridge on the module search path.
import AVFoundation
import CryptoKit
import LeptosKitBridge

@MainActor
final class Driver: CameraDriver {
    var onOpen: (CameraOperation) -> Void = { _ in }
    var onStop: () -> Void = {}
    var closes = 0
    var reachedLimit = false

    func open(_ request: CameraRequest, operation: CameraOperation) { onOpen(operation) }
    func stopRecording() { onStop() }
    func close() { closes += 1 }
}

@main
@MainActor
struct CameraOperationTests {
    static let video = CameraRequest.video(.back, seconds: 60, sessionID: 1, audio: true)

    static func main() async throws {
        try requests()
        try await permissions()
        try await cancellation()
        try await recording()
        try await callsAtTheLimit()
        finishedMovies()
        try await fileLifetime()
        print("PASS camera payloads, permissions, cancellation, deadline, stop, duration finish, SHA-256 and cleanup")
        try poseFrames()
        try await posePolling()
        print("PASS pose orientation, JSON, joint mapping, modes, latest frame, pacing, cancellation and failures")
        try await ballFrames()
        try await ballModels()
        print("PASS ball geometry, polling, recording fallback, model pinning, offline transfer and cancellation")
    }

    static func requests() throws {
        let start = Data([0, 0, 0, 0, 60, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0])
        let decoded = try CameraRequest(method: 1, data: start)
        precondition(decoded == video)
        let photo = try CameraRequest(method: 0, data: Data([1, 0, 0, 0]))
        let stop = try CameraRequest(method: 2, data: Data())
        let scan = try CameraRequest(method: 5, data: Data())
        precondition(photo == .photo(.front) && stop == .stop && scan == .scan)
        let bad: [(UInt32, Data)] = [
            (0, Data()), (0, Data([2, 0, 0, 0])), (0, start),
            (1, start.dropLast()), (1, start + [0]), (1, Data(repeating: 0, count: 16)),
            (1, Data([2]) + start.dropFirst()), (1, start.dropLast(4) + [2, 0, 0, 0]),
            (1, start.prefix(4) + [45, 1, 0, 0] + start.suffix(8)),
            (2, Data([0])), (5, Data([0]))
        ]
        for (method, data) in bad {
            do {
                _ = try CameraRequest(method: method, data: data)
                preconditionFailure("Accepted malformed request for method \(method)")
            } catch PluginError.invalidArgument {}
        }
    }

    static func permissions() async throws {
        for denied in [AVMediaType.video, .audio] {
            var seen: [AVMediaType] = []
            do {
                try await video.authorize { type in
                    seen.append(type)
                    return type != denied
                }
                preconditionFailure("Denied access must fail")
            } catch PluginError.permissionDenied {}
            precondition(seen == (denied == .video ? [.video] : [.video, .audio]))
        }
        for request in [CameraRequest.scan, .photo(.back), .video(.front, seconds: 1, sessionID: 9, audio: false)] {
            try await request.authorize { $0 == .video }
        }
    }

    static func cancellation() async throws {
        let driver = Driver()
        let operation = CameraOperation(driver: driver) {}
        let (opened, signal) = AsyncStream<Void>.makeStream()
        driver.onOpen = { _ in signal.finish() }
        let task = Task { try await operation.invoke(.scan) }
        for await _ in opened {}
        do {
            _ = try await operation.invoke(.photo(.back))
            preconditionFailure("Concurrent capture accepted")
        } catch PluginError.busy {}
        task.cancel()
        do {
            _ = try await task.value
            preconditionFailure("Cancelled scan succeeded")
        } catch PluginError.cancelled {}
        operation.finish(.code("late"))
        operation.fail(.cancelled)
        precondition(driver.closes == 1)

        let interrupted = CameraOperation(driver: driver) {}
        driver.onOpen = { $0.fail(.cancelled) }
        do {
            _ = try await interrupted.invoke(.photo(.front))
            preconditionFailure("Interrupted photo succeeded")
        } catch PluginError.cancelled {}
        precondition(driver.closes == 2)

        let stalled = CameraOperation(driver: driver, openingTimeout: .zero) {}
        driver.onOpen = { _ in }
        do {
            _ = try await stalled.invoke(video)
            preconditionFailure("Start never acknowledged")
        } catch PluginError.cancelled {}
        stalled.started()
        precondition(driver.closes == 3)
    }

    static func recording() async throws {
        let driver = Driver()
        let file = temporaryFile()
        let movie = CameraResult.media(file, mime: "video/quicktime", milliseconds: 2500)
        let missing = CameraOperation(driver: driver) {}
        do {
            _ = try await missing.invoke(.stop)
            preconditionFailure("Stop without start")
        } catch PluginError.invalidArgument {}
        driver.onOpen = { $0.finish(movie) }
        do {
            _ = try await missing.invoke(video)
            preconditionFailure("Movie completed without starting")
        } catch PluginError.native {}

        driver.onOpen = { $0.started() }
        for automatic in [true, false] {
            let operation = CameraOperation(driver: driver) {}
            guard case .started = try await operation.invoke(video) else { preconditionFailure() }
            driver.reachedLimit = automatic
            if automatic {
                driver.onStop = { preconditionFailure("Already finalized") }
                operation.finish(movie)
            } else {
                driver.onStop = { [weak operation] in operation?.finish(movie) }
            }
            guard case .media(let result, "video/quicktime", 2500) = try await operation.invoke(.stop) else {
                preconditionFailure("Stop lost movie")
            }
            precondition(result === file)
            do {
                _ = try await operation.invoke(.stop)
                preconditionFailure("Movie returned twice")
            } catch PluginError.cancelled {}
        }
        let cancelled = CameraOperation(driver: driver) {}
        _ = try await cancelled.invoke(video)
        cancelled.interrupt(.cancelled)
        precondition(cancelled.lostRecording)
        cancelled.finish(movie)
        do {
            _ = try await cancelled.invoke(.stop)
            preconditionFailure("Returned a discarded movie")
        } catch PluginError.cancelled {}
        precondition(driver.closes == 4)
        let interrupted = CameraOperation(driver: driver) {}
        _ = try await interrupted.invoke(video)
        interrupted.finish(movie)
        do {
            _ = try await interrupted.invoke(.stop)
            preconditionFailure("Unexpected recording end accepted")
        } catch PluginError.cancelled {}
        precondition(!interrupted.lostRecording && !missing.lostRecording)
        precondition(driver.closes == 5)
    }

    /// A phone call right after the movie ended by itself, before anything has
    /// told the operation, while the file is being read, and afterwards.
    static func callsAtTheLimit() async throws {
        let driver = Driver()
        driver.onOpen = { $0.started() }
        let movie = CameraResult.media(temporaryFile(), mime: "video/quicktime", milliseconds: 2500)
        for stopsWhileReading in [true, false] {
            driver.reachedLimit = false
            let operation = CameraOperation(driver: driver) {}
            _ = try await operation.invoke(video)
            driver.reachedLimit = true
            operation.interrupt(.cancelled)
            if stopsWhileReading {
                driver.onStop = { [weak operation] in
                    operation?.interrupt(.cancelled)
                    operation?.finish(movie)
                }
            } else {
                driver.onStop = { preconditionFailure("Already finalized") }
                operation.finish(movie)
                operation.interrupt(.cancelled)
                operation.interrupt(.native)
            }
            guard case .media = try await operation.invoke(.stop) else {
                preconditionFailure("A call lost the finished movie")
            }
            precondition(!operation.lostRecording)
        }
    }

    static func finishedMovies() {
        let now = ContinuousClock.now
        let early = CameraOperation.keepFinished(until: now.advanced(by: .seconds(200)), now: now)
        precondition(early == .seconds(200), "A movie that ended early is kept until the app stops it")
        let last = CameraOperation.keepFinished(until: now.advanced(by: .seconds(10)), now: now)
        precondition(last == .seconds(30))
    }

    static func temporaryFile() -> CaptureFile {
        CaptureFile(url: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
    }

    static func fileLifetime() async throws {
        let url: URL
        do {
            let file = temporaryFile()
            url = file.url
            try Data().write(to: url)
            do {
                _ = try await file.digest()
                preconditionFailure("Accepted empty capture")
            } catch PluginError.native {}
            let bytes = Data(repeating: 91, count: 300_000)
            try bytes.write(to: url)
            let digest = try await file.digest()
            let expected = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
            precondition(digest.count == bytes.count && digest.sha == expected)
        }
        precondition(!FileManager.default.fileExists(atPath: url.path))
    }
}
