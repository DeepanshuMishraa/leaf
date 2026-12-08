// Debounces source edits and runs the project's build in the launch directory.
import CoreServices
import Foundation

final class SourceWatch {
    private var stream: FSEventStreamRef?
    private var pending: DispatchWorkItem?
    private let changed: () -> Void
    private let root: URL

    init(root: URL, changed: @escaping () -> Void) throws {
        self.root = root
        self.changed = changed
        var context = FSEventStreamContext()
        context.info = Unmanaged.passUnretained(self).toOpaque()
        let callback: FSEventStreamCallback = { _, info, _, paths, flags, _ in
            guard let info else { return }
            let watcher = Unmanaged<SourceWatch>.fromOpaque(info).takeUnretainedValue()
            let paths = unsafeBitCast(paths, to: NSArray.self) as? [String] ?? []
            for (index, path) in paths.enumerated() where watcher.isChange(path, flags[index]) {
                watcher.schedule()
                break
            }
        }
        let options = kFSEventStreamCreateFlagUseCFTypes | kFSEventStreamCreateFlagFileEvents |
                      kFSEventStreamCreateFlagNoDefer
        guard let stream = FSEventStreamCreate(nil, callback, &context, [root.path] as CFArray,
                                              FSEventStreamEventId(kFSEventStreamEventIdSinceNow),
                                              0.15, FSEventStreamCreateFlags(options)) else {
            throw PreviewError("Couldn't watch \(root.path).")
        }
        FSEventStreamSetDispatchQueue(stream, .main)
        guard FSEventStreamStart(stream) else {
            FSEventStreamInvalidate(stream)
            FSEventStreamRelease(stream)
            throw PreviewError("Couldn't start watching \(root.path).")
        }
        self.stream = stream
    }

    deinit {
        pending?.cancel()
        if let stream {
            FSEventStreamStop(stream)
            FSEventStreamInvalidate(stream)
            FSEventStreamRelease(stream)
        }
    }

    private func isChange(_ path: String, _ flags: FSEventStreamEventFlags) -> Bool {
        let changes = kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemRemoved |
                      kFSEventStreamEventFlagItemRenamed | kFSEventStreamEventFlagItemModified |
                      kFSEventStreamEventFlagMustScanSubDirs
        guard flags & FSEventStreamEventFlags(changes) != 0 else { return false }
        let relative = path.hasPrefix(root.path + "/") ? String(path.dropFirst(root.path.count + 1)) : ""
        let directories: Set<Substring> = [".git", ".build", ".swiftpm", "DerivedData", "target", "node_modules"]
        return !relative.split(separator: "/").contains { directories.contains($0) || $0.hasSuffix(".app") }
    }

    private func schedule() {
        pending?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.changed() }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: work)
    }
}
