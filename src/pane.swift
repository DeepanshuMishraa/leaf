// Shared by Leaf's native pane helpers:
// a borderless window kept exactly over one Rex block.
//
// Rex draws its blocks itself and has no way to host a native view, so a
// helper owns a window and follows the block: the session layout (fractions of
// the window) comes from `rex api call session.view`, refreshed whenever the
// session emits an event; the Rex window's frame comes from the window server
// every frame; the space Rex's own chrome takes (sidebar, toolbar, gaps,
// headers) comes from Rex's preferences. The window sits directly above the
// Rex window at the normal level, so other apps still cover both.
//
// Environment: REX_SESSION, REX_BLOCK (set by Rex in the pane), LEAF_REX (the
// rex program).

import AppKit

// MARK: - Rex

enum Rex {
    static let program = ProcessInfo.processInfo.environment["LEAF_REX"] ?? "rex"
    static let queue = DispatchQueue(label: "leaf.pane.rex", attributes: .concurrent)

    @discardableResult
    static func run(_ arguments: [String]) -> Data? {
        let task = Process()
        if program.contains("/") {
            task.executableURL = URL(fileURLWithPath: program)
            task.arguments = arguments
        } else {
            task.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            task.arguments = [program] + arguments
        }
        let pipe = Pipe()
        task.standardOutput = pipe
        task.standardError = FileHandle.nullDevice
        task.standardInput = FileHandle.nullDevice
        do { try task.run() } catch { return nil }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        task.waitUntilExit()
        return task.terminationStatus == 0 ? data : nil
    }

    static func call(_ method: String, _ input: [String: Any]) -> [String: Any]? {
        guard let body = try? JSONSerialization.data(withJSONObject: input),
              let text = String(data: body, encoding: .utf8),
              let data = run(["api", "call", method, text]) else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    static func background(_ work: @escaping () -> Void) { queue.async(execute: work) }
}

// MARK: - Rex key bindings

/// A key chord as Rex writes it, such as "shift+cmd+p".
struct Chord: Hashable {
    let modifiers: NSEvent.ModifierFlags.RawValue
    let key: String

    static let relevant: NSEvent.ModifierFlags = [.command, .shift, .option, .control]

    /// Whether `event` types text (no command or control; option only when
    /// it makes a character), as in browser.swift.
    static func types(_ event: NSEvent) -> Bool {
        let flags = event.modifierFlags
        if !flags.isDisjoint(with: [.command, .control]) { return false }
        guard flags.contains(.option) else { return true }
        return event.characters?.unicodeScalars.contains {
            !CharacterSet.whitespacesAndNewlines.contains($0) && !CharacterSet.controlCharacters.contains($0)
        } ?? false
    }

    init?(_ text: String) {
        var flags: NSEvent.ModifierFlags = []
        var key: String?
        for part in text.lowercased().split(separator: "+", omittingEmptySubsequences: false) {
            switch part {
            case "cmd", "command", "super": flags.insert(.command)
            case "shift": flags.insert(.shift)
            case "alt", "opt", "option": flags.insert(.option)
            case "ctrl", "control": flags.insert(.control)
            case "": key = "+"
            default: key = String(part)
            }
        }
        guard let key else { return nil }
        modifiers = flags.rawValue
        self.key = key
    }

    init?(_ event: NSEvent) {
        let flags = event.modifierFlags.intersection(Chord.relevant)
        let special: [UInt16: String] = [
            123: "left", 124: "right", 125: "down", 126: "up", 49: "space", 36: "enter", 76: "enter",
            48: "tab", 53: "escape", 51: "backspace", 117: "delete", 115: "home", 119: "end",
            116: "pageup", 121: "pagedown",
        ]
        if let name = special[event.keyCode] {
            key = name
        } else if let base = event.charactersIgnoringModifiers?.lowercased(), !base.isEmpty {
            key = base
        } else {
            return nil
        }
        modifiers = flags.rawValue
    }
}

struct Binding {
    let keys: [Chord]
    let action: String
    let args: Any?
}

// MARK: - Views

/// A borderless symbol button that shows a soft fill under the pointer.
final class ToolButton: NSButton {
    var hovering = false { didSet { needsDisplay = true } }

    init(symbol: String, label: String, target: AnyObject?, action: Selector) {
        super.init(frame: .zero)
        image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)?
            .withSymbolConfiguration(.init(pointSize: 13, weight: .medium))
        imagePosition = .imageOnly
        isBordered = false
        toolTip = label
        self.target = target
        self.action = action
        contentTintColor = .secondaryLabelColor
        setButtonType(.momentaryChange)
    }

    required init?(coder: NSCoder) { nil }

    func setSymbol(_ symbol: String, label: String) {
        image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)?
            .withSymbolConfiguration(.init(pointSize: 13, weight: .medium))
        toolTip = label
    }

    override var isEnabled: Bool {
        didSet { contentTintColor = isEnabled ? .secondaryLabelColor : .tertiaryLabelColor }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                                       owner: self))
    }

    override func mouseEntered(with event: NSEvent) { hovering = true }
    override func mouseExited(with event: NSEvent) { hovering = false }

    override func draw(_ dirtyRect: NSRect) {
        if hovering && isEnabled {
            NSColor.labelColor.withAlphaComponent(0.08).setFill()
            NSBezierPath(roundedRect: bounds, xRadius: 6, yRadius: 6).fill()
        }
        super.draw(dirtyRect)
    }
}

final class Bar: NSView {
    override var isFlipped: Bool { true }
    override func draw(_ dirtyRect: NSRect) {
        NSColor.labelColor.withAlphaComponent(0.08).setFill()
        NSRect(x: 0, y: bounds.height - 1, width: bounds.width, height: 1).fill()
    }
}

final class PaneWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}


// MARK: - Pane controller

/// Keeps `window` over one Rex block, hands focus back and forth with Rex,
/// and forwards Rex's own shortcuts. A pane helper subclasses it and fills
/// `root`.
class PaneController: NSObject {
    let session: String
    let block: String
    let window: PaneWindow
    let root = NSView()

    // Layout tracking
    var chrome = Chrome.current()
    var view: [String: Any]?
    var placement: Placement?
    var rex: RexWindow?
    var shown = false
    var settleUntil = Date.distantPast
    var missing = 0
    var refreshing = false
    var refreshAgain = false
    private var discardView = false
    var events: Process?
    let parent = getppid()

    // Focus and keys
    var wasFocusedInRex = false
    var appClient: String?
    var bindings: [Binding] = []
    /// True while the last `rex keymap` failed: the bindings are what an
    /// earlier load found (or none), and keys try loading again.
    var keymapFailed = false
    var pendingPrefix: [Chord] = []
    /// Rex focused the block, but the overlay hasn't drawn the new layout yet.
    var focusWhenShown = false
    var ticks = 0
    private var sessionVisible = false
    var displaysSession: Bool { Chrome.shownSession().map { $0 == session } ?? true }
    /// Rex's palette or another of its windows is over the pane.
    var coveredByRex = false
    /// The last mouse or key event delivered to this window.
    var lastInputAt = Date.distantPast

    init(session: String, block: String) {
        self.session = session
        self.block = block
        window = PaneWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 480),
                            styleMask: [.borderless], backing: .buffered, defer: false)
        super.init()
    }

    // MARK: Hooks

    /// The view that takes the keyboard when the pane is focused.
    var focusTarget: NSView? { nil }
    /// Shortcuts that stay with the pane even when Rex binds them.
    var reservedKeys: Set<Chord> { [] }
    /// Redraws in the current light or dark appearance.
    func applyAppearance() {}
    /// Last work before the helper exits.
    func willShutDown() {}

    /// Light or dark like Rex.
    func followRexAppearance() {
        let wanted = Chrome.appearance()
        guard NSApp.appearance?.name != wanted?.name else { return }
        NSApp.appearance = wanted
        applyAppearance()
    }

    @objc func closePane() {
        let session = session, block = block
        window.orderOut(nil)
        // Rex is waited for off the main thread, so AppKit keeps drawing and
        // taking events meanwhile. The helper goes either way, as before.
        Rex.background {
            Rex.run(["block", "close", "--session", session, block])
            DispatchQueue.main.async { self.shutDown() }
        }
    }

    // MARK: Following the pane

    func start() {
        let timer = Timer(timeInterval: 1.0 / 60.0, repeats: true) { [weak self] _ in self?.follow() }
        timer.tolerance = 0.002
        RunLoop.main.add(timer, forMode: .common)
        Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            guard let self else { return }
            if getppid() != self.parent { self.shutDown() }
            self.refreshChrome()
            self.followRexAppearance()
            self.refresh()
        }
        let center = NSWorkspace.shared.notificationCenter
        center.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) {
            [weak self] note in self?.applicationActivated(note)
        }
        center.addObserver(forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main) {
            [weak self] _ in self?.refreshChrome()
        }
        followRexAppearance()
        watchEvents()
        refresh()
        loadBindings()
    }

    func watchEvents() {
        let task = Process()
        if Rex.program.contains("/") {
            task.executableURL = URL(fileURLWithPath: Rex.program)
            task.arguments = ["events", "--session", session, "--json"]
        } else {
            task.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            task.arguments = [Rex.program, "events", "--session", session, "--json"]
        }
        let pipe = Pipe()
        task.standardOutput = pipe
        task.standardError = FileHandle.nullDevice
        var pending = Data()
        pipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            if chunk.isEmpty { return }
            pending.append(chunk)
            var relevant = false
            var tabChanged = false
            while let end = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = pending[pending.startIndex..<end]
                pending.removeSubrange(pending.startIndex...end)
                switch PaneController.eventType(line) {
                case "client_connected", "client_disconnected": break
                case "active_window_changed": tabChanged = true
                default: relevant = true
                }
            }
            if tabChanged {
                DispatchQueue.main.async { self?.activeTabChanged() }
            } else if relevant {
                DispatchQueue.main.async { self?.refresh() }
            }
        }
        task.terminationHandler = { [weak self] _ in
            pipe.fileHandleForReading.readabilityHandler = nil
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { self?.watchEvents() }
        }
        do { try task.run(); events = task } catch {
            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in self?.watchEvents() }
        }
    }

    /// Every `rex` command, this helper's own included, connects as a client;
    /// refreshing on those events would refresh forever.
    static func eventType(_ line: Data) -> String? {
        guard let object = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any],
              let payload = object["payload"] as? [String: Any],
              let event = payload["event"] as? [String: Any] else { return nil }
        return event["type"] as? String
    }

    func activeTabChanged() {
        placement = nil
        hideForRex()
        // An in-flight snapshot may still describe the tab Rex just left.
        discardView = refreshing
        refresh()
    }

    /// Fetches the session layout, one request at a time.
    func refresh() {
        if refreshing { refreshAgain = true; return }
        refreshing = true
        let session = session
        Rex.background {
            let view = Rex.call("session.view", ["session_id": session])
            DispatchQueue.main.async { self.apply(view) }
        }
    }

    func apply(_ view: [String: Any]?) {
        refreshing = false
        if discardView {
            discardView = false
        } else if let view {
            self.view = view
            if SessionView.contains(view, block: block) {
                missing = 0
            } else {
                missing += 1
                // Closed in Rex: nothing is left to show.
                if missing >= 2 { shutDown() }
            }
            let next = SessionView.placement(view, block: block)
            // Rex animates panes into place. Following that animation would
            // lag it, so step out of the way and come back once it settles.
            if next?.followsLayer(from: placement) != true,
               next?.rect != placement?.rect || next?.floating != placement?.floating || next?.gapOffset != placement?.gapOffset {
                settleUntil = Date().addingTimeInterval(0.28)
                hide()
            }
            placement = next
            syncFocus()
        }
        if refreshAgain { refreshAgain = false; refresh() }
    }

    func pickRexWindow(_ windows: [RexWindow] = WindowServer.rexWindows(WindowServer.list())) -> RexWindow? {
        if let current = rex, let same = windows.first(where: { $0.number == current.number }) { return same }
        guard let front = windows.first else { return nil }
        // A palette can be the first normal-level Rex window when Leaf opens.
        // Attach to the workspace behind it so the palette still blocks us.
        return windows.first { $0.pid == front.pid && $0.bounds != front.bounds && $0.bounds.contains(front.bounds) }
            ?? front
    }

    func refreshChrome() {
        let fullScreen = rex.map { WindowServer.isFullScreen($0.number) } ?? false
        chrome = Chrome.current(fullScreen: fullScreen)
        if fullScreen { window.collectionBehavior.insert(.canJoinAllSpaces) }
        else { window.collectionBehavior.remove(.canJoinAllSpaces) }
    }

    func windowBounds(of number: CGWindowID) -> CGRect? { WindowServer.bounds(of: number) }
    var primaryScreenHeight: CGFloat? { NSScreen.screens.first?.frame.height }

    func follow() {
        ticks &+= 1
        // Rex's window only moves while Rex (or this pane) is in front;
        // otherwise a few checks a second are enough.
        let watching = NSApp.isActive || rexIsActive
        if !watching && ticks % 10 != 0 { return }
        if !watching || ticks % 3 == 1 {
            sessionVisible = displaysSession
        }
        guard sessionVisible else {
            hideForRex()
            return
        }
        guard let placement, Date() >= settleUntil else { hide(); return }
        var bounds = rex.flatMap { windowBounds(of: $0.number) }
        if bounds == nil {
            rex = pickRexWindow()
            if rex != nil { refreshChrome() }
            bounds = rex.flatMap { windowBounds(of: $0.number) }
        }
        guard let target = rex, let bounds,
              let primary = primaryScreenHeight,
              let body = chrome.body(placement, in: bounds) else { hide(); return }
        // Rex's palette and dialogs are windows of their own over the pane;
        // they must stay on top and keep the keyboard, so give way to them.
        if !shown || !watching || ticks % 3 == 0 || ticks % 10 == 0 {
            let windows = WindowServer.list()
            coveredByRex = rexOverlay(covering: body, of: target, windows: windows)
            if NSApp.isActive, !coveredByRex, rexOverlay(covering: nil, of: target, windows: windows) {
                focusWhenShown = false
                activateRex()
            }
        }
        if coveredByRex {
            hideForRex()
            return
        }
        let frame = NSRect(x: body.minX.rounded(), y: (primary - body.maxY).rounded(),
                           width: body.width.rounded(), height: body.height.rounded())
        if frame != window.frame {
            window.setFrame(frame, display: true)
        }
        let radius = placement.floating ? Chrome.cardRadius : chrome.radius
        if root.layer?.cornerRadius != radius { root.layer?.cornerRadius = radius }
        if !shown || ticks % 10 == 0 { syncPresentation(above: target) }
        if focusWhenShown {
            focusWhenShown = false
            takeFocus()
        }
    }

    func syncPresentation(above target: RexWindow) {
        // AppKit can order a transient window out without changing Leaf's state.
        let onScreen = shown && CGWindowID(exactly: window.windowNumber)
            .flatMap { windowBounds(of: $0) } != nil
        let previousLevel = window.level
        if let app = NSWorkspace.shared.frontmostApplication { updateLevel(for: app.processIdentifier) }
        if !onScreen || previousLevel != window.level {
            window.alphaValue = 1
            showWindow(above: target.number)
            root.needsDisplay = true
            focusTarget?.needsDisplay = true
            window.displayIfNeeded()
        } else if window.level == .normal && !directlyAbove(target.number) {
            showWindow(above: target.number)
        }
        shown = true
    }

    func showWindow(above number: CGWindowID) {
        if window.level == .floating { window.orderFrontRegardless() }
        else { window.order(.above, relativeTo: Int(number)) }
    }

    func hideWindow() { window.orderOut(nil) }

    func updateLevel(for pid: pid_t) {
        let level: NSWindow.Level = pid == rex?.pid || pid == getpid() ? .floating : .normal
        guard window.level != level else { return }
        window.level = level
        if level == .normal, shown, let rex {
            showWindow(above: rex.number)
        }
    }

    /// Whether another window of Rex's, in front of its main window, overlaps
    /// `body` (screen points, top-left origin). For keyboard focus, any
    /// window in front of Rex can be taking input, even outside the pane.
    func rexOverlay(covering body: CGRect?, of rex: RexWindow, windows: [[String: Any]] = WindowServer.list()) -> Bool {
        for item in windows {
            guard let number = item[kCGWindowNumber as String] as? CGWindowID else { continue }
            // The list runs front to back: past Rex's window, nothing covers it.
            if number == rex.number { return false }
            guard item[kCGWindowOwnerPID as String] as? pid_t == rex.pid,
                  let layer = item[kCGWindowLayer as String] as? Int,
                  layer == NSWindow.Level.normal.rawValue || layer == NSWindow.Level.floating.rawValue
                    || layer == NSWindow.Level.modalPanel.rawValue,
                  let dictionary = item[kCGWindowBounds as String] as? NSDictionary,
                  let bounds = CGRect(dictionaryRepresentation: dictionary) else { continue }
            if body.map(bounds.intersects) ?? true { return true }
        }
        return false
    }

    /// Whether only this helper's windows lie between this window and Rex's.
    func directlyAbove(_ rexNumber: CGWindowID) -> Bool {
        let mine = CGWindowID(window.windowNumber)
        let above = CGWindowListCopyWindowInfo([.optionOnScreenAboveWindow], rexNumber) as? [[String: Any]] ?? []
        let ownName = ProcessInfo.processInfo.processName
        // `above` runs front to back; walk back from the window right above Rex.
        for item in above.reversed() {
            guard let number = item[kCGWindowNumber as String] as? CGWindowID else { continue }
            if number == mine { return true }
            let layer = item[kCGWindowLayer as String] as? Int ?? 0
            if layer != 0 { continue }
            if item[kCGWindowOwnerName as String] as? String != ownName { return false }
        }
        return false
    }

    /// Stops the `rex events` watcher, then exits: every way out goes here.
    func shutDown() -> Never {
        willShutDown()
        events?.terminationHandler = nil
        events?.terminate()
        exit(0)
    }

    func hide() {
        guard shown else { return }
        hideWindow()
        shown = false
    }

    func hideForRex() {
        focusWhenShown = false
        if NSApp.isActive { activateRex() }
        hide()
    }

    // MARK: Focus

    var rexIsActive: Bool {
        guard let pid = rex?.pid else { return false }
        return NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
    }

    func syncFocus() {
        let focused = placement?.focused ?? false
        defer { wasFocusedInRex = focused }
        // A focus request kept for when the pane shows again is stale once
        // another block has focus.
        if !focused { focusWhenShown = false }
        if focused && !wasFocusedInRex {
            focusWhenShown = true
        } else if !focused && wasFocusedInRex && NSApp.isActive {
            // Rex moved focus to another pane, by a forwarded key or its API.
            activateRex()
        }
    }

    func applicationActivated(_ note: Notification) {
        guard let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
        if app.processIdentifier != rex?.pid && app.processIdentifier != getpid() { updateLevel(for: app.processIdentifier) }
        guard app.processIdentifier == rex?.pid else { return }
        // Rex may have activated to open a palette or switch tabs. Leave the
        // keyboard with Rex until it actually focuses this block again.
        focusWhenShown = false
        guard displaysSession else { hide(); return }
        refresh()
    }

    func takeFocus() {
        guard shown, placement?.focused == true, displaysSession, let rex,
              rexIsActive || NSApp.isActive,
              !rexOverlay(covering: nil, of: rex) else { return }
        NSApp.activate(ignoringOtherApps: true)
        window.makeKey()
        if window.firstResponder == nil || window.firstResponder === window { window.makeFirstResponder(focusTarget) }
    }

    func activateRex() {
        guard let pid = rex?.pid else { return }
        NSRunningApplication(processIdentifier: pid)?.activate()
    }

    /// Clicking into this window makes its block Rex's focused one.
    func windowBecameKey() {
        guard placement?.focused == false, displaysSession else { return }
        let session = session, block = block
        Rex.background { _ = Rex.call("session.focus_block", ["session_id": session, "block_id": block]) }
    }

    // MARK: Rex shortcuts

    /// When `handleRexKey` last looked for a Rex app to perform bindings, in
    /// seconds of system uptime (which a clock change doesn't move).
    var bindingsRetriedAt: TimeInterval?

    func loadBindings() {
        let session = session, reserved = reservedKeys
        Rex.background {
            // Nil when the keymap couldn't be read, unlike an empty keymap.
            var parsed: [Binding]?
            if let data = Rex.run(["keymap", "--json"]),
               let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
                var found: [Binding] = []
                defer { parsed = found }
                for item in object["bindings"] as? [[String: Any]] ?? [] {
                    guard let action = item["action"] as? String, action != "pane.send_key",
                          let keys = item["keys"] as? [String] else { continue }
                    // A key mode's bindings apply only while Rex is in that mode,
                    // which this window can't see; outside it the key is the pane's.
                    if let mode = item["mode"] as? String, !mode.isEmpty { continue }
                    let chords = keys.compactMap(Chord.init)
                    guard !chords.isEmpty, chords.count == keys.count,
                          !(chords.count == 1 && reserved.contains(chords[0])) else { continue }
                    found.append(Binding(keys: chords, action: action, args: item["args"]))
                }
            }
            var client: String?
            if let list = Rex.call("client.list", [:])?["clients"] as? [[String: Any]] {
                let apps = list.filter { ($0["info"] as? [String: Any])?["kind"] as? String == "app" }
                client = (apps.first { ($0["session_ids"] as? [String] ?? []).contains(session) } ?? apps.first)?["client_id"] as? String
            }
            DispatchQueue.main.async {
                // A failed read keeps what an earlier one found.
                if let parsed { self.bindings = parsed }
                self.keymapFailed = parsed == nil
                self.appClient = client
            }
        }
    }

    /// Handles a key that Rex binds; false lets the page and menus have it.
    func handleRexKey(_ event: NSEvent) -> Bool {
        guard let chord = Chord(event) else { return false }
        // No Rex app was connected when the bindings loaded, so nothing could
        // perform them, or the keymap couldn't be read: look again, at most
        // every few seconds (each look runs rex twice). Bindings an earlier
        // load found still work meanwhile.
        if appClient == nil || keymapFailed {
            let now = ProcessInfo.processInfo.systemUptime
            if bindingsRetriedAt.map({ now - $0 > 3 }) ?? true {
                bindingsRetriedAt = now
                loadBindings()
            }
        }
        // Nothing to perform them with, or none: the key is the pane's.
        guard appClient != nil, !bindings.isEmpty else {
            pendingPrefix = []
            return false
        }
        // Typing in a text field (the simulator's Ask card): a plain key is
        // text even when Rex binds it, and a binding begun outside the
        // field is dropped. Shortcuts with cmd or ctrl still reach Rex.
        if (window.firstResponder as? NSTextView)?.isFieldEditor == true, Chord.types(event) {
            pendingPrefix = []
            return false
        }
        let typed = pendingPrefix + [chord]
        if let binding = bindings.first(where: { $0.keys == typed }) {
            pendingPrefix = []
            perform(binding)
            return true
        }
        if bindings.contains(where: { $0.keys.count > typed.count && Array($0.keys.prefix(typed.count)) == typed }) {
            pendingPrefix = typed
            return true
        }
        let swallowed = !pendingPrefix.isEmpty
        pendingPrefix = []
        return swallowed
    }

    func perform(_ binding: Binding) {
        guard let client = appClient else { return }
        var input: [String: Any] = ["client_id": client, "action": binding.action, "session_id": session,
                                    "block_id": block, "origin": "key"]
        if let args = binding.args, !(args is NSNull) { input["args"] = args }
        // Actions that open Rex UI need Rex in front to take the typing.
        let staysHere = binding.action.hasPrefix("pane.resize") || binding.action == "pane.zoom"
        if !staysHere {
            focusWhenShown = false
            activateRex()
        }
        Rex.background { _ = Rex.call("client.perform", input) }
    }
}

// MARK: - App

enum PaneApp {
    /// The Rex session and block this helper's pane is, from the environment
    /// Rex sets in a pane; exits with a message naming `what` without them.
    static func rexBlock(for what: String) -> (session: String, block: String) {
        let environment = ProcessInfo.processInfo.environment
        guard let session = environment["REX_SESSION"], !session.isEmpty,
              let block = environment["REX_BLOCK"], !block.isEmpty else {
            FileHandle.standardError.write(Data("leaf: \(what) needs REX_SESSION and REX_BLOCK; open it from a Rex pane.\n".utf8))
            exit(1)
        }
        return (session, block)
    }

    /// Runs the app with `delegate`, which this call keeps alive: it never returns.
    static func run(_ delegate: NSApplicationDelegate) -> Never {
        signal(SIGPIPE, SIG_IGN)
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.delegate = delegate
        app.run()
        withExtendedLifetime(delegate) {}
        exit(0)
    }
}
