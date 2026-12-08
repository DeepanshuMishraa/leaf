// A live preview above one Rex block. Closing it detaches from the running app.
import AppKit
import CoreGraphics
import ScreenCaptureKit

struct AppOptions: Decodable {
    let target: String
    let build: String?
    let watch: URL?

    enum CodingKeys: String, CodingKey { case target, build, watch }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        target = try values.decode(String.self, forKey: .target)
        build = try values.decodeIfPresent(String.self, forKey: .build)
        watch = try values.decodeIfPresent(String.self, forKey: .watch).map { URL(fileURLWithPath: $0) }
    }

    func resolve() throws -> URL {
        if target.contains("/") || target.lowercased().hasSuffix(".app") {
            let path = (target as NSString).expandingTildeInPath
            let url = URL(fileURLWithPath: path).standardizedFileURL
            guard Bundle(url: url)?.executableURL != nil else {
                throw PreviewError("Couldn't open an app bundle at \(url.path).")
            }
            return url
        }
        guard let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: target) else {
            throw PreviewError("Couldn't find \(target). Pass its .app path to Leaf.")
        }
        return url.standardizedFileURL
    }
}

final class PreviewView: NSView {
    weak var pane: AppPane?
    var picture: AppFrame? { didSet { needsDisplay = true } }
    var mark: CGRect? { didSet { needsDisplay = true } }
    private var start: CGPoint?
    private var mouseTarget: AppWindow?
    private var down: CGPoint?
    private var dragged = false
    private let input = DispatchQueue(label: "leaf.app.input", qos: .userInteractive)
    private var pressed = Set<UInt16>()

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    private var fit: CGRect {
        guard let picture, bounds.width > 0, bounds.height > 0 else { return .zero }
        let size = picture.size
        let scale = min(bounds.width / size.width, bounds.height / size.height)
        let width = size.width * scale, height = size.height * scale
        return CGRect(x: (bounds.width - width) / 2, y: (bounds.height - height) / 2,
                      width: width, height: height)
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.black.withAlphaComponent(0.18).setFill()
        dirtyRect.fill()
        guard let picture else { return }
        let area = fit
        NSImage(cgImage: picture.image, size: picture.size).draw(in: area, from: .zero,
            operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
        if let mark {
            let rect = CGRect(x: area.minX + mark.minX * area.width, y: area.minY + mark.minY * area.height,
                              width: mark.width * area.width, height: mark.height * area.height)
            let color = NSColor.controlAccentColor
            color.withAlphaComponent(0.22).setFill()
            rect.fill()
            color.setStroke()
            let outline = NSBezierPath(rect: rect)
            outline.lineWidth = 2
            outline.stroke()
        }
    }

    private func fraction(_ event: NSEvent, clamped: Bool = false) -> CGPoint? {
        let area = fit
        let point = convert(event.locationInWindow, from: nil)
        guard area.width > 0, area.height > 0, clamped || area.contains(point) else { return nil }
        return CGPoint(x: min(1, max(0, (point.x - area.minX) / area.width)),
                       y: min(1, max(0, (point.y - area.minY) / area.height)))
    }

    override func mouseDown(with event: NSEvent) {
        guard let point = fraction(event), let pane else { return }
        if pane.isAsking {
            start = point
            mark = nil
            return
        }
        window?.makeFirstResponder(self)
        mouseTarget = pane.inputTarget()
        down = point
        dragged = false
    }

    override func mouseDragged(with event: NSEvent) {
        guard let point = fraction(event, clamped: true) else { return }
        if let start {
            mark = CGRect(x: min(start.x, point.x), y: min(start.y, point.y),
                          width: abs(start.x - point.x), height: abs(start.y - point.y))
        } else if let target = mouseTarget, target == pane?.activeWindow, let down {
            let flags = event.cgEvent?.flags ?? []
            let first = !dragged
            dragged = true
            input.async {
                if first { target.mouse(.leftMouseDown, at: down, button: .left, flags: flags) }
                target.mouse(.leftMouseDragged, at: point, button: .left, flags: flags)
            }
        }
    }

    override func mouseUp(with event: NSEvent) {
        defer { start = nil; mouseTarget = nil; down = nil }
        guard let point = fraction(event, clamped: true) else { return }
        if start != nil {
            if let mark, mark.width * fit.width < 4 || mark.height * fit.height < 4 { self.mark = nil }
            pane?.focusQuestion()
        } else if let target = mouseTarget, target == pane?.activeWindow, let down {
            let flags = event.cgEvent?.flags ?? []
            let count = event.clickCount
            let wasDragged = dragged
            input.async {
                if wasDragged {
                    target.mouse(.leftMouseUp, at: point, button: .left, flags: flags)
                } else {
                    target.click(at: down, count: count, flags: flags)
                }
            }
        }
    }

    override func scrollWheel(with event: NSEvent) {
        guard let point = fraction(event), pane?.isAsking == false,
              let target = pane?.inputTarget() else { return }
        input.async { target.scroll(event, at: point) }
    }

    func forwardKey(_ event: NSEvent) {
        if event.type == .keyDown { pressed.insert(event.keyCode) }
        if event.type == .keyUp && pressed.remove(event.keyCode) == nil { return }
        guard let target = pane?.inputTarget() else { return }
        input.async { target.key(event) }
    }
}

final class AppPane: PaneController, NSApplicationDelegate, NSWindowDelegate, NSTextFieldDelegate {
    private let options: AppOptions
    private let preview = PreviewView()
    private let status = NSTextField(wrappingLabelWithString: "")
    private let statusRow = NSStackView()
    private let heading = NSTextField(labelWithString: "")
    private let question = NSTextField()
    private let askStatus = NSTextField(wrappingLabelWithString: "")
    private let askBox = NSStackView()
    private let access = AppAccessibility()
    private var capture: WindowCapture?
    private var generation = 0
    private var recovering = false
    private var app: NSRunningApplication?
    private var url: URL?
    private var frame: AppFrame?
    private var paused = false
    private var askFrame: AppFrame?
    private var askGeneration = 0
    private var asking = false
    private var watcher: SourceWatch?
    private var watcherFailure: String?
    private var reloadTask: Task<Void, Never>?
    private var checkTask: Task<Void, Never>?
    private var building: Process?
    private var pendingBuild = false
    private(set) var activeWindow: AppWindow?
    private var inputAccess = false
    private lazy var allowCapture = makeButton("Allow Capture", #selector(requestCapture))
    private lazy var allowInput = makeButton("Allow Input", #selector(requestInput))
    private lazy var relaunchButton = makeButton("Relaunch", #selector(relaunch))
    var isAsking: Bool { askFrame != nil }

    init(session: String, block: String, options: AppOptions) {
        self.options = options
        super.init(session: session, block: block)
        preview.pane = self
    }

    override var focusTarget: NSView? { preview }
    override var reservedKeys: Set<Chord> { Set([Chord("shift+cmd+a")].compactMap { $0 }) }

    func applicationDidFinishLaunching(_ notification: Notification) {
        layoutPreview()
        window.delegate = self
        NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp, .flagsChanged]) { [weak self] event in
            guard let self, event.window === self.window else { return event }
            self.lastInputAt = Date()
            if event.type == .keyDown {
                if Chord(event) == Chord("shift+cmd+a") {
                    self.toggleAsk()
                    return nil
                }
                if self.handleRexKey(event) { return nil }
            }
            guard self.window.firstResponder === self.preview, !self.isAsking else { return event }
            self.preview.forwardKey(event)
            return nil
        }
        start()
        startCommands()
        if let watch = options.watch {
            do {
                watcher = try SourceWatch(root: watch) { [weak self] in
                    guard let self else { return }
                    if self.reloadTask != nil { self.pendingBuild = true }
                    else { self.beginReload(restart: true) }
                }
            } catch {
                watcherFailure = error.localizedDescription
            }
        }
        beginReload(restart: false)
        Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.check() }
    }

    func windowDidBecomeKey(_ notification: Notification) { windowBecameKey() }

    override func willShutDown() {
        watcher = nil
        if let building, building.isRunning { building.terminate() }
    }

    private func makeButton(_ title: String, _ action: Selector) -> NSButton {
        let button = NSButton(title: title, target: self, action: action)
        button.bezelStyle = .rounded
        button.controlSize = .small
        return button
    }

    private func layoutPreview() {
        root.wantsLayer = true
        window.contentView = root
        window.isReleasedWhenClosed = false
        heading.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .semibold)
        heading.stringValue = options.target
        heading.lineBreakMode = .byTruncatingMiddle
        heading.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let show = makeButton("Show App", #selector(showApp))
        let ask = makeButton("Ask", #selector(toggleAsk))
        ask.toolTip = "Ask about the window (⇧⌘A)"
        let buttons = NSStackView(views: [heading, allowCapture, allowInput, show, relaunchButton, ask])
        buttons.spacing = 6
        buttons.alignment = .centerY
        buttons.edgeInsets = NSEdgeInsets(top: 4, left: 8, bottom: 4, right: 8)
        buttons.setHuggingPriority(.defaultHigh, for: .vertical)
        allowCapture.isHidden = CGPreflightScreenCaptureAccess()
        inputAccess = AXIsProcessTrusted() && CGPreflightPostEventAccess()
        allowInput.isHidden = inputAccess

        status.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        status.textColor = .secondaryLabelColor
        statusRow.addArrangedSubview(status)
        statusRow.edgeInsets = NSEdgeInsets(top: 4, left: 8, bottom: 4, right: 8)

        question.placeholderString = "Ask about this window"
        question.target = self
        question.action = #selector(sendAsk)
        question.delegate = self
        let send = makeButton("Send", #selector(sendAsk))
        let cancel = makeButton("Cancel", #selector(toggleAsk))
        let askEntry = NSStackView(views: [question, send, cancel])
        askEntry.spacing = 6
        askStatus.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        askStatus.textColor = .secondaryLabelColor
        askBox.orientation = .vertical
        askBox.alignment = .width
        askBox.spacing = 4
        askBox.edgeInsets = NSEdgeInsets(top: 5, left: 8, bottom: 6, right: 8)
        askBox.addArrangedSubview(askEntry)
        askBox.addArrangedSubview(askStatus)
        askBox.isHidden = true

        let column = NSStackView(views: [buttons, preview, statusRow, askBox])
        column.orientation = .vertical
        column.alignment = .width
        column.spacing = 0
        column.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(column)
        NSLayoutConstraint.activate([
            column.topAnchor.constraint(equalTo: root.topAnchor),
            column.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            column.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            column.trailingAnchor.constraint(equalTo: root.trailingAnchor),
        ])
        preview.setContentHuggingPriority(.defaultLow, for: .vertical)
        root.window?.makeFirstResponder(preview)
        statusRow.isHidden = true
    }

    private func message(_ text: String) {
        status.stringValue = text
        statusRow.isHidden = text.isEmpty
    }

    @objc private func requestCapture() {
        let allowed = CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess()
        allowCapture.isHidden = allowed
        if allowed { check() }
        else { message("Allow screen recording for Leaf in System Settings and reopen this preview if prompted.") }
    }

    @objc private func requestInput() {
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        let ax = AXIsProcessTrustedWithOptions(options)
        let post = CGPreflightPostEventAccess() || (ax && CGRequestPostEventAccess())
        inputAccess = ax && post
        allowInput.isHidden = inputAccess
        if !inputAccess { message("Allow Accessibility for Leaf in System Settings to interact with the app.") }
    }

    @objc private func showApp() {
        guard let app else { return }
        app.activate(options: [])
        let pid = app.processIdentifier
        let targetBounds = activeWindow?.bounds
        Rex.background {
            guard AXIsProcessTrusted() else { return }
            let root = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(root, 0.25)
            let windows: [AXUIElement] = AppAccessibility.attribute(root, kAXWindowsAttribute) ?? []
            let selected = targetBounds.flatMap { target in
                windows.first {
                    AppAccessibility.bounds($0).map { AppAccessibility.sameRect($0, target) } ?? false
                }
            }
            let main: AXUIElement? = selected ?? AppAccessibility.attribute(root, kAXMainWindowAttribute)
            guard let main else { return }
            AXUIElementSetAttributeValue(main, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
            AXUIElementPerformAction(main, kAXRaiseAction as CFString)
        }
    }

    @objc private func relaunch() { beginReload(restart: true) }

    func inputTarget() -> AppWindow? {
        guard !paused, let activeWindow, let frame, let bounds = activeWindow.bounds else { return nil }
        guard abs(frame.windowSize.width - bounds.width) < 4,
              abs(frame.windowSize.height - bounds.height) < 4 else { return nil }
        guard WindowInput.available else {
            message("This macOS version couldn't route preview input. Use Show App to interact.")
            return nil
        }
        if !inputAccess {
            message("Choose Allow Input to interact with the app, or Show App to use its own window.")
            return nil
        }
        return activeWindow
    }

    private func resolveRunning(_ url: URL) throws -> NSRunningApplication? {
        let url = url.resolvingSymlinksInPath()
        let apps = NSWorkspace.shared.runningApplications.filter {
            !$0.isTerminated && $0.bundleURL?.standardizedFileURL.resolvingSymlinksInPath() == url
        }
        guard apps.count <= 1 else {
            throw PreviewError("Several instances of \(url.lastPathComponent) are running. Close the extra instances and relaunch.")
        }
        return apps.first
    }

    private func beginReload(restart: Bool) {
        guard reloadTask == nil else { return }
        checkTask?.cancel()
        relaunchButton.isEnabled = false
        reloadTask = Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                self.reloadTask = nil
                self.relaunchButton.isEnabled = true
                if self.pendingBuild {
                    self.pendingBuild = false
                    self.beginReload(restart: true)
                }
            }
            do {
                if let command = self.options.build {
                    self.message("Building \(self.heading.stringValue)…")
                    try await self.runBuild(command)
                }
                let url = try self.options.resolve()
                self.url = url
                let running = try self.resolveRunning(url)
                if restart, let running {
                    self.message("Relaunching \(self.heading.stringValue)…")
                    guard running.terminate() || running.isTerminated else {
                        throw PreviewError("The app refused to quit. Close it with Show App, then try relaunching again.")
                    }
                    for _ in 0..<50 where !running.isTerminated {
                        try await Task.sleep(nanoseconds: 100_000_000)
                    }
                    guard running.isTerminated else {
                        throw PreviewError("The app is still quitting. Check it with Show App for any open dialogs.")
                    }
                    self.detach()
                }
                if let running, !running.isTerminated {
                    self.app = running
                } else {
                    let config = NSWorkspace.OpenConfiguration()
                    config.activates = false
                    config.allowsRunningApplicationSubstitution = false
                    config.promptsUserIfNeeded = false
                    self.app = try await NSWorkspace.shared.openApplication(at: url, configuration: config)
                }
                self.heading.stringValue = self.app?.localizedName ?? url.deletingPathExtension().lastPathComponent
                self.recovering = true
                self.message("Waiting for an app window…")
                await self.connect()
            } catch {
                self.message(error.localizedDescription)
            }
        }
    }

    private func runBuild(_ command: String) async throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", command]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.standardError
        process.standardError = FileHandle.standardError
        building = process
        defer { building = nil }
        let exit = try await withCheckedThrowingContinuation { (done: CheckedContinuation<Int32, Error>) in
            process.terminationHandler = { done.resume(returning: $0.terminationStatus) }
            do { try process.run() }
            catch { done.resume(throwing: error) }
        }
        guard exit == 0 else {
            throw PreviewError("The build exited with status \(exit). Build output is in the terminal behind this preview. Fix the build and relaunch.")
        }
    }

    private func detach() {
        generation += 1
        if let capture { Task { await capture.stop() } }
        capture = nil
        activeWindow = nil
        frame = nil
        paused = false
        if !isAsking { preview.picture = nil }
    }

    private func check() {
        inputAccess = AXIsProcessTrusted() && CGPreflightPostEventAccess()
        allowInput.isHidden = inputAccess
        guard checkTask == nil, reloadTask == nil, url != nil else { return }
        checkTask = Task { @MainActor [weak self] in
            guard let self else { return }
            defer { self.checkTask = nil }
            if self.app?.isTerminated != false {
                self.detach()
                do { self.app = try self.url.flatMap(self.resolveRunning) }
                catch { self.message(error.localizedDescription); return }
                guard self.app != nil else {
                    self.message("The app closed. Choose Relaunch to open it again.")
                    return
                }
                self.recovering = true
            }
            if let window = self.activeWindow, window.bounds == nil {
                self.detach()
                self.recovering = true
                self.message("Waiting for an app window…")
            }
            if self.capture == nil, self.recovering { await self.connect() }
        }
    }

    @MainActor private func connect() async {
        guard let app, !app.isTerminated, capture == nil else { return }
        guard CGPreflightScreenCaptureAccess() else {
            allowCapture.isHidden = false
            message("Choose Allow Capture to show this window in Rex.")
            return
        }
        allowCapture.isHidden = true
        do {
            let available = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: false)
            let pid = app.processIdentifier
            let window = await withCheckedContinuation { continuation in
                Rex.background { continuation.resume(returning: AppWindow.best(in: available.windows, for: pid)) }
            }
            guard !Task.isCancelled, let window, !app.isTerminated,
                  self.app?.processIdentifier == pid, capture == nil else { return }
            generation += 1
            let version = generation
            let stream = WindowCapture(onFrame: { [weak self] frame in
                guard let self, self.generation == version else { return }
                let first = self.frame == nil || self.paused
                self.paused = false
                self.frame = frame
                if !self.isAsking { self.preview.picture = frame }
                if first && (self.reloadTask == nil || self.building == nil) {
                    self.message(self.watcherFailure ?? "")
                }
            }, onPause: { [weak self] in
                guard let self, self.generation == version else { return }
                self.paused = true
                if self.reloadTask == nil { self.message("Capture paused. Restore the app window to resume.") }
            }, onStop: { [weak self] reason in
                guard let self, self.generation == version else { return }
                self.detach()
                self.recovering = true
                self.message("Capture stopped. Waiting for the app window. \(reason)")
            })
            activeWindow = AppWindow(pid: pid, id: window.windowID)
            capture = stream
            try await stream.start(window)
            if generation != version { await stream.stop() }
        } catch {
            guard !Task.isCancelled else { return }
            detach()
            recovering = false
            message("Couldn't capture the window. \(error.localizedDescription) Choose Relaunch to retry.")
        }
    }

    private func startCommands() {
        Thread.detachNewThread { [weak self] in
            while let line = readLine() {
                guard let self else { return }
                let reply: [String: Any]
                do {
                    let object = try JSONSerialization.jsonObject(with: Data(line.utf8))
                    guard let request = object as? [String: Any], let action = request["action"] as? String else {
                        throw PreviewError("Leaf couldn't read the app command.")
                    }
                    reply = ["ok": try self.handle(action, request)]
                } catch {
                    reply = ["failed": ["message": error.localizedDescription]]
                }
                if let data = try? JSONSerialization.data(withJSONObject: reply) {
                    try? FileHandle.standardOutput.write(contentsOf: data + Data([10]))
                }
            }
            DispatchQueue.main.async { self?.shutDown() }
        }
    }

    private func handle(_ action: String, _ request: [String: Any]) throws -> Any {
        if action == "relaunch" {
            return try DispatchQueue.main.sync {
                guard reloadTask == nil, checkTask == nil else {
                    throw PreviewError("The app preview is busy. Try relaunching again in a moment.")
                }
                beginReload(restart: true)
                return "Relaunch started. Check the pane for progress.\n"
            }
        }
        let (target, frame, name) = try DispatchQueue.main.sync {
            guard let target = activeWindow, let frame, !paused else {
                throw PreviewError(status.stringValue.isEmpty ? "The preview does not have a live window yet." : status.stringValue)
            }
            return (target, frame, heading.stringValue)
        }
        switch action {
        case "snapshot":
            return try access.read(target, name: name, pixelSize: frame.size)
        case "element":
            guard let token = (request["token"] as? NSNumber)?.uint64Value, let index = request["index"] as? Int else {
                throw PreviewError("Leaf couldn't read the app element.")
            }
            try access.act(target, token: token, index: index, text: request["text"] as? String)
            return NSNull()
        case "screenshot":
            return try frame.png().base64EncodedString()
        default:
            throw PreviewError("Unknown app preview command.")
        }
    }

    @objc private func toggleAsk() {
        if isAsking {
            askGeneration += 1
            askFrame = nil
            asking = false
            preview.mark = nil
            preview.picture = frame
            askBox.isHidden = true
            window.makeFirstResponder(preview)
            return
        }
        guard let frame, !paused else {
            message("Wait for a live app window before asking about it.")
            return
        }
        askFrame = frame
        preview.picture = frame
        askBox.isHidden = false
        askStatus.stringValue = "Drag to mark part of the window, or ask about the whole frame."
        question.stringValue = ""
        focusQuestion()
    }

    func focusQuestion() { window.makeFirstResponder(question) }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        guard selector == #selector(NSResponder.cancelOperation(_:)) else { return false }
        toggleAsk()
        return true
    }

    @objc private func sendAsk() {
        guard let frame = askFrame, !asking else { return }
        let env = ProcessInfo.processInfo.environment
        guard let leaf = env["LEAF_APP_LEAF"], let pane = env["LEAF_APP_PANE"],
              let home = env["HOME"] else {
            askStatus.stringValue = "Couldn't find Leaf to send the question."
            return
        }
        let folder = URL(fileURLWithPath: home).appendingPathComponent("Library/Caches/leaf/app-shots", isDirectory: true)
        let png = folder.appendingPathComponent("app-\(UUID().uuidString).png")
        var request: [String: Any] = ["pane": pane, "app": heading.stringValue,
                                       "screenshot": png.path, "question": question.stringValue]
        if let region = preview.mark {
            request["region"] = [Int(region.minX * frame.size.width), Int(region.minY * frame.size.height),
                                 Int((region.width * frame.size.width).rounded(.up)),
                                 Int((region.height * frame.size.height).rounded(.up))]
        }
        guard let data = try? JSONSerialization.data(withJSONObject: request) else { return }
        let version = askGeneration
        asking = true
        askStatus.stringValue = "Sending…"
        Rex.background { [weak self] in
            let result: String
            do {
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true,
                                                        attributes: [.posixPermissions: 0o700])
                try frame.png().write(to: png, options: .atomic)
                let task = Process()
                let input = Pipe(), output = Pipe()
                task.executableURL = URL(fileURLWithPath: leaf)
                task.arguments = ["app", "--deliver"]
                task.standardInput = input
                task.standardOutput = output
                task.standardError = output
                try task.run()
                try input.fileHandleForWriting.write(contentsOf: data + Data([10]))
                try input.fileHandleForWriting.close()
                let reply = output.fileHandleForReading.readDataToEndOfFile()
                task.waitUntilExit()
                result = String(decoding: reply, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            } catch {
                result = "Couldn't send the question. \(error.localizedDescription)"
            }
            DispatchQueue.main.async {
                guard let self, self.askGeneration == version else { return }
                self.asking = false
                self.askStatus.stringValue = result.isEmpty ? "Leaf didn't answer. Screenshot saved at \(png.path)." : result
            }
        }
    }
}

if CommandLine.arguments.dropFirst().first == "--targets" {
    let apps = NSWorkspace.shared.runningApplications
        .filter { $0.activationPolicy == .regular && !$0.isTerminated }
        .compactMap { app -> [String: String]? in
            guard let name = app.localizedName, let path = app.bundleURL?.path else { return nil }
            return ["id": path, "title": name, "subtitle": app.bundleIdentifier ?? path]
        }
        .sorted { $0["title", default: ""] < $1["title", default: ""] }
    if let json = try? JSONSerialization.data(withJSONObject: apps) {
        try? FileHandle.standardOutput.write(contentsOf: json)
    }
    exit(0)
}

do {
    guard CommandLine.arguments.count == 2 else { throw PreviewError("Missing the app preview options.") }
    let options = try JSONDecoder().decode(AppOptions.self, from: Data(CommandLine.arguments[1].utf8))
    let (session, block) = PaneApp.rexBlock(for: "the macOS app preview")
    PaneApp.run(AppPane(session: session, block: block, options: options))
} catch {
    FileHandle.standardError.write(Data("leaf: \(error.localizedDescription)\n".utf8))
    exit(1)
}
