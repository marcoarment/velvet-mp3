import CFMP3
import Foundation

/// An ID3v2.3 tag: what a player shows, and chapters.
public struct MP3Tag: Equatable, Sendable {
    /// A chapter lasts until the next one starts.
    public struct Chapter: Equatable, Sendable {
        /// Seconds.
        public var start: TimeInterval
        public var title: String
        public var link: URL?
        /// JPEG or PNG.
        public var image: Data?

        public init(start: TimeInterval, title: String, link: URL? = nil, image: Data? = nil) {
            self.start = start
            self.title = title
            self.link = link
            self.image = image
        }
    }

    public var title: String?
    public var artist: String?
    public var album: String?
    public var year: String?
    public var track: String?
    public var genre: String?
    public var comment: String?
    /// Other text frames by name, such as `TCOM` for the composer.
    public var other: [String: String] = [:]
    /// JPEG or PNG.
    public var cover: Data?
    /// In any order.
    public var chapters: [Chapter] = []

    public init() {}

    /// The bytes that go in front of the stream; none for an empty tag.
    /// - Parameter duration: Seconds. It says where the last chapter ends, and does not change the size.
    public func data(duration: TimeInterval) throws -> Data {
        let tag = fmp3_tag_new()
        defer { fmp3_tag_free(tag) }
        func check(_ status: fmp3_status) throws {
            guard status == FMP3_OK else { throw MP3Encoder.Failure(code: status.rawValue) }
        }
        func ms(_ seconds: TimeInterval) -> UInt32 {
            UInt32(min(max(seconds.isFinite ? seconds * 1000 : 0, 0), 4e9).rounded())
        }
        let usual = [("TIT2", title), ("TPE1", artist), ("TALB", album), ("TYER", year), ("TRCK", track), ("TCON", genre), ("COMM", comment)]
        for (name, text) in usual + other.sorted(by: { $0.key < $1.key }).map({ ($0.key, Optional($0.value)) }) {
            if let text { try check(fmp3_tag_text(tag, name, text)) }
        }
        if let cover {
            try check(cover.withUnsafeBytes { fmp3_tag_cover(tag, $0.bindMemory(to: UInt8.self).baseAddress, $0.count) })
        }
        for c in chapters {
            func add(_ image: UnsafeRawBufferPointer?) -> fmp3_status {
                fmp3_tag_chapter(tag, ms(c.start), c.title, c.link?.absoluteString, image?.bindMemory(to: UInt8.self).baseAddress, image?.count ?? 0)
            }
            try check(c.image.map { $0.withUnsafeBytes { add($0) } } ?? add(nil))
        }
        var size = 0
        guard let bytes = fmp3_tag_bytes(tag, ms(duration), &size) else { throw MP3Encoder.Failure(code: FMP3_BAD_TAG.rawValue) }
        return Data(bytes: bytes, count: size)
    }
}
