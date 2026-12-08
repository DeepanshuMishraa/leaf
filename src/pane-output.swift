import Foundation

/// What goes to leaf, framed, from one queue so messages never interleave.
final class LeafOutput {
    let queue = DispatchQueue(label: "leaf.surface.output")

    /// Queues a message; `written` runs on the queue once it's out.
    func send(kind: UInt8, _ body: Data, written: (() -> Void)? = nil) {
        var header = Data([kind])
        var length = UInt32(body.count).littleEndian
        header.append(Data(bytes: &length, count: 4))
        queue.async {
            do {
                // Keep frame-sized payloads out of a second concatenated
                // allocation. At Retina terminal sizes that temporary can
                // be tens of megabytes per capture.
                try FileHandle.standardOutput.write(contentsOf: header)
                try FileHandle.standardOutput.write(contentsOf: body)
            } catch {
                // leaf is gone, and with it the pane.
                exit(0)
            }
            written?()
        }
    }

    /// Sends one JSON object; false when it can't be encoded.
    func tell(_ object: [String: Any]) -> Bool {
        guard let data = try? JSONSerialization.data(withJSONObject: object) else { return false }
        send(kind: UInt8(ascii: "J"), data)
        return true
    }

    /// Tells leaf the person closed the pane, then quits once that's out.
    func close() {
        _ = tell(["closed": [String: Any]()])
        queue.async { exit(0) }
    }
}
