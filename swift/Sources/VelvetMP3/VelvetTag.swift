import CVelvetMP3
import Foundation

/// An ID3v2.3 tag: what a player shows, and chapters.
public struct VelvetTag: Equatable, Sendable {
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
        let tag = velvet_tag_new()
        defer { velvet_tag_free(tag) }
        func check(_ status: velvet_status) throws {
            guard status == VELVET_OK else { throw VelvetEncoder.Failure(code: status.rawValue) }
        }
        func ms(_ seconds: TimeInterval) -> UInt32 {
            UInt32(min(max(seconds.isFinite ? seconds * 1000 : 0, 0), 4e9).rounded())
        }
        let usual = [("TIT2", title), ("TPE1", artist), ("TALB", album), ("TYER", year), ("TRCK", track), ("TCON", genre), ("COMM", comment)]
        for (name, text) in usual + other.sorted(by: { $0.key < $1.key }).map({ ($0.key, Optional($0.value)) }) {
            if let text { try check(velvet_tag_text(tag, name, text)) }
        }
        if let cover {
            try check(cover.withUnsafeBytes { velvet_tag_cover(tag, $0.bindMemory(to: UInt8.self).baseAddress, $0.count) })
        }
        for c in chapters {
            func add(_ image: UnsafeRawBufferPointer?) -> velvet_status {
                velvet_tag_chapter(tag, ms(c.start), c.title, c.link?.absoluteString, image?.bindMemory(to: UInt8.self).baseAddress, image?.count ?? 0)
            }
            try check(c.image.map { $0.withUnsafeBytes { add($0) } } ?? add(nil))
        }
        var size = 0
        guard let bytes = velvet_tag_bytes(tag, ms(duration), &size) else { throw VelvetEncoder.Failure(code: VELVET_BAD_TAG.rawValue) }
        return Data(bytes: bytes, count: size)
    }
}
