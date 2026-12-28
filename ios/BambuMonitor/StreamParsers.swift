import Foundation

/// A blank line dispatches an SSE record. Keepalives and unknown events are harmless.
struct StateEventParser {
    private var line = Data()
    private var data = Data()
    private var event = ""
    private var afterCR = false
    private let maximum = 256 * 1024

    mutating func accept(_ byte: UInt8) throws -> Data? {
        if byte == 10 && afterCR {
            afterCR = false
            return nil
        }
        afterCR = byte == 13
        guard byte == 10 || byte == 13 else {
            guard line.count + data.count < maximum else { throw APIError.invalidStream }
            line.append(byte)
            return nil
        }
        defer { line.removeAll(keepingCapacity: true) }
        if line.isEmpty {
            defer {
                data.removeAll(keepingCapacity: true)
                event = ""
            }
            return event == "printer_state" && !data.isEmpty ? data : nil
        }
        guard line.first != 58, let colon = line.firstIndex(of: 58) else { return nil }
        let field = line[..<colon]
        var value = line[(colon + 1)...]
        if value.first == 32 { value = value.dropFirst() }
        if field.elementsEqual("event".utf8) {
            event = String(decoding: value, as: UTF8.self)
        } else if field.elementsEqual("data".utf8) {
            if !data.isEmpty { data.append(10) }
            data.append(value)
        }
        return nil
    }
}

/// Read the Content-Length of each part. A JPEG can span multiple callbacks.
struct MJPEGParser {
    private var buffer = Data()
    private var expected: Int?
    private static let end = Data("\r\n\r\n".utf8)
    private static let maxFrame = 2 * 1024 * 1024
    private static let maxHeader = 4096

    // URLSession can consume multipart headers and deliver one response per JPEG.
    mutating func beginPart(length: Int64) throws {
        guard (4...Int64(Self.maxFrame)).contains(length) else { throw APIError.invalidStream }
        // The previous slice may still back the displayed image. Start at index zero.
        buffer = Data()
        expected = Int(length)
    }

    mutating func accept(_ chunk: Data, frame: (Data) -> Void) throws {
        buffer.append(chunk)
        while !buffer.isEmpty {
            if expected == nil {
                guard let end = buffer.range(of: Self.end) else {
                    guard buffer.count <= Self.maxHeader else { throw APIError.invalidStream }
                    return
                }
                let header = buffer[..<end.lowerBound]
                guard header.count <= Self.maxHeader, let text = String(data: header, encoding: .ascii) else {
                    throw APIError.invalidStream
                }
                let lines = text.components(separatedBy: "\r\n").filter { !$0.isEmpty }
                guard lines.first == "--frame",
                    let length = lines.first(where: { $0.lowercased().hasPrefix("content-length:") }),
                    let count = Int(
                        length.dropFirst("content-length:".count).trimmingCharacters(in: .whitespaces)),
                    (4...Self.maxFrame).contains(count)
                else { throw APIError.invalidStream }
                buffer.removeSubrange(..<end.upperBound)
                expected = count
            }
            guard let count = expected, buffer.count >= count else { return }
            let image = buffer.prefix(count)
            guard image.starts(with: [255, 216, 255]), image.suffix(2).elementsEqual([255, 217]) else {
                throw APIError.invalidStream
            }
            frame(Data(image))
            buffer.removeFirst(count)
            expected = nil
        }
    }
}
