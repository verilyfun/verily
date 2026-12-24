import Foundation
import LeptosKitBridge

enum EvidenceKind: UInt32, Sendable {
    case photo, video, audio

    init?(mime: String) {
        switch mime {
        case "image/jpeg", "image/png", "image/heic", "image/webp": self = .photo
        case "video/mp4", "video/quicktime", "video/webm": self = .video
        case "audio/mp4", "audio/m4a", "audio/aac", "audio/wav", "audio/ogg", "audio/webm": self = .audio
        default: return nil
        }
    }
}

enum EvidenceRequest: Sendable {
    static let maxStringBytes = 4096
    static let maxPayloadBytes = 4 + maxStringBytes + 4 + 8

    case local(CaptureFile, EvidenceKind)
    case remote(ReviewLink)

    init(method: UInt32, data: Data, capture: (String) -> (CaptureFile, String)?) throws {
        guard data.count >= 4 else { throw PluginError.invalidArgument }
        let length = data.withUnsafeBytes { Int(UInt32(littleEndian: $0.loadUnaligned(as: UInt32.self))) }
        let end = 4 + length
        guard (1...Self.maxStringBytes).contains(length), data.count == end + (method == 11 ? 12 : 0),
              let value = String(bytes: data.dropFirst(4).prefix(length), encoding: .utf8)
        else { throw PluginError.invalidArgument }
        switch method {
        case 10:
            guard UUID(uuidString: value) != nil, let (file, mime) = capture(value),
                  let kind = EvidenceKind(mime: mime) else { throw PluginError.invalidArgument }
            self = .local(file, kind)
        case 11:
            let raw = data.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: end, as: UInt32.self) }
            let expiry = data.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: end + 4, as: UInt64.self) }
            guard let kind = EvidenceKind(rawValue: UInt32(littleEndian: raw)) else {
                throw PluginError.invalidArgument
            }
            self = .remote(try ReviewLink(value, kind: kind, milliseconds: UInt64(littleEndian: expiry)))
        default: throw PluginError.invalidArgument
        }
    }
}

/// Match the server's path-style B2 presigner. Only B2 can authenticate the signature.
struct ReviewLink: Sendable {
    let url: URL
    let kind: EvidenceKind
    let expires: Date
    let version: String

    init(_ raw: String, kind: EvidenceKind, milliseconds: UInt64) throws {
        guard let parts = URLComponents(string: raw, encodingInvalidCharacters: false),
              let url = parts.url, url.absoluteString == raw, parts.user == nil, parts.password == nil,
              parts.fragment == nil, parts.percentEncodedHost == parts.host, let items = parts.queryItems,
              ["jpg", "png", "heic", "webp", "mov", "mp4", "webm", "m4a", "aac", "wav", "ogg", "weba"]
                .contains(url.pathExtension) else { throw PluginError.invalidArgument }
        var query = [String: String]()
        for item in items {
            guard let value = item.value, !value.isEmpty, query[item.name] == nil else {
                throw PluginError.invalidArgument
            }
            query[item.name] = value
        }
        guard let version = query["versionId"], version.lowercased() != "null",
              version.wholeMatch(of: /[A-Za-z0-9_.!~-]{1,128}/) != nil else { throw PluginError.invalidArgument }
        let expiry = Date(timeIntervalSince1970: Double(milliseconds) / 1000)
        guard expiry > Date(), expiry.timeIntervalSinceNow <= 300 else { throw PluginError.invalidArgument }
        self.url = url
        self.kind = kind
        self.version = version
        #if DEBUG
        let localPath = #/\/_verily/local-evidence/action-evidence/[A-Za-z0-9_/-]+\.[a-z0-9]+/#
        if parts.scheme == "http", let host = parts.host, ["localhost", "127.0.0.1", "[::1]"].contains(host),
           parts.port == 8184, query.count == 3, query["expires"] == String(milliseconds),
           query["signature"]?.wholeMatch(of: /[A-Za-z0-9_-]{43}/) != nil,
           parts.percentEncodedPath.wholeMatch(of: localPath) != nil {
            expires = expiry
            return
        }
        #endif
        let signedExpiry = try Self.signedExpiry(parts, query)
        // The signature is stamped to whole seconds and the wire deadline to milliseconds.
        guard signedExpiry > Date(), expiry.timeIntervalSince(signedExpiry) < 1 else {
            throw PluginError.invalidArgument
        }
        expires = min(expiry, signedExpiry)
    }

    private static func signedExpiry(_ parts: URLComponents, _ query: [String: String]) throws -> Date {
        guard parts.scheme == "https", parts.port == nil, let host = parts.host,
              let match = host.wholeMatch(of: /s3\.([a-z0-9-]+)\.backblazeb2\.com/),
              parts.percentEncodedPath
                .wholeMatch(of: #/\/[A-Za-z0-9-]+/action-evidence/[A-Za-z0-9_/-]+\.[a-z0-9]+/#) != nil,
              query.count == 7, query["X-Amz-Algorithm"] == "AWS4-HMAC-SHA256",
              query["X-Amz-SignedHeaders"] == "host",
              query["X-Amz-Signature"]?.wholeMatch(of: /[a-f0-9]{64}/) != nil,
              let stamp = query["X-Amz-Date"], stamp.wholeMatch(of: /[0-9]{8}T[0-9]{6}Z/) != nil,
              let scope = query["X-Amz-Credential"]?.components(separatedBy: "/"),
              scope.count == 5, !scope[0].isEmpty,
              scope.dropFirst() == [String(stamp.prefix(8)), String(match.1), "s3", "aws4_request"],
              let ttl = Int(query["X-Amz-Expires"] ?? ""), (1...300).contains(ttl)
        else { throw PluginError.invalidArgument }
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        guard let date = formatter.date(from: stamp), date <= Date() else { throw PluginError.invalidArgument }
        return date.addingTimeInterval(TimeInterval(ttl))
    }
}
