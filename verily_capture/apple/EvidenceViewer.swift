import AVFoundation
import LeptosKitBridge
import UIKit

/// A single in-app surface owns loading, display and playback. The close button
/// stays available while the private copy is downloading or being decoded.
@MainActor
final class EvidenceViewer: UIView {
    private let request: EvidenceRequest
    private let session: EvidenceSession
    private let image = UIImageView()
    private let movie = AVPlayerLayer()
    private let spinner = UIActivityIndicatorView(style: .large)
    private let toggle = UIButton(type: .system)
    private let progress = UIProgressView()
    private var loading: Task<Void, Never>?
    private var file: CaptureFile?
    private var kind: EvidenceKind?
    private var frames: CADisplayLink?
    private var firstPhotoFrame = false
    private var audioActive = false
    private var observers: [NSObjectProtocol] = []

    init(request: EvidenceRequest) {
        self.request = request
        switch request {
        case .local: session = EvidenceSession(deadline: Date().addingTimeInterval(600))
        case .remote(let link): session = EvidenceSession(deadline: link.expires)
        }
        super.init(frame: .zero)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { nil }

    func show() async throws -> Data {
        try await session.run(open: {
            try attach()
            loading = Task { [weak self, request] in
                do {
                    switch request {
                    case let .local(file, kind):
                        try await self?.display(file, kind: kind)
                    case .remote(let link):
                        let file = try await link.download()
                        try Task.checkCancellation()
                        try await self?.display(file, kind: link.kind)
                    }
                } catch {
                    self?.session.finish(.native)
                }
            }
        }, cleanup: { [weak self] in self?.stop() })
    }

    func cancel() { session.finish(.cancelled) }

    private func attach() throws {
        let windows = UIApplication.shared.connectedScenes.compactMap { scene in
            scene.activationState == .foregroundActive ? (scene as? UIWindowScene)?.keyWindow : nil
        }
        guard windows.count == 1, let window = windows.first, let scene = window.windowScene,
              let owner = window.rootViewController, owner.presentedViewController == nil,
              let host = owner.viewIfLoaded, host.window === window else { throw PluginError.unavailable }
        observe(UIScene.willDeactivateNotification, object: scene)
        observe(UIWindow.didResignKeyNotification, object: window)
        frame = host.bounds
        autoresizingMask = [.flexibleWidth, .flexibleHeight]
        overrideUserInterfaceStyle = .dark
        backgroundColor = .systemBackground
        tintColor = .label
        accessibilityViewIsModal = true
        host.addSubview(self)
        installControls()
        let link = CADisplayLink(target: self, selector: #selector(frameDisplayed))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 10, maximum: 15)
        link.add(to: .main, forMode: .common)
        frames = link
    }

    private func installControls() {
        image.contentMode = .scaleAspectFit
        image.layer.addSublayer(movie)
        movie.videoGravity = .resizeAspect
        let close = UIButton(type: .close)
        close.addAction(UIAction { [weak self] _ in self?.session.finish() }, for: .touchUpInside)
        toggle.addAction(UIAction { [weak self] _ in self?.togglePlayback() }, for: .touchUpInside)
        toggle.isHidden = true
        progress.isHidden = true
        for control in [image, spinner, close, toggle, progress] {
            control.translatesAutoresizingMaskIntoConstraints = false
            addSubview(control)
        }
        let safe = safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            close.topAnchor.constraint(equalTo: safe.topAnchor, constant: 8),
            close.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: 8),
            close.heightAnchor.constraint(equalToConstant: 44),
            close.widthAnchor.constraint(equalToConstant: 44),
            image.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            image.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            image.topAnchor.constraint(equalTo: close.bottomAnchor),
            image.bottomAnchor.constraint(equalTo: toggle.topAnchor),
            spinner.centerXAnchor.constraint(equalTo: centerXAnchor),
            spinner.centerYAnchor.constraint(equalTo: centerYAnchor),
            toggle.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: 8),
            toggle.bottomAnchor.constraint(equalTo: safe.bottomAnchor, constant: -8),
            toggle.widthAnchor.constraint(equalToConstant: 52),
            toggle.heightAnchor.constraint(equalToConstant: 52),
            progress.leadingAnchor.constraint(equalTo: toggle.trailingAnchor, constant: 8),
            progress.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -16),
            progress.centerYAnchor.constraint(equalTo: toggle.centerYAnchor)
        ])
        spinner.startAnimating()
        UIAccessibility.post(notification: .screenChanged, argument: close)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        movie.frame = image.bounds
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil { cancel() }
    }

    override func accessibilityPerformEscape() -> Bool {
        session.finish()
        return true
    }

    private func observe(_ name: Notification.Name, object: AnyObject) {
        let token = NotificationCenter.default.addObserver(
            forName: name, object: object, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.cancel() }
        }
        observers.append(token)
    }

    private func display(_ file: CaptureFile, kind: EvidenceKind) async throws {
        let url = file.url
        let values = try url.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey])
        guard url.isFileURL, values.isRegularFile == true,
              (1...ReviewLink.byteLimit).contains(values.fileSize ?? 0) else { throw PluginError.native }
        self.file = file
        self.kind = kind
        if kind == .photo {
            let photo = try await EvidenceMedia.photo(url)
            try Task.checkCancellation()
            image.image = UIImage(cgImage: photo)
            spinner.stopAnimating()
            return
        }
        let asset = try await EvidenceMedia.recording(url, kind: kind)
        try Task.checkCancellation()
        let audio = AVAudioSession.sharedInstance()
        try audio.setCategory(.playback)
        try audio.setActive(true)
        audioActive = true
        observe(AVAudioSession.interruptionNotification, object: audio)
        let item = AVPlayerItem(asset: asset)
        observe(AVPlayerItem.failedToPlayToEndTimeNotification, object: item)
        let player = AVPlayer(playerItem: item)
        player.allowsExternalPlayback = false
        movie.player = player
        if kind == .audio { image.image = UIImage(systemName: "waveform") }
        player.play()
    }

    @objc private func frameDisplayed() {
        if case .remote(let link) = request, link.expires <= Date() { return cancel() }
        guard let window, window.isKeyWindow, window.windowScene?.activationState == .foregroundActive,
              window.rootViewController?.presentedViewController == nil,
              superview?.subviews.last === self else { return cancel() }
        guard !image.bounds.isEmpty, let kind else { return }
        if kind == .photo {
            guard image.image != nil else { return }
            // Wait for a full display interval with the decoded image attached.
            if firstPhotoFrame { session.displayed() }
            firstPhotoFrame = true
            return
        }
        updatePlayback(kind)
    }

    private func updatePlayback(_ kind: EvidenceKind) {
        guard let player = movie.player, let item = player.currentItem else { return }
        guard player.status != .failed, item.status != .failed else { return session.finish(.native) }
        guard item.status == .readyToPlay, kind == .audio || movie.isReadyForDisplay else { return }
        let playing = player.timeControlStatus == .playing
        let position = player.currentTime().seconds
        if playing && position > 0 { session.displayed() }
        spinner.stopAnimating()
        progress.isHidden = false
        toggle.isHidden = false
        if !item.duration.isIndefinite, item.duration.seconds > 0 {
            progress.progress = Float(position / item.duration.seconds)
        }
        if toggle.isSelected != playing || toggle.currentImage == nil {
            toggle.isSelected = playing
            let icon = UIImage(systemName: playing ? "pause.fill" : "play.fill")
            toggle.setImage(icon, for: .normal)
            toggle.accessibilityLabel = icon?.accessibilityLabel
        }
    }

    private func togglePlayback() {
        guard let player = movie.player else { return }
        if player.timeControlStatus == .playing {
            player.pause()
        } else {
            if progress.progress >= 1 { player.seek(to: .zero) }
            player.play()
        }
    }

    private func stop() {
        loading?.cancel()
        loading = nil
        frames?.invalidate()
        frames = nil
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        movie.player?.pause()
        movie.player?.replaceCurrentItem(with: nil)
        movie.player = nil
        if audioActive { try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation) }
        image.image = nil
        file = nil
        removeFromSuperview()
        UIAccessibility.post(notification: .screenChanged, argument: nil)
    }
}
