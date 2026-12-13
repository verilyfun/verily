import AVFoundation
import UIKit

/// Photo and scan own the screen. Video leaves the guest's spoken challenge
/// and Stop action available below the viewfinder.
@MainActor
final class CameraPreview: UIView {
    private let preview = AVCaptureVideoPreviewLayer()
    private let shutter = UIButton(type: .system)
    private var cancel: () -> Void
    private var rotation: AVCaptureDevice.RotationCoordinator?

    init(in host: UIView, video: Bool, cancel: @escaping () -> Void) {
        self.cancel = cancel
        super.init(frame: .zero)
        backgroundColor = .systemBackground
        overrideUserInterfaceStyle = .dark
        accessibilityViewIsModal = !video
        preview.videoGravity = .resizeAspect
        layer.addSublayer(preview)
        clipsToBounds = true
        translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(self)
        let safe = host.safeAreaLayoutGuide
        if video {
            layer.cornerRadius = 12
            NSLayoutConstraint.activate([
                topAnchor.constraint(equalTo: safe.topAnchor, constant: 12),
                trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -16),
                widthAnchor.constraint(equalTo: safe.widthAnchor, multiplier: 0.42),
                heightAnchor.constraint(equalTo: safe.heightAnchor, multiplier: 0.38)
            ])
        } else {
            NSLayoutConstraint.activate([
                leadingAnchor.constraint(equalTo: host.leadingAnchor),
                trailingAnchor.constraint(equalTo: host.trailingAnchor),
                topAnchor.constraint(equalTo: host.topAnchor),
                bottomAnchor.constraint(equalTo: host.bottomAnchor)
            ])
        }
        let close = UIButton(type: .close)
        close.addAction(UIAction { _ in cancel() }, for: .touchUpInside)
        install(close, size: 44)
        NSLayoutConstraint.activate([
            close.topAnchor.constraint(equalTo: safeAreaLayoutGuide.topAnchor, constant: 8),
            close.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor, constant: 8)
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { nil }

    func attach(_ session: AVCaptureSession, device: AVCaptureDevice) {
        preview.session = session
        rotation = AVCaptureDevice.RotationCoordinator(device: device, previewLayer: preview)
        setNeedsLayout()
    }

    var captureAngle: CGFloat {
        rotation?.videoRotationAngleForHorizonLevelCapture ?? 0
    }

    var isPreviewing: Bool { preview.isPreviewing && !preview.bounds.isEmpty }

    func enableShutter(_ capture: @escaping () -> Void) {
        shutter.configuration = .filled()
        shutter.configuration?.baseBackgroundColor = .label
        shutter.configuration?.baseForegroundColor = .systemBackground
        shutter.configuration?.cornerStyle = .capsule
        shutter.configuration?.image = UIImage(systemName: "camera.fill")
        shutter.accessibilityLabel = shutter.configuration?.image?.accessibilityLabel
        shutter.addAction(UIAction { [weak shutter] _ in
            shutter?.isEnabled = false
            capture()
        }, for: .touchUpInside)
        install(shutter, size: 64)
        NSLayoutConstraint.activate([
            shutter.centerXAnchor.constraint(equalTo: centerXAnchor),
            shutter.bottomAnchor.constraint(equalTo: safeAreaLayoutGuide.bottomAnchor, constant: -16)
        ])
    }

    private func install(_ button: UIButton, size: CGFloat) {
        button.translatesAutoresizingMaskIntoConstraints = false
        addSubview(button)
        NSLayoutConstraint.activate([
            button.widthAnchor.constraint(equalToConstant: size),
            button.heightAnchor.constraint(equalToConstant: size)
        ])
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        preview.frame = bounds
        if let angle = rotation?.videoRotationAngleForHorizonLevelPreview,
           let connection = preview.connection, connection.isVideoRotationAngleSupported(angle) {
            connection.videoRotationAngle = angle
        }
    }

    func dismiss() {
        cancel = {}
        removeFromSuperview()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil { cancel() }
    }
}
