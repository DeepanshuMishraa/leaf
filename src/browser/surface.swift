// Leaf's browser drawn by the terminal itself.
//
// The overlay (src/browser.swift) floats a window over a Rex pane, which any
// client that only sees the terminal (Rex on iPhone, a second Mac) can't
// show, and which the window server can hide while spaces change. Here the
// page lives in a window kept far off screen: WebKit still lays out, paints
// and runs its animations there, since window occlusion detection is turned
// off. leaf asks for the size it shows, sends the mouse and keys the terminal
// reports, and gets back the page's pixels, which it draws into the pane
// with Kitty graphics. Nothing appears on the Mac's screen.
//
// Protocol. stdin: one JSON object per line, `{"op": ...}` (see `handle`).
// stdout: messages of one kind byte, a 4-byte little-endian length, and the
// body. `J`: a JSON event for leaf. `F`: a frame, its width and height as
// little-endian u32s, then RGBA pixels, row by row from the top.
//
// Environment: LEAF_BROWSER_URL (optional first page), LEAF_AGENT (named on
// the start page).

import AppKit
import WebKit

/// The page view. Context menus would open as invisible, modal menus off
/// screen, so they're closed as they open; the page's own `contextmenu`
/// handlers still run.
final class SurfaceWebView: WKWebView {
    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        menu.cancelTrackingWithoutAnimation()
    }
}

final class Surface: NSObject, WKNavigationDelegate, WKUIDelegate, WKDownloadDelegate, WKScriptMessageHandler {
    let window: NSWindow
    let web: SurfaceWebView
    /// Frames and events go out on their own queue, so a slow reader never
    /// holds up the page.
    let output = DispatchQueue(label: "leaf.surface.output")
    /// The pixels the terminal shows the page in, and device pixels per point.
    var pixels = CGSize(width: 1280, height: 800)
    var scale: CGFloat = 2
    /// While a frame is on its way out, the next one waits.
    var capturing = false
    var lastFrame: Data?
    /// Frames are taken often until this moment, then only now and then.
    var busyUntil = Date.distantPast
    var lastCapture = Date.distantPast
    var lastInputAt = Date.distantPast
    /// The last press, to count double and triple clicks.
    var lastPress: (point: NSPoint, time: TimeInterval, count: Int)?
    var downloads: [WKDownload: URL] = [:]
    var observers: [NSKeyValueObservation] = []
    var onHome = false
    var homeNavigation: WKNavigation?
    var homeLoaded = false
    var homeServers: String?
    var failedURL: URL?
    var errorNavigation: WKNavigation?
    var menuObserver: Any?
    let agentName: String = {
        let name = ProcessInfo.processInfo.environment["LEAF_AGENT"] ?? ""
        return name.isEmpty ? "your agent" : name
    }()

    /// Frames a second while something changes, and while idle.
    static let busyRate: TimeInterval = 1.0 / 30
    static let idleRate: TimeInterval = 1.0 / 4
    /// How long after input or a changed frame the busy rate holds.
    static let busyFor: TimeInterval = 1.2

    override init() {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .default()
        configuration.applicationNameForUserAgent = Browser.userAgentSuffix()
        web = SurfaceWebView(frame: NSRect(x: 0, y: 0, width: 640, height: 400), configuration: configuration)
        window = NSWindow(contentRect: NSRect(x: -32000, y: -32000, width: 640, height: 400),
                               styleMask: [.borderless], backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        // A borderless window never becomes key, so AppKit hands every click
        // straight to the page. One that could would spend the first click
        // on becoming key.
        window.acceptsMouseMovedEvents = true
        window.contentView = web
        // Off screen counts as hidden to WebKit, which would stop painting and
        // slow the page's timers. The switch is private API, looked up by name.
        let occlusion = NSSelectorFromString("_setWindowOcclusionDetectionEnabled:")
        if web.responds(to: occlusion) {
            web.perform(occlusion, with: false)
        } else {
            tell(["event": "notice",
                  "text": "This macOS doesn't let leaf keep an off-screen page awake, so it may update slowly."])
        }
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = false
        web.configuration.userContentController.add(self, name: "leaf")
        web.configuration.userContentController.addUserScript(
            WKUserScript(source: Surface.selectScript, injectionTime: .atDocumentStart, forMainFrameOnly: false))
        window.orderFrontRegardless()
        // Any other native menu (a date picker, a datalist) would be modal and
        // unseen; it's closed and the page carries on.
        menuObserver = NotificationCenter.default.addObserver(
            forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) { note in
                (note.object as? NSMenu)?.cancelTrackingWithoutAnimation()
            }
        let changed = { [weak self] in self?.sendState() }
        observers = [
            web.observe(\.url) { _, _ in changed() },
            web.observe(\.title) { _, _ in changed() },
            web.observe(\.isLoading) { _, _ in changed() },
            web.observe(\.estimatedProgress) { _, _ in changed() },
            web.observe(\.canGoBack) { _, _ in changed() },
            web.observe(\.canGoForward) { _, _ in changed() },
        ]
    }

    /// `<select>` menus open as native menus, which nobody would see here.
    /// The press that would open one is stopped, and its choices go to leaf,
    /// which lists them in the pane; `__leafChoose` applies the answer as a
    /// person picking it would, with `input` and `change` events.
    static let selectScript = """
        (() => {
          document.addEventListener("mousedown", (event) => {
            const el = event.target && event.target.closest ? event.target.closest("select") : null;
            if (!el || el.multiple || el.size > 1 || el.disabled || event.button !== 0) return;
            event.preventDefault();
            el.focus();
            window.__leafSelect = el;
            const options = Array.from(el.options).slice(0, 1000).map((o) => ({
              label: (o.label || o.text || "").trim(),
              disabled: o.disabled || (o.parentElement && o.parentElement.tagName === "OPTGROUP" && o.parentElement.disabled),
            }));
            window.webkit.messageHandlers.leaf.postMessage({ choose: options, selected: el.selectedIndex });
          }, true);
          window.__leafChoose = (index) => {
            const el = window.__leafSelect;
            if (!el || index < 0 || index >= el.options.length || el.selectedIndex === index) return;
            el.selectedIndex = index;
            el.dispatchEvent(new Event("input", { bubbles: true }));
            el.dispatchEvent(new Event("change", { bubbles: true }));
          };
        })();
        """

    // MARK: Starting

    func start() {
        listen()
        if let address = ProcessInfo.processInfo.environment["LEAF_BROWSER_URL"], !address.isEmpty,
           let url = Browser.url(from: address) {
            load(url)
        } else {
            showHome()
        }
        let timer = Timer(timeInterval: Surface.busyRate, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(timer, forMode: .common)
        // leaf going away closes stdin; this catches a leaf that was killed
        // before it could.
        let parent = getppid()
        Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in
            if getppid() != parent { exit(0) }
        }
    }

    func listen() {
        var pending = Data()
        FileHandle.standardInput.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            if chunk.isEmpty { exit(0) }
            pending.append(chunk)
            while let end = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = Data(pending[pending.startIndex..<end])
                pending.removeSubrange(pending.startIndex...end)
                guard let object = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any] else { continue }
                DispatchQueue.main.async { self?.handle(object) }
            }
        }
    }

    // MARK: Talking to leaf

    func send(kind: UInt8, _ body: Data) {
        var header = Data([kind])
        var length = UInt32(body.count).littleEndian
        header.append(Data(bytes: &length, count: 4))
        output.async {
            do {
                try FileHandle.standardOutput.write(contentsOf: header + body)
            } catch {
                exit(0)
            }
        }
    }

    func tell(_ event: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: event) else { return }
        send(kind: UInt8(ascii: "J"), data)
    }

    var lastState: [String: AnyHashable] = [:]

    func sendState() {
        let address = onHome ? "" : (failedURL ?? web.url)?.absoluteString ?? ""
        let state: [String: AnyHashable] = [
            "event": "state",
            "url": address,
            "title": onHome ? "New page" : web.title ?? "",
            "loading": web.isLoading,
            "progress": web.estimatedProgress,
            "back": web.canGoBack,
            "forward": web.canGoForward,
            "zoom": web.pageZoom,
        ]
        guard state != lastState else { return }
        lastState = state
        tell(state)
        busy()
    }

    func notice(_ text: String) {
        tell(["event": "notice", "text": text])
    }

    // MARK: Frames

    func busy() {
        busyUntil = Date().addingTimeInterval(Surface.busyFor)
    }

    func tick() {
        let now = Date()
        let rate = now < busyUntil || web.isLoading ? Surface.busyRate : Surface.idleRate
        guard !capturing, now.timeIntervalSince(lastCapture) >= rate * 0.9 else { return }
        capture()
    }

    func capture() {
        capturing = true
        lastCapture = Date()
        let width = Int(pixels.width), height = Int(pixels.height)
        let configuration = WKSnapshotConfiguration()
        configuration.afterScreenUpdates = true
        web.takeSnapshot(with: configuration) { [weak self] image, _ in
            guard let self else { return }
            guard let image, let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                self.capturing = false
                return
            }
            self.output.async {
                let frame = Surface.rgba(cg, width: width, height: height)
                DispatchQueue.main.async {
                    defer { self.capturing = false }
                    guard let frame, frame != self.lastFrame else { return }
                    self.lastFrame = frame
                    self.busy()
                    var body = Data(capacity: 8 + frame.count)
                    var w = UInt32(width).littleEndian, h = UInt32(height).littleEndian
                    body.append(Data(bytes: &w, count: 4))
                    body.append(Data(bytes: &h, count: 4))
                    body.append(frame)
                    self.send(kind: UInt8(ascii: "F"), body)
                }
            }
        }
    }

    /// The snapshot drawn at exactly the pane's pixel size, as RGBA.
    static func rgba(_ image: CGImage, width: Int, height: Int) -> Data? {
        guard width > 0, height > 0 else { return nil }
        var data = Data(count: width * height * 4)
        let drawn: Bool = data.withUnsafeMutableBytes { buffer in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                          bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return false }
            context.interpolationQuality = .high
            context.setFillColor(CGColor(gray: 1, alpha: 1))
            context.fill(CGRect(x: 0, y: 0, width: width, height: height))
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        return drawn ? data : nil
    }

    // MARK: Requests from leaf

    func handle(_ request: [String: Any]) {
        guard let op = request["op"] as? String else { return }
        switch op {
        case "resize":
            resize(width: number(request["width"]), height: number(request["height"]),
                   scale: number(request["scale"]))
        case "mouse":
            input()
            mouse(request)
        case "scroll":
            input()
            scroll(x: number(request["x"]), y: number(request["y"]),
                   dx: number(request["dx"]), dy: number(request["dy"]), mods: modifiers(request["mods"]))
        case "key":
            input()
            key(request["key"] as? String ?? "", text: request["text"] as? String ?? "",
                mods: modifiers(request["mods"]))
        case "text":
            input()
            insert(request["text"] as? String ?? "")
        case "navigate":
            if let address = request["address"] as? String, let url = Browser.url(from: address) { load(url) }
        case "back": web.goBack()
        case "forward": web.goForward()
        case "reload":
            if failedURL != nil, let url = failedURL { load(url) } else if onHome { showHome() } else { web.reload() }
        case "stop": web.stopLoading()
        case "zoom":
            let step = number(request["step"])
            web.pageZoom = step == 0 ? 1 : min(3, max(0.3, web.pageZoom + 0.1 * step))
            sendState()
        case "point":
            input()
            togglePoint()
        case "unpoint":
            web.evaluateJavaScript("window.__leafGrab && window.__leafGrab.deactivate()")
        case "choose":
            if let index = request["index"] as? Int {
                web.evaluateJavaScript("window.__leafChoose && window.__leafChoose(\(index))")
            }
            busy()
        case "copy":
            web.evaluateJavaScript("String(window.getSelection ? window.getSelection() : '')") { [weak self] result, _ in
                self?.tell(["event": "copied", "text": result as? String ?? ""])
            }
        default:
            break
        }
    }

    func number(_ value: Any?) -> CGFloat {
        (value as? NSNumber).map { CGFloat(truncating: $0) } ?? 0
    }

    func input() {
        lastInputAt = Date()
        busy()
    }

    func resize(width: CGFloat, height: CGFloat, scale: CGFloat) {
        guard width >= 1, height >= 1 else { return }
        self.scale = max(1, scale)
        pixels = CGSize(width: width.rounded(), height: height.rounded())
        let size = NSSize(width: (width / self.scale).rounded(), height: (height / self.scale).rounded())
        window.setFrame(NSRect(origin: window.frame.origin, size: size), display: false)
        web.frame = NSRect(origin: .zero, size: size)
        lastFrame = nil
        busy()
    }

    /// A point in the pane's pixels, from the page's top left, in the window.
    func windowPoint(x: CGFloat, y: CGFloat) -> NSPoint {
        NSPoint(x: x / scale, y: web.bounds.height - y / scale)
    }

    func modifiers(_ value: Any?) -> NSEvent.ModifierFlags {
        var flags: NSEvent.ModifierFlags = []
        for name in value as? [String] ?? [] {
            switch name {
            case "shift": flags.insert(.shift)
            case "ctrl": flags.insert(.control)
            case "alt": flags.insert(.option)
            case "cmd": flags.insert(.command)
            default: break
            }
        }
        return flags
    }

    func mouse(_ request: [String: Any]) {
        let point = windowPoint(x: number(request["x"]), y: number(request["y"]))
        let flags = modifiers(request["mods"])
        let button = request["button"] as? String ?? "left"
        let action = request["action"] as? String ?? "move"
        let now = ProcessInfo.processInfo.systemUptime
        var clicks = 1
        let type: NSEvent.EventType
        switch (action, button) {
        case ("down", "right"): type = .rightMouseDown
        case ("down", "middle"): type = .otherMouseDown
        case ("down", _): type = .leftMouseDown
        case ("up", "right"): type = .rightMouseUp
        case ("up", "middle"): type = .otherMouseUp
        case ("up", _): type = .leftMouseUp
        case ("drag", "right"): type = .rightMouseDragged
        case ("drag", "middle"): type = .otherMouseDragged
        case ("drag", _): type = .leftMouseDragged
        default: type = .mouseMoved
        }
        if action == "down" {
            if let last = lastPress, now - last.time < NSEvent.doubleClickInterval,
               abs(last.point.x - point.x) < 5, abs(last.point.y - point.y) < 5 {
                clicks = last.count + 1
            }
            lastPress = (point, now, clicks)
        } else if action == "up", let last = lastPress {
            clicks = last.count
        }
        guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: flags, timestamp: now,
                                             windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                             clickCount: action == "move" ? 0 : clicks,
                                             pressure: action == "down" || action == "drag" ? 1 : 0) else { return }
        window.sendEvent(event)
    }

    /// Wheel events can only be made through Core Graphics. Made that way
    /// they belong to no window, and AppKit reads their screen position as
    /// the position in the window they're sent to, so the position given is
    /// the one in this window.
    func scroll(x: CGFloat, y: CGFloat, dx: CGFloat, dy: CGFloat, mods: NSEvent.ModifierFlags) {
        let point = windowPoint(x: x, y: y)
        guard let cg = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
                               wheel1: Int32((-dy / scale).rounded()), wheel2: Int32((-dx / scale).rounded()),
                               wheel3: 0) else { return }
        let top = NSScreen.screens.first?.frame.height ?? 0
        cg.location = CGPoint(x: point.x, y: top - point.y)
        var flags = CGEventFlags()
        if mods.contains(.shift) { flags.insert(.maskShift) }
        if mods.contains(.control) { flags.insert(.maskControl) }
        if mods.contains(.option) { flags.insert(.maskAlternate) }
        if mods.contains(.command) { flags.insert(.maskCommand) }
        cg.flags = flags
        guard let event = NSEvent(cgEvent: cg) else { return }
        window.sendEvent(event)
    }

    /// Named keys: their virtual key code and the character AppKit gives them.
    static let named: [String: (code: UInt16, character: Int)] = [
        "enter": (36, 0x0D), "tab": (48, 0x09), "backspace": (51, 0x7F), "esc": (53, 0x1B),
        "left": (123, NSLeftArrowFunctionKey), "right": (124, NSRightArrowFunctionKey),
        "down": (125, NSDownArrowFunctionKey), "up": (126, NSUpArrowFunctionKey),
        "home": (115, NSHomeFunctionKey), "end": (119, NSEndFunctionKey),
        "pageup": (116, NSPageUpFunctionKey), "pagedown": (121, NSPageDownFunctionKey),
        "delete": (117, NSDeleteFunctionKey), "insert": (114, NSHelpFunctionKey),
        "f1": (122, NSF1FunctionKey), "f2": (120, NSF2FunctionKey), "f3": (99, NSF3FunctionKey),
        "f4": (118, NSF4FunctionKey), "f5": (96, NSF5FunctionKey), "f6": (97, NSF6FunctionKey),
        "f7": (98, NSF7FunctionKey), "f8": (100, NSF8FunctionKey), "f9": (101, NSF9FunctionKey),
        "f10": (109, NSF10FunctionKey), "f11": (103, NSF11FunctionKey), "f12": (111, NSF12FunctionKey),
    ]

    /// US layout key codes for typed characters, so shortcuts that read the
    /// key code (⌘A, ⌃A) find the key.
    static let letterCodes: [Character: UInt16] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12,
        "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23,
        "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34,
        "p": 35, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46,
        ".": 47, "`": 50, " ": 49,
    ]

    func key(_ name: String, text: String, mods: NSEvent.ModifierFlags) {
        var flags = mods
        let code: UInt16
        let characters: String
        let unmodified: String
        if let key = Surface.named[name], let scalar = UnicodeScalar(key.character) {
            code = key.code
            characters = String(Character(scalar))
            unmodified = characters
            if key.character >= 0xF700 { flags.insert(.function) }
            if (123...126).contains(key.code) { flags.insert(.numericPad) }
        } else if let first = text.first {
            let lower = Character(first.lowercased())
            code = Surface.letterCodes[lower] ?? 0
            unmodified = String(lower)
            if mods.contains(.control), let ascii = lower.asciiValue, (97...122).contains(ascii) {
                characters = String(Character(UnicodeScalar(ascii - 96)))
            } else {
                characters = text
            }
        } else {
            return
        }
        if mods.contains(.command) {
            // There's no menu bar to give ⌘ shortcuts their actions.
            let actions: [String: Selector] = [
                "a": #selector(NSResponder.selectAll(_:)), "c": #selector(NSText.copy(_:)),
                "x": #selector(NSText.cut(_:)), "v": #selector(NSText.paste(_:)),
                "z": Selector(("undo:")), "Z": Selector(("redo:")),
            ]
            if let action = actions[mods.contains(.shift) ? unmodified.uppercased() : unmodified],
               NSApp.sendAction(action, to: nil, from: web) || web.tryToPerform(action, with: nil) {
                return
            }
        }
        for type in [NSEvent.EventType.keyDown, .keyUp] {
            guard let event = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: characters, charactersIgnoringModifiers: unmodified,
                                               isARepeat: false, keyCode: code) else { continue }
            window.sendEvent(event)
        }
    }

    /// Pasted text goes in as typed text in one step, as a paste would.
    func insert(_ text: String) {
        guard !text.isEmpty else { return }
        if window.firstResponder !== web { window.makeFirstResponder(web) }
        web.insertText(text)
    }

    // MARK: Navigation

    func load(_ url: URL) {
        failedURL = nil
        onHome = false
        if url.isFileURL {
            web.loadFileURL(url, allowingReadAccessTo: url.deletingLastPathComponent())
        } else {
            web.load(URLRequest(url: url))
        }
    }

    func showHome() {
        onHome = true
        homeLoaded = false
        homeServers = nil
        failedURL = nil
        homeNavigation = web.loadHTMLString(Browser.homePage(agent: agentName), baseURL: nil)
        sendState()
        Browser.findServers { [weak self] json in
            guard let self, self.onHome else { return }
            self.homeServers = json
            self.listServers()
        }
    }

    func listServers() {
        guard onHome, homeLoaded, let json = homeServers else { return }
        web.evaluateJavaScript("window.leafServers && window.leafServers(\(json))")
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = navigationAction.request.url, let scheme = url.scheme?.lowercased() else {
            decisionHandler(.allow)
            return
        }
        if !["http", "https", "file", "about", "data", "blob", "javascript"].contains(scheme) {
            notice("This page links to \(scheme): addresses, which open in their own app on the Mac. leaf didn't open it.")
            decisionHandler(.cancel)
            return
        }
        decisionHandler(navigationAction.shouldPerformDownload ? .download : .allow)
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationResponse: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        let attachment = (navigationResponse.response as? HTTPURLResponse)?
            .value(forHTTPHeaderField: "Content-Disposition")?.lowercased().hasPrefix("attachment") ?? false
        decisionHandler(navigationResponse.canShowMIMEType && !attachment ? .allow : .download)
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = self
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = self
    }

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse, suggestedFilename: String,
                  completionHandler: @escaping (URL?) -> Void) {
        let folder = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser
        let name = (suggestedFilename as NSString).lastPathComponent
        let stem = (name as NSString).deletingPathExtension, ext = (name as NSString).pathExtension
        var target = folder.appendingPathComponent(name)
        var index = 2
        while FileManager.default.fileExists(atPath: target.path) {
            target = folder.appendingPathComponent(ext.isEmpty ? "\(stem) \(index)" : "\(stem) \(index).\(ext)")
            index += 1
        }
        downloads[download] = target
        notice("Downloading \(target.lastPathComponent) to \(folder.path)…")
        completionHandler(target)
    }

    func downloadDidFinish(_ download: WKDownload) {
        if let target = downloads.removeValue(forKey: download) {
            notice("Downloaded \(target.lastPathComponent) to \(target.deletingLastPathComponent().path).")
        }
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        let name = downloads.removeValue(forKey: download)?.lastPathComponent ?? "the file"
        notice("Couldn't download \(name): \((error as NSError).localizedDescription)")
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        if navigation !== errorNavigation { failedURL = nil }
        if navigation !== homeNavigation { onHome = false; homeLoaded = false }
        sendState()
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        tell(["event": "pointing", "on": false])
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if navigation === homeNavigation {
            homeLoaded = true
            listServers()
        }
        sendState()
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        failed(error)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        failed(error)
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        notice("The page stopped responding, so leaf reloaded it.")
        web.reload()
    }

    func failed(_ error: Error) {
        let error = error as NSError
        if error.domain == NSURLErrorDomain && error.code == NSURLErrorCancelled { return }
        if error.domain == "WebKitErrorDomain" && (error.code == 102 || error.code == 204) { return }
        let url = (error.userInfo[NSURLErrorFailingURLErrorKey] as? URL) ?? web.url
        let host = url?.host ?? url?.absoluteString ?? "This page"
        let reason: String
        switch error.code {
        case NSURLErrorCannotFindHost, NSURLErrorDNSLookupFailed:
            reason = "\(host) couldn't be found. Check the address for typos."
        case NSURLErrorCannotConnectToHost:
            reason = "\(host) refused the connection. If it's a local server, make sure it's running."
        case NSURLErrorNotConnectedToInternet, NSURLErrorNetworkConnectionLost:
            reason = "This Mac isn't connected to the internet."
        case NSURLErrorTimedOut:
            reason = "\(host) took too long to answer."
        case NSURLErrorServerCertificateUntrusted, NSURLErrorServerCertificateHasBadDate,
             NSURLErrorServerCertificateHasUnknownRoot, NSURLErrorServerCertificateNotYetValid,
             NSURLErrorSecureConnectionFailed:
            reason = "The connection to \(host) isn't secure, so it wasn't opened."
        default:
            reason = error.localizedDescription
        }
        errorNavigation = web.loadHTMLString(Browser.errorPage(title: "Can't open this page", reason: reason),
                                             baseURL: nil)
        failedURL = url
        sendState()
    }

    // MARK: WKUIDelegate

    /// Links that open a new window open here instead.
    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = navigationAction.request.url { web.load(URLRequest(url: url)) }
        return nil
    }

    // Panels would be modal and off screen, so the page gets its answer at
    // once and leaf shows what the page said.
    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        notice("The page says: \(message)")
        completionHandler()
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        notice("The page asked \"\(message)\" and leaf answered Cancel, since it can't ask you yet.")
        completionHandler(false)
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String, defaultText: String?,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (String?) -> Void) {
        notice("The page asked \"\(prompt)\" and leaf answered Cancel, since it can't ask you yet.")
        completionHandler(nil)
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping ([URL]?) -> Void) {
        notice("Choosing files to upload isn't available in the terminal browser. Run `leaf browser --overlay` to upload.")
        completionHandler(nil)
    }

    // MARK: Pointing

    func togglePoint() {
        let toggle = "window.__leafGrab ? (window.__leafGrab.toggle(), true) : false"
        web.evaluateJavaScript(toggle) { [weak self] result, _ in
            guard let self, result as? Bool != true else { return }
            guard let bundle = Browser.grabBundle else {
                self.notice("Pointing isn't available: leaf's copy of React Grab is missing. Reinstall leaf.")
                return
            }
            self.web.evaluateJavaScript(Browser.grabSetup(bundle)) { _, error in
                if let error {
                    self.notice("This page didn't let leaf point at it (\(error.localizedDescription)).")
                }
            }
        }
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let body = message.body as? [String: Any] else { return }
        // Picks and menus follow the person's own click or key; a page can
        // post at any time but can't make those.
        let recent = Date().timeIntervalSince(lastInputAt) < 2
        if let options = body["choose"] as? [[String: Any]] {
            guard recent else { return }
            tell(["event": "choose",
                  "options": options.map { ["label": String(($0["label"] as? String ?? "").prefix(200)),
                                            "disabled": $0["disabled"] as? Bool ?? false] },
                  "selected": body["selected"] as? Int ?? -1])
            return
        }
        guard message.frameInfo.isMainFrame else { return }
        if let active = body["pointing"] as? Bool {
            tell(["event": "pointing", "on": active])
            return
        }
        guard recent, let element = body["element"] as? String,
              !element.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        tell([
            "event": "pick",
            "element": String(element.prefix(20_000)),
            "comment": body["comment"] as? String ?? "",
            "label": (body["label"] as? String).map { String($0.prefix(40)) } ?? "element",
            "url": String((web.url?.absoluteString ?? "").prefix(2000)),
            "title": String((web.title ?? "").prefix(300)),
        ])
    }
}
