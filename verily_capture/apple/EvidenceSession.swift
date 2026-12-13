import Foundation
import LeptosKitBridge

/// Only a user dismissal returns a byte. Interruption and expiry always fail,
/// even if a frame was displayed before the interruption.
@MainActor
final class EvidenceSession {
    private let deadline: Date
    private var pending: CheckedContinuation<Data, Error>?
    private var timer: Task<Void, Never>?
    private var cleanup: (() -> Void)?
    private var viewed = false

    init(deadline: Date) {
        self.deadline = deadline
    }

    func run(open: () throws -> Void, cleanup: @escaping () -> Void) async throws -> Data {
        guard !Task.isCancelled, deadline > Date() else { throw PluginError.cancelled }
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { reply in
                pending = reply
                self.cleanup = cleanup
                scheduleTimeout(after: min(75, deadline.timeIntervalSinceNow))
                do {
                    try open()
                } catch {
                    finish(.unavailable)
                }
            }
        } onCancel: {
            Task { @MainActor in self.finish(.cancelled) }
        }
    }

    private func scheduleTimeout(after delay: TimeInterval) {
        timer?.cancel()
        timer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            if !Task.isCancelled { self?.finish(.cancelled) }
        }
    }

    func displayed() {
        guard !viewed, pending != nil else { return }
        guard deadline > Date() else { return finish(.cancelled) }
        viewed = true
        scheduleTimeout(after: deadline.timeIntervalSinceNow)
    }

    func finish(_ error: PluginError? = nil) {
        guard let reply = pending else { return }
        pending = nil
        timer?.cancel()
        cleanup?()
        cleanup = nil
        if let error {
            reply.resume(throwing: error)
        } else if deadline <= Date() {
            reply.resume(throwing: PluginError.cancelled)
        } else {
            reply.resume(returning: Data([viewed ? 1 : 0]))
        }
    }
}
