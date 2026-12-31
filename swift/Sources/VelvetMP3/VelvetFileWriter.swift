import Foundation

#if canImport(AVFAudio)
import AVFAudio
#endif

/// Writes an MP3 file. The file is complete only after `close()`; after an error it is yours to delete.
public final class VelvetFileWriter {
    private let encoder: VelvetEncoder
    private let file: FileHandle
    private let tag: VelvetTag
    /// Samples per channel so far.
    private var frames = 0

    public init(url: URL, encoder: VelvetEncoder, tag: VelvetTag = VelvetTag()) throws {
        self.tag = tag
        guard FileManager.default.createFile(atPath: url.path, contents: try tag.data(duration: 0)) else {
            throw CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: url.path])
        }
        do {
            file = try FileHandle(forWritingTo: url)
            try file.seekToEnd()
        } catch {
            try? FileManager.default.removeItem(at: url)
            throw error
        }
        self.encoder = encoder
    }

    /// Counts the samples only when the encoder has taken them.
    private func write(_ data: Data, frames added: Int) throws {
        frames += added
        try file.write(contentsOf: data)
    }

    public func write(interleaved pcm: [Float]) throws {
        try write(encoder.push(interleaved: pcm), frames: pcm.count / encoder.channels)
    }

    public func write(interleaved pcm: [Int16]) throws {
        try write(encoder.push(interleaved: pcm), frames: pcm.count / encoder.channels)
    }

    public func close() throws {
        let end = try encoder.finish()
        try file.write(contentsOf: end.data)
        try file.seek(toOffset: 0)
        // the length of the last chapter is known only now
        try file.write(contentsOf: tag.data(duration: Double(frames) / Double(encoder.sampleRate)))
        try file.write(contentsOf: end.header)
        try file.close()
    }

    #if canImport(AVFAudio)
    public func write(_ buffer: AVAudioPCMBuffer) throws {
        try write(encoder.push(buffer), frames: Int(buffer.frameLength))
    }

    /// Encodes an audio file that the system can read. It must have one or two channels and a sample rate that
    /// `VelvetEncoder` takes; anything else throws before a file is made. Stops when the task is cancelled.
    ///
    /// The MP3 is written beside the destination under another name and moved there at the end. So after an error or
    /// a cancellation there is no new file, and a file that was at the destination before is still whole.
    /// The destination must not be the source: that throws `VelvetEncoder.Failure.sameFile`.
    /// - Parameters:
    ///   - mono: Mix two channels down to one.
    ///   - progress: Gets values up to 1.
    public static func convert(
        _ source: URL, to destination: URL, mode: VelvetEncoder.Mode = .quality(2), mono: Bool = false, threads: Int = 0, outputRate: Int? = nil,
        tag: VelvetTag = VelvetTag(), progress: (Double) -> Void = { _ in }
    ) throws {
        // a link is followed, as writing to it would
        let destination = destination.resolvingSymlinksInPath()
        guard !same(source, destination) else { throw VelvetEncoder.Failure.sameFile }
        let audio = try AVAudioFile(forReading: source)
        let format = audio.processingFormat
        let mix = mono && format.channelCount == 2
        let encoder = try VelvetEncoder(
            sampleRate: Int(format.sampleRate), channels: mix ? 1 : Int(format.channelCount), mode: mode, threads: threads, outputRate: outputRate)
        let unfinished = destination.deletingLastPathComponent().appendingPathComponent(".\(UUID().uuidString).part")
        let writer = try VelvetFileWriter(url: unfinished, encoder: encoder, tag: tag)
        do {
            guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1 << 18) else { throw CocoaError(.fileReadUnknown) }
            while audio.framePosition < audio.length {
                try Task.checkCancellation()
                try audio.read(into: buffer)
                guard buffer.frameLength > 0 else { break }
                // files are read as separate channels of floats
                if mix, let pcm = buffer.floatChannelData {
                    try writer.write(interleaved: (0..<Int(buffer.frameLength)).map { 0.5 * (pcm[0][$0] + pcm[1][$0]) })
                } else {
                    try writer.write(buffer)
                }
                progress(Double(audio.framePosition) / Double(audio.length))
            }
            try writer.close()
            // takes the place of an older file in one step
            if rename(unfinished.path, destination.path) != 0 {
                let why = POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
                throw CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: destination.path, NSUnderlyingErrorKey: why])
            }
        } catch {
            try? FileManager.default.removeItem(at: unfinished)
            throw error
        }
    }

    /// Whether both are one file: by another spelling of the path, a link, or a second name.
    private static func same(_ a: URL, _ b: URL) -> Bool {
        let a = a.resolvingSymlinksInPath().standardizedFileURL, b = b.resolvingSymlinksInPath().standardizedFileURL
        if a.path == b.path { return true }
        func id(_ url: URL) -> NSObjectProtocol? { (try? url.resourceValues(forKeys: [.fileResourceIdentifierKey]))?.fileResourceIdentifier }
        guard let x = id(a), let y = id(b) else { return false }
        return x.isEqual(y)
    }
    #endif
}
