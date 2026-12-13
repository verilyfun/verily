import AVFoundation
import ImageIO
import LeptosKitBridge
import UniformTypeIdentifiers

enum EvidenceMedia {
    /// Decode off the main actor and cap the image that will be retained for display.
    static func photo(_ url: URL) async throws -> CGImage {
        guard url.isFileURL, let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let type = CGImageSourceGetType(source) as String?,
              [UTType.jpeg, .png, .webP].contains(where: { $0.identifier == type }),
              CGImageSourceGetCount(source) == 1,
              let metadata = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = metadata[kCGImagePropertyPixelWidth] as? Int,
              let height = metadata[kCGImagePropertyPixelHeight] as? Int,
              width > 0, height > 0, width <= 64_000_000 / height else { throw PluginError.native }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 3072,
            kCGImageSourceShouldCacheImmediately: true
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary),
              CGImageSourceGetStatusAtIndex(source, 0) == .statusComplete else { throw PluginError.native }
        return image
    }

    static func recording(_ url: URL, kind: EvidenceKind) async throws -> AVURLAsset {
        guard url.isFileURL else { throw PluginError.native }
        // Even a local movie can contain references to another file or a remote resource.
        let asset = AVURLAsset(url: url, options: [
            AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue
        ])
        let duration = try await asset.load(.duration).seconds
        let video = try await asset.loadTracks(withMediaType: .video)
        let audio = try await asset.loadTracks(withMediaType: .audio)
        guard duration.isFinite, duration > 0,
              (kind == .video && !video.isEmpty) || (kind == .audio && video.isEmpty && !audio.isEmpty),
              try await asset.load(.isPlayable) else { throw PluginError.native }
        return asset
    }
}
