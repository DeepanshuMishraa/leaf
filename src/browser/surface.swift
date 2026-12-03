// Leaf's browser drawn by the terminal itself.
//
// The overlay (src/browser.swift) floats a window over a Rex pane, which any
// client that only sees the terminal (Rex on iPhone, a second Mac) can't
// show, and which the window server can hide while spaces change. Here the
// same browser, with its bar, progress line, find bar and composer, lives
// in a window just past the edge of the displays (see `Surface.place`).
// WebKit still lays out, paints and animates there, since window occlusion
// detection is turned off. leaf asks for the size it shows, sends the mouse
// and keys the terminal reports, and gets back the window's pixels, which
// it draws into the pane with Kitty graphics. Nothing appears on the Mac's
// screen. Dialogs, `<select>` and context menus are views in the window,
// since sheets and menus are windows of their own.
//
// Protocol. stdin: one JSON object per line. Lines with `op` are input
// (see `handle`); the rest are leaf's replies to the browser's requests
// (`Browser.replied`). stdout: messages of one kind byte, a 4-byte
// little-endian length, and the body. `J`: a JSON request or event for
// leaf. `F`: a frame, its width and height as little-endian u32s, then BGRA
// pixels, row by row from the top.
//
// Environment: LEAF_BROWSER_URL (optional first page), LEAF_AGENT (named on
// the start page), LEAF_BROWSER_DARK (1 for dark, 0 for light),
// LEAF_BROWSER_LOG (set: debug lines on stderr, which leaf points at the log
// file; see src/browserlog.rs).

import AppKit
import WebKit

/// Debug lines for `LEAF_BROWSER_LOG`, on stderr. Safe from any queue.
enum HelperLog {
    static let on = !(ProcessInfo.processInfo.environment["LEAF_BROWSER_LOG"] ?? "").isEmpty
    static let started = Date()

    static func line(_ text: @autoclosure () -> String) {
        guard on else { return }
        let seconds = String(format: "%8.3f", Date().timeIntervalSince(started))
        FileHandle.standardError.write(Data("[helper \(seconds)] \(text())\n".utf8))
    }

    /// The first few of a kind, then every hundredth, as leaf's log does.
    static func worth(_ n: Int) -> Bool { n <= 3 || n % 100 == 0 }

    /// The scheme and host of a page, and nothing that may hold a secret:
    /// no user, path, query or fragment. People attach this log to issues.
    static func site(of address: String) -> String {
        if address.isEmpty { return "start page" }
        guard let parts = URLComponents(string: address), let host = parts.host, !host.isEmpty else {
            return "an address (not shown)"
        }
        let port = parts.port.map { ":\($0)" } ?? ""
        return "\(parts.scheme ?? "?")://\(host)\(port)"
    }

    /// An op from leaf without what was typed or pasted: sizes, positions
    /// and buttons only, and for keys whether they type text.
    static func describe(op: String, _ object: [String: Any]) -> String {
        let shown: [String]
        switch op {
        case "resize": shown = ["width", "height", "scale"]
        case "mouse": shown = ["action", "button", "x", "y"]
        case "scroll": shown = ["x", "y", "dx", "dy"]
        default: shown = []
        }
        var parts = [op] + shown.compactMap { key in object[key].map { "\(key)=\($0)" } }
        if op == "key" { parts.append((object["text"] as? String ?? "").isEmpty ? "named key" : "text key") }
        if op == "text" { parts.append("\((object["text"] as? String ?? "").count) characters") }
        return parts.joined(separator: " ")
    }
}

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

    /// Tells leaf the person closed the browser, then quits once that's out.
    func close() {
        _ = tell(["closed": [String: Any]()])
        queue.async { exit(0) }
    }
}

final class Surface: NSObject {
    let browser: Browser
    let output: LeafOutput
    var window: PaneWindow { browser.window }
    /// Holds `browser.root` with a clear column to its right; see `place`.
    let container = NSView()
    /// The pixels the terminal shows, and device pixels per point.
    var pixels = CGSize(width: 1280, height: 800)
    var scale: CGFloat = 2
    var size = NSSize(width: 640, height: 400)
    /// Frames taken and not yet written out. A few at once keep each stage
    /// busy: while one frame's pixels are read, the one before is written.
    var inFlight = 0
    /// Reads the window server's pictures into frames, in the order taken.
    let packing = DispatchQueue(label: "leaf.surface.packing", qos: .userInteractive)
    /// The last frame sent, read and written only on `packing`.
    var lastFrame: Data?
    /// The page's last snapshot, for frames taken while it can't answer.
    var lastPage: CGImage?
    /// Frames are taken often until this moment, then only now and then.
    var busyUntil = Date.distantPast
    var lastCapture = Date.distantPast
    /// The last press, to count double and triple clicks.
    var lastPress: (point: NSPoint, time: TimeInterval, count: Int)?
    /// The press that asked WebKit for a menu, which arrives asynchronously.
    var contextMenuPoint: NSPoint?
    /// What was on the clipboard before leaf put pasted text there, and the
    /// change count of leaf's own text, until it's put back.
    var pasteSnapshot: (items: [NSPasteboardItem], ours: Int)?
    /// The change count leaf's own restore left, which no copy made.
    var restoredCount = -1
    /// The toolbar button under the pointer, drawn lit.
    var hovered: ToolButton?
    /// Counted for `HelperLog`: ops from leaf, on the main queue, and frames
    /// sent and how the last one was captured, on `packing`.
    var received = 0
    var framesSent = 0
    var capturedBy = ""

    static let busyRate: TimeInterval = 1.0 / 120
    static let idleRate: TimeInterval = 1.0 / 4
    /// How long after input or a changed frame the busy rate holds.
    static let busyFor: TimeInterval = 1.2
    /// How many frames may be on their way at once. Two lets reading one
    /// overlap writing the other; more would only add latency.
    static let depth = 2

    init(output: LeafOutput) {
        self.output = output
        browser = Browser(host: .terminal(output))
        super.init()
        let window = browser.window
        window.drawnByTerminal = true
        window.acceptsMouseMovedEvents = true
        window.ignoresMouseEvents = true
        window.isOpaque = false
        window.backgroundColor = .clear
        window.hasShadow = false
        // On every space, so switching spaces never takes its picture away.
        window.collectionBehavior = [.canJoinAllSpaces, .stationary, .ignoresCycle, .fullScreenAuxiliary]
        window.contentView = container
        container.autoresizesSubviews = false
        browser.root.autoresizingMask = []
        container.addSubview(browser.root)
        place()
        NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification,
                                               object: nil, queue: .main) { [weak self] _ in self?.place() }
        // Hidden counts as off to WebKit, which would stop painting and slow
        // the page's timers. The switch is private API, looked up by name.
        let occlusion = NSSelectorFromString("_setWindowOcclusionDetectionEnabled:")
        if browser.web.responds(to: occlusion) {
            browser.web.perform(occlusion, with: false)
        } else {
            browser.notice("This page may update slowly",
                           "This macOS doesn't let leaf keep an off-screen page awake.")
        }
        browser.web.configuration.userContentController.addUserScript(
            WKUserScript(source: Chooser.selectScript, injectionTime: .atDocumentStart, forMainFrameOnly: false))
        browser.web.configuration.userContentController.addUserScript(
            WKUserScript(source: Surface.videoScript, injectionTime: .atDocumentStart, forMainFrameOnly: false))
        browser.onContextMenu = { [weak self] menu in self?.showMenu(menu) }
        if let dark = ProcessInfo.processInfo.environment["LEAF_BROWSER_DARK"] {
            NSApp.appearance = NSAppearance(named: dark == "1" ? .darkAqua : .aqua)
            browser.applyAppearance()
        }
        // Other native menus run modal tracking loops in windows nobody sees.
        // They close as they open, and the page carries on.
        NotificationCenter.default.addObserver(
            forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) { note in
                (note.object as? NSMenu)?.cancelTrackingWithoutAnimation()
            }
    }

    /// Copies each playing video onto a canvas laid over it. The window
    /// server leaves video layers out of its picture of a window, so a
    /// video showed as a black or empty box; a canvas is in the picture.
    /// The canvas sits right before the video and paints under it: the
    /// video's own layer is left out of the picture, so the canvas shows
    /// through, and the native controls and captions, which are in it, stay
    /// on top. It lets clicks through. A video with media keys (DRM) can't be
    /// copied and is left alone.
    static let videoScript = """
        (() => {
          const mirrors = new Map();
          // Positioned, a video paints after the canvas before it, and a
          // background would paint over the canvas. A rule rather than the
          // video's own style: any position the page gives the video wins
          // over this one, and dropping the mark undoes it.
          const sheet = "adoptedStyleSheets" in Document.prototype ? new CSSStyleSheet() : null;
          sheet?.replaceSync(":where(video[data-leaf-mirror]){position:relative}"
            + "video[data-leaf-mirror]{background-color:transparent!important}");
          // The document's sheets don't reach into a shadow root, and a page
          // can replace a root's sheets, so each placing checks.
          const styled = (root) => {
            if (sheet && root.adoptedStyleSheets && !root.adoptedStyleSheets.includes(sheet)) {
              root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
            }
          };
          const forget = (video) => {
            const mirror = mirrors.get(video);
            if (!mirror) return;
            mirror.canvas.remove();
            mirror.observer.disconnect();
            video.removeAttribute("data-leaf-mirror");
            mirrors.delete(video);
          };
          // Placing reads the layout, so it happens when the video's size
          // changes and now and then, not on every frame.
          const place = (video) => {
            const mirror = mirrors.get(video);
            if (!mirror) return;
            if (!video.isConnected) return forget(video);
            const canvas = mirror.canvas;
            if (canvas.nextSibling !== video) video.before(canvas);
            styled(video.getRootNode());
            const style = getComputedStyle(video);
            const rect = video.getBoundingClientRect();
            const s = canvas.style;
            const shown = rect.width > 0 && rect.height > 0 && style.visibility !== "hidden";
            s.display = shown ? "block" : "none";
            if (!shown) return;
            s.position = style.position === "fixed" ? "fixed" : "absolute";
            // The video's box in layout pixels first: measuring the canvas
            // then tells how much the boxes around them scale it.
            const across = video.offsetWidth || rect.width, down = video.offsetHeight || rect.height;
            s.width = across + "px";
            s.height = down + "px";
            s.objectFit = style.objectFit;
            s.objectPosition = style.objectPosition;
            s.opacity = style.opacity;
            s.zIndex = style.zIndex;
            s.borderRadius = style.borderRadius;
            // Moved by how far it is from the video, which works whatever
            // box it's placed in.
            const at = canvas.getBoundingClientRect();
            const sx = at.width / across || 1, sy = at.height / down || 1;
            s.width = rect.width / sx + "px";
            s.height = rect.height / sy + "px";
            s.left = (parseFloat(s.left) || 0) + (rect.left - at.left) / sx + "px";
            s.top = (parseFloat(s.top) || 0) + (rect.top - at.top) / sy + "px";
            // No more pixels than the video has or the pane shows.
            const width = Math.min(video.videoWidth, Math.ceil(rect.width * (window.devicePixelRatio || 1)));
            const height = Math.round(width * video.videoHeight / Math.max(1, video.videoWidth));
            if (width > 0 && (canvas.width !== width || canvas.height !== height)) {
              canvas.width = width;
              canvas.height = height;
              // Resizing clears the canvas, and a paused video sends no new frame.
              try { mirror.context.drawImage(video, 0, 0, width, height); } catch (_) {}
            }
          };
          const draw = (video) => {
            const mirror = mirrors.get(video);
            if (!mirror) return;
            // Keys can come after the first frame.
            if (video.mediaKeys) return forget(video);
            if (mirror.canvas.width === 0) place(video);
            if (mirror.canvas.width === 0) return;
            try {
              mirror.context.drawImage(video, 0, 0, mirror.canvas.width, mirror.canvas.height);
            } catch (_) {}
          };
          const track = (video) => {
            if (mirrors.has(video) || video.mediaKeys || !video.requestVideoFrameCallback) return;
            const canvas = document.createElement("canvas");
            const context = canvas.getContext("2d");
            if (!context) return;
            // Sized by `place` once the video knows its own size.
            canvas.width = 0;
            canvas.height = 0;
            canvas.setAttribute("aria-hidden", "true");
            canvas.style.cssText = "position:absolute;left:0;top:0;margin:0;padding:0;border:0;pointer-events:none";
            const observer = new ResizeObserver(() => place(video));
            const mirror = { canvas, context, observer };
            mirrors.set(video, mirror);
            video.setAttribute("data-leaf-mirror", "");
            observer.observe(video);
            const frame = () => {
              // A video tracked again after it left the page has a new
              // chain; this one stops here.
              if (mirrors.get(video) !== mirror) return;
              draw(video);
              video.requestVideoFrameCallback(frame);
            };
            video.requestVideoFrameCallback(frame);
          };
          const show = (video) => {
            track(video);
            place(video);
            draw(video);
          };
          // A video put on the page with a frame already loaded, or put back
          // while paused, sends none of the events below.
          const added = (node) => {
            if (node instanceof HTMLVideoElement) {
              if (node.readyState >= 2) show(node);
            } else if (node.querySelectorAll) {
              for (const video of node.querySelectorAll("video")) if (video.readyState >= 2) show(video);
            }
          };
          // Media events don't bubble, but they pass the document on the
          // way down. They stop at a shadow root, so each root gets them too.
          const listen = (root) => {
            for (const type of ["loadeddata", "playing", "seeked"]) {
              root.addEventListener(type, (event) => {
                if (event.target instanceof HTMLVideoElement) show(event.target);
              }, true);
            }
            new MutationObserver((records) => {
              for (const record of records) record.addedNodes.forEach(added);
            }).observe(root, { childList: true, subtree: true });
          };
          listen(document);
          const attachShadow = Element.prototype.attachShadow;
          Element.prototype.attachShadow = function (init) {
            const root = attachShadow.call(this, init);
            listen(root);
            return root;
          };
          // The page can move a video without resizing it.
          setInterval(() => mirrors.forEach((_, video) => place(video)), 250);
        })();
        """

    /// Puts the window just past the outer edge of the leftmost display,
    /// with one clear point of it inside. The window server keeps a picture
    /// only of windows that touch a display, and capturing that picture
    /// takes a millisecond or two, where asking WebKit for one takes a
    /// tenth of a second or more. The point inside is empty, so nothing
    /// shows, and clicks pass through it.
    func place() {
        let screens = NSScreen.screens.map(\.frame)
        guard let edge = screens.min(by: { $0.minX < $1.minX }) else {
            window.setFrame(NSRect(x: -32000, y: -32000, width: size.width, height: size.height), display: true)
            return
        }
        window.setFrame(NSRect(x: edge.minX - size.width, y: edge.minY, width: size.width + 1, height: size.height),
                        display: true)
        // After the window: its size isn't the page's, which stops a point short.
        browser.root.frame = NSRect(origin: .zero, size: size)
        // An open dialog keeps its buttons in the new bounds.
        browser.root.subviews.compactMap { $0 as? Dialog }.forEach { $0.place() }
    }

    // MARK: Starting

    func start() {
        window.orderFrontRegardless()
        listen()
        let initial = ProcessInfo.processInfo.environment["LEAF_BROWSER_URL"] ?? ""
        HelperLog.line("started, macOS \(ProcessInfo.processInfo.operatingSystemVersionString); "
            + "screens \(NSScreen.screens.map { NSStringFromRect($0.frame) }); window \(NSStringFromRect(window.frame)); "
            + "page \(HelperLog.site(of: initial))")
        if initial.isEmpty {
            browser.showHome()
            browser.focusAddress()
        } else {
            window.makeFirstResponder(browser.web)
            browser.navigate(initial)
        }
        browser.askWhichAgent()
        // Ticks twice per frame: a frame that takes a little longer than the
        // busy rate then waits half a frame for the next tick, not a whole
        // one, which would halve the frame rate.
        let timer = Timer(timeInterval: Surface.busyRate / 2, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(timer, forMode: .common)
        // leaf going away closes stdin; this catches a leaf that was killed
        // before it could.
        let parent = getppid()
        let watch = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
            if getppid() != parent { exit(0) }
            // Picks up `leaf browser bar` while the pane is open.
            guard let self else { return }
            let barWasShown = self.browser.addressBarShown
            self.browser.pollBarMode(animated: true)
            if self.browser.addressBarShown != barWasShown { self.busy() }
        }
        RunLoop.main.add(watch, forMode: .common)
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
                DispatchQueue.main.async { self?.received(line) }
            }
        }
    }

    func received(_ line: Data) {
        guard let object = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any] else {
            HelperLog.line("couldn't read a \(line.count)-byte line from leaf as JSON")
            return
        }
        if let op = object["op"] as? String {
            received += 1
            if op == "resize" || HelperLog.worth(received) {
                HelperLog.line("op \(received): \(HelperLog.describe(op: op, object))")
            }
            handle(object)
        } else {
            browser.replied(line)
        }
    }

    // MARK: Frames

    func busy() {
        busyUntil = Date().addingTimeInterval(Surface.busyFor)
    }

    func tick() {
        // The minimal bar follows the pointer leaf reports; its fade needs
        // frames at the busy rate to show.
        let barWasShown = browser.addressBarShown
        browser.updateAddressBarHover()
        if browser.addressBarShown != barWasShown { busy() }
        let now = Date()
        let rate = now < busyUntil || browser.web.isLoading ? Surface.busyRate : Surface.idleRate
        guard inFlight < Surface.depth, now.timeIntervalSince(lastCapture) >= rate * 0.9 else { return }
        capture()
    }

    func capture() {
        inFlight += 1
        lastCapture = Date()
        window.displayIfNeeded()
        // The size goes with the picture: a resize can land before it's sent.
        let (size, pixels) = (browser.root.frame.size, self.pixels)
        // Only asking for the picture happens here. Reading its pixels makes
        // the window server's copy real, which takes several milliseconds
        // at Retina sizes (about 15 for a 6 megapixel pane), so that waits
        // for the packing queue, where it can't hold up the page or the
        // input, and runs while the frame before is still being written.
        guard window.frame.width > 1,
              let image = CGWindowListCreateImage(.null, .optionIncludingWindow, CGWindowID(window.windowNumber),
                                                  [.bestResolution, .boundsIgnoreFraming]) else {
            packing.async { self.captured(by: "WebKit snapshot (no window server picture)") }
            return snapshot()
        }
        let content = size.width / window.frame.width
        packing.async {
            switch Surface.packed(image, content: content, width: Int(pixels.width), height: Int(pixels.height)) {
            case .frame(let body):
                self.captured(by: "window server")
                self.send(body: body)
            case .blank:
                self.captured(by: "WebKit snapshot (window server picture was blank)")
                DispatchQueue.main.async { self.snapshot() }
            case .unusual(let picture):
                self.captured(by: "window server, redrawn (\(picture.width)x\(picture.height) for \(pixels))")
                self.send(layers: [(picture, CGRect(origin: .zero, size: size))], size: size, pixels: pixels)
            }
        }
    }

    /// Logs how frames are captured whenever that changes. Runs on `packing`.
    func captured(by way: String) {
        guard HelperLog.on, way != capturedBy else { return }
        capturedBy = way
        HelperLog.line("capturing by \(way)")
    }

    /// No picture from the window server (the displays are asleep, say):
    /// WebKit's snapshot, with the browser's own views drawn over it. A page
    /// paused in `alert` or `confirm` can't answer, and its dialog still has
    /// to show: after a moment the last picture of it stands in.
    func snapshot() {
        let configuration = WKSnapshotConfiguration()
        configuration.afterScreenUpdates = true
        var answered = false
        let finish = { [weak self] (page: CGImage?) in
            guard let self, !answered else { return }
            answered = true
            if let page { self.lastPage = page }
            let layers = self.composed(page: self.lastPage)
            let (size, pixels) = (self.browser.root.frame.size, self.pixels)
            self.packing.async { self.send(layers: layers, size: size, pixels: pixels) }
        }
        browser.web.takeSnapshot(with: configuration) { page, _ in
            finish(page?.cgImage(forProposedRect: nil, context: nil, hints: nil))
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { finish(nil) }
    }

    /// What the window server's picture makes.
    enum Packed {
        /// A frame's body, ready to send.
        case frame(Data)
        /// Fully transparent, as the window server's picture is of a window
        /// it isn't drawing. The browser's own background is opaque.
        case blank
        /// Not the size or layout a frame can be copied from, so it's drawn
        /// instead: the browser's part of the window, without the clear column.
        case unusual(CGImage)
    }

    /// Reads the window server's picture once, straight from its buffer:
    /// checks it isn't blank, and copies the browser's part of each row
    /// into a frame body (the size, then BGRA rows). One pass and one copy,
    /// with no drawing, so no time spent converting colors.
    static func packed(_ image: CGImage, content: CGFloat, width: Int, height: Int) -> Packed {
        let shown = Int((CGFloat(image.width) * content).rounded())
        guard shown > 0, let data = image.dataProvider?.data, let base = CFDataGetBytePtr(data) else { return .blank }
        let length = CFDataGetLength(data)
        let stride = image.bytesPerRow
        let row = shown * 4
        guard image.height > 0, (image.height - 1) * stride + row <= length else { return .blank }
        // A few dozen pixels spread over the picture tell a blank one.
        let samples = 64
        let blank = (0..<samples).allSatisfy { n in
            let y = n * image.height / samples, x = (n * 7919) % shown
            let at = y * stride + x * 4
            return base[at] == 0 && base[at + 3] == 0
        }
        if blank { return .blank }
        let info = image.bitmapInfo
        // The page is laid out in whole points, so at 2x a pane an odd
        // number of pixels across or down comes out a pixel larger than
        // asked. That pixel is cut off, not scaled away: scaling would blur
        // every frame and redraw it, which is several times slower.
        guard image.bitsPerPixel == 32, image.bitsPerComponent == 8, info.contains(.byteOrder32Little),
              [.premultipliedFirst, .noneSkipFirst, .first].contains(image.alphaInfo),
              (width...width + 1).contains(shown), (height...height + 1).contains(image.height) else {
            let cropped = image.cropping(to: CGRect(x: 0, y: 0, width: shown, height: image.height))
            return cropped.map(Packed.unusual) ?? .blank
        }
        let out = width * 4
        var body = Data(count: 8 + out * height)
        body.withUnsafeMutableBytes { buffer in
            guard let start = buffer.baseAddress else { return }
            start.storeBytes(of: UInt32(width).littleEndian, as: UInt32.self)
            start.storeBytes(of: UInt32(height).littleEndian, toByteOffset: 4, as: UInt32.self)
            if stride == out {
                memcpy(start + 8, base, out * height)
            } else {
                for y in 0..<height {
                    memcpy(start + 8 + y * out, base + y * stride, out)
                }
            }
        }
        return .frame(body)
    }

    /// Turns layers into a frame and sends it. Runs on `packing`.
    func send(layers: [(image: CGImage, rect: CGRect)], size: CGSize, pixels: CGSize) {
        let (width, height) = (Int(pixels.width), Int(pixels.height))
        guard let frame = Surface.bgra(layers, in: size, width: width, height: height) else { return done() }
        var body = Data(capacity: 8 + frame.count)
        var w32 = UInt32(width).littleEndian, h32 = UInt32(height).littleEndian
        body.append(Data(bytes: &w32, count: 4))
        body.append(Data(bytes: &h32, count: 4))
        body.append(frame)
        send(body: body)
    }

    /// Sends a frame's body, unless it's the one sent last. Runs on
    /// `packing`. leaf decides how sharp to show it.
    func send(body: Data) {
        guard body != lastFrame else { return done() }
        lastFrame = body
        framesSent += 1
        if HelperLog.worth(framesSent) { HelperLog.line("sending frame \(framesSent), \(body.count) bytes") }
        // A changed frame keeps the busy rate, so an animation or a video
        // plays at full speed without input to wake it.
        DispatchQueue.main.async { self.busy() }
        output.send(kind: UInt8(ascii: "F"), body) { self.done() }
    }

    func done() {
        DispatchQueue.main.async { self.inFlight -= 1 }
    }

    /// Layers in the window's points, origin at the bottom left, drawn at
    /// exactly `width` × `height` pixels, as BGRA.
    static func bgra(_ layers: [(image: CGImage, rect: CGRect)], in size: CGSize, width: Int, height: Int) -> Data? {
        guard width > 0, height > 0, size.width > 0, size.height > 0,
              let space = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        var data = Data(count: width * height * 4)
        let drawn: Bool = data.withUnsafeMutableBytes { buffer in
            let info = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.noneSkipFirst.rawValue
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: space, bitmapInfo: info) else { return false }
            context.scaleBy(x: CGFloat(width) / size.width, y: CGFloat(height) / size.height)
            context.interpolationQuality = .medium
            for (image, rect) in layers { context.draw(image, in: rect) }
            return true
        }
        return drawn ? data : nil
    }

    /// The window as the person would see it, without the window server: the
    /// page's snapshot, then everything over it (the bar, find, the
    /// composer, lists and dialogs). Each view draws itself here.
    func composed(page: CGImage?) -> [(image: CGImage, rect: CGRect)] {
        var layers: [(image: CGImage, rect: CGRect)] = []
        let root = browser.root
        if let background = Surface.picture(of: root, drawingSubviews: false) {
            layers.append((background, root.bounds))
        }
        for view in root.subviews where !view.isHidden && view.alphaValue > 0 {
            if view === browser.web {
                if let page { layers.append((page, view.frame)) }
            } else if let picture = Surface.picture(of: view) {
                layers.append((picture, view.frame))
            }
            // The loading line is a bare layer, which views' drawing leaves out.
            if view === browser.bar, browser.progress.opacity > 0, let color = browser.progress.backgroundColor,
               let line = Surface.solid(color) {
                layers.append((line, CGRect(x: view.frame.minX, y: view.frame.minY,
                                            width: browser.progress.frame.width, height: 2)))
            }
        }
        return layers
    }

    /// A view drawn now, whatever macOS thinks of the window. AppKit's own
    /// caching draws layer backgrounds and flipped text the right way up.
    static func picture(of view: NSView, drawingSubviews: Bool = true) -> CGImage? {
        if !drawingSubviews {
            guard let color = view.layer?.backgroundColor else { return nil }
            return solid(color)
        }
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return nil }
        view.cacheDisplay(in: view.bounds, to: rep)
        return rep.cgImage
    }

    /// One pixel of `color`, stretched to fill a rect when drawn.
    static func solid(_ color: CGColor) -> CGImage? {
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4, space: space,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        context.setFillColor(color)
        context.fill(CGRect(x: 0, y: 0, width: 1, height: 1))
        return context.makeImage()
    }

    // MARK: Input from leaf

    func handle(_ request: [String: Any]) {
        guard let op = request["op"] as? String else { return }
        switch op {
        case "resize":
            resize(width: number(request["width"]), height: number(request["height"]), scale: number(request["scale"]))
        case "mouse":
            input()
            mouse(request)
        case "scroll":
            input()
            scroll(x: number(request["x"]), y: number(request["y"]),
                   dx: number(request["dx"]), dy: number(request["dy"]), mods: modifiers(request["mods"]))
        case "key":
            input()
            key(request["key"] as? String ?? "", text: request["text"] as? String ?? "", mods: modifiers(request["mods"]))
        case "text":
            input()
            insert(request["text"] as? String ?? "")
        default:
            break
        }
    }

    func number(_ value: Any?) -> CGFloat {
        (value as? NSNumber).map { CGFloat(truncating: $0) } ?? 0
    }

    func input() {
        browser.lastInputAt = Date()
        busy()
    }

    func resize(width: CGFloat, height: CGFloat, scale: CGFloat) {
        guard width >= 1, height >= 1 else { return }
        // Fractional for a pane drawn smaller than it shows (see leaf's
        // `reduction`): the page keeps its layout.
        self.scale = scale > 0 ? scale : 1
        pixels = CGSize(width: width.rounded(), height: height.rounded())
        size = NSSize(width: (width / self.scale).rounded(), height: (height / self.scale).rounded())
        place()
        HelperLog.line("resized to \(pixels) pixels at scale \(self.scale); window \(NSStringFromRect(window.frame))")
        packing.async { self.lastFrame = nil }
        busy()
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

    /// A point in the pane's pixels from its top left, in the window, and
    /// the window it lands in: a sheet when one is over that spot.
    func target(x: CGFloat, y: CGFloat) -> (NSWindow, NSPoint) {
        let inMain = NSPoint(x: x / scale, y: window.frame.height - y / scale)
        let onScreen = window.convertPoint(toScreen: inMain)
        if let sheet = window.attachedSheet, sheet.frame.contains(onScreen) {
            return (sheet, sheet.convertPoint(fromScreen: onScreen))
        }
        return (window, inMain)
    }

    func mouse(_ request: [String: Any]) {
        let (target, point) = target(x: number(request["x"]), y: number(request["y"]))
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
            if target === window {
                let rootPoint = browser.root.convert(point, from: nil)
                if button == "right" || (button == "left" && flags.contains(.control)) {
                    contextMenuPoint = rootPoint
                }
                if let chooser = browser.root.subviews.last as? Chooser, !chooser.frame.contains(rootPoint) {
                    chooser.finish(nil)
                }
            }
            if let last = lastPress, now - last.time < NSEvent.doubleClickInterval,
               abs(last.point.x - point.x) < 5, abs(last.point.y - point.y) < 5 {
                clicks = last.count + 1
            }
            lastPress = (point, now, clicks)
        } else if action == "up", let last = lastPress {
            clicks = last.count
        }
        if target === window, action == "move" || action == "drag" {
            hover(at: point)
            browser.terminalPointer = point
        }
        guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: flags, timestamp: now,
                                             windowNumber: target.windowNumber, context: nil, eventNumber: 0,
                                             clickCount: action == "move" ? 0 : clicks,
                                             pressure: action == "down" || action == "drag" ? 1 : 0) else { return }
        // AppKit routes a posted move by the real pointer, which is never
        // over this window, and WKWebView's own mouseMoved ignores moves:
        // WebKit takes them only from the owner of its tracking area.
        if type == .mouseMoved, target === window {
            // The owner is a private NSObject, not a responder.
            let moved = #selector(NSResponder.mouseMoved(with:))
            let owner = browser.web.trackingAreas.lazy.filter { $0.options.contains(.mouseMoved) }
                .compactMap { $0.owner as AnyObject? }.first { $0.responds(to: moved) }
            _ = owner?.perform(moved, with: event)
            return
        }
        // Through the app's queue rather than straight to the window: a
        // button or a text field tracks a press in a loop that reads that
        // queue, and would never see a release sent any other way.
        NSApp.postEvent(event, atStart: false)
    }

    /// Wheel events can only be made through Core Graphics. Made that way
    /// they belong to no window, and AppKit reads their screen position as
    /// the position in the window they're sent to, so the position given is
    /// the one in that window.
    func scroll(x: CGFloat, y: CGFloat, dx: CGFloat, dy: CGFloat, mods: NSEvent.ModifierFlags) {
        let (target, point) = target(x: x, y: y)
        guard let cg = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
                               wheel1: Int32((-dy / scale).rounded()), wheel2: Int32((-dx / scale).rounded()),
                               wheel3: 0) else { return }
        let top = NSScreen.screens.first?.frame.height ?? 0
        cg.location = CGPoint(x: point.x, y: top - point.y)
        // Continuous, as a trackpad's are: WebKit moves the page by exactly
        // this much at once, rather than easing there over several frames.
        // leaf asks for whole cell rows, so the rows already in the
        // terminal come back one place up or down.
        cg.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        var flags = CGEventFlags()
        if mods.contains(.shift) { flags.insert(.maskShift) }
        if mods.contains(.control) { flags.insert(.maskControl) }
        if mods.contains(.option) { flags.insert(.maskAlternate) }
        if mods.contains(.command) { flags.insert(.maskCommand) }
        cg.flags = flags
        guard let event = NSEvent(cgEvent: cg) else { return }
        target.sendEvent(event)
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
        let target = window.attachedSheet ?? window
        guard let down = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags,
                                          timestamp: ProcessInfo.processInfo.systemUptime,
                                          windowNumber: target.windowNumber, context: nil,
                                          characters: characters, charactersIgnoringModifiers: unmodified,
                                          isARepeat: false, keyCode: code),
              let up = NSEvent.keyEvent(with: .keyUp, location: .zero, modifierFlags: flags,
                                        timestamp: ProcessInfo.processInfo.systemUptime,
                                        windowNumber: target.windowNumber, context: nil,
                                        characters: characters, charactersIgnoringModifiers: unmodified,
                                        isARepeat: false, keyCode: code) else { return }
        // ⌘ and ⌃ shortcuts go to the menu bar first, as they would in front:
        // the app is never active, so AppKit won't offer them itself.
        if flags.contains(.command) || flags.contains(.control) {
            let before = NSPasteboard.general.changeCount
            if let action = performMenuItem(for: down, in: NSApp.mainMenu) {
                // Only what a copy or cut put there leaves the Mac.
                if action == #selector(NSText.copy(_:)) || action == #selector(NSText.cut(_:)) {
                    shareClipboard(changedFrom: before)
                }
                return
            }
            if target.performKeyEquivalent(with: down) { return }
        }
        target.sendEvent(down)
        target.sendEvent(up)
    }

    /// Finds the menu item a key event names and performs it, aiming items
    /// without a target at the window's focus. The action, when one ran.
    func performMenuItem(for event: NSEvent, in menu: NSMenu?) -> Selector? {
        guard let menu else { return nil }
        let wanted = event.modifierFlags.intersection([.command, .shift, .option, .control])
        let key = event.charactersIgnoringModifiers?.lowercased() ?? ""
        for item in menu.items {
            if let action = performMenuItem(for: event, in: item.submenu) { return action }
            guard let action = item.action, !item.keyEquivalent.isEmpty else { continue }
            var mask = item.keyEquivalentModifierMask
            // An upper-case key equivalent means shift.
            if item.keyEquivalent != item.keyEquivalent.lowercased() { mask.insert(.shift) }
            guard item.keyEquivalent.lowercased() == key, mask == wanted else { continue }
            let performed: Bool
            if let target = item.target {
                performed = NSApp.sendAction(action, to: target, from: item)
            } else {
                performed = (window.attachedSheet ?? window).firstResponder?.tryToPerform(action, with: item) ?? false
            }
            return performed ? action : nil
        }
        return nil
    }

    /// After a copy or cut, hands what it copied to leaf, which puts it on
    /// the clipboard of whatever device shows the terminal. WebKit copies a
    /// moment later, so this waits for the clipboard to change from `count`,
    /// what it was just before.
    func shareClipboard(changedFrom count: Int, tries: Int = 6) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self else { return }
            let board = NSPasteboard.general
            guard board.changeCount != count, board.changeCount != self.restoredCount else {
                if tries > 0 { self.shareClipboard(changedFrom: count, tries: tries - 1) }
                return
            }
            if let text = board.string(forType: .string), !text.isEmpty {
                _ = self.output.tell(["clipboard": ["text": text]])
            }
        }
    }

    /// Lights the toolbar button under the pointer: tracking areas only
    /// follow the real pointer.
    func hover(at point: NSPoint) {
        var view = container.hitTest(point)
        while let current = view, !(current is ToolButton) { view = current.superview }
        let button = view as? ToolButton
        guard button !== hovered else { return }
        hovered?.hovering = false
        button?.hovering = true
        hovered = button
    }

    /// Pastes text as `cmd+v` would, with the page's `paste` event, in order
    /// with the keys around it: the text goes on the clipboard for the
    /// moment it takes, and what was there before comes back.
    func insert(_ text: String) {
        guard !text.isEmpty else { return }
        let board = NSPasteboard.general
        // Pastes in quick succession keep the clipboard from before the
        // first: the one in between is leaf's own.
        let saved: [NSPasteboardItem]
        if let pending = pasteSnapshot, board.changeCount == pending.ours {
            saved = pending.items
        } else {
            saved = board.pasteboardItems?.map { item -> NSPasteboardItem in
                let copy = NSPasteboardItem()
                for type in item.types {
                    if let data = item.data(forType: type) { copy.setData(data, forType: type) }
                }
                return copy
            } ?? []
        }
        board.clearContents()
        board.setString(text, forType: .string)
        let ours = board.changeCount
        pasteSnapshot = (saved, ours)
        key("", text: "v", mods: .command)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            // A later paste restores instead; something copied since stays.
            guard let self, let pending = self.pasteSnapshot, pending.ours == ours else { return }
            self.pasteSnapshot = nil
            guard board.changeCount == ours else { return }
            board.clearContents()
            if !pending.items.isEmpty { board.writeObjects(pending.items) }
            self.restoredCount = board.changeCount
        }
    }

    /// Lists a context menu's items over the page where it was asked for.
    /// A picked item runs as if chosen from the native menu.
    func showMenu(_ menu: NSMenu) {
        let point = contextMenuPoint ?? NSPoint(x: browser.web.frame.midX, y: browser.web.frame.midY)
        contextMenuPoint = nil
        let items = menu.items.filter { !$0.isSeparatorItem && !$0.isHidden && $0.submenu == nil && $0.action != nil }
        guard !items.isEmpty else { return }
        let options = items.map { Chooser.Option(label: $0.title, disabled: !$0.isEnabled) }
        Chooser.show(over: browser.web, in: browser.root, options: options, selected: -1, at: point) { index in
            guard let index, items.indices.contains(index), let action = items[index].action else { return }
            NSApp.sendAction(action, to: items[index].target, from: items[index])
        }
    }
}

extension NSView {
    /// The page view somewhere inside this one.
    var pageView: WKWebView? {
        if let web = self as? WKWebView { return web }
        for view in subviews { if let web = view.pageView { return web } }
        return nil
    }
}

// MARK: - Choosing in a <select>

/// A `<select>` menu's choices, listed over the page. WebKit would open a
/// native menu nobody could see.
final class Chooser: NSView {
    struct Option {
        let label: String
        let disabled: Bool
    }

    let options: [Option]
    var highlighted: Int
    let done: (Int?) -> Void
    let list = NSStackView()
    let scroll = NSScrollView()
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    static let rowHeight: CGFloat = 26

    /// `<select>` presses are stopped before WebKit opens its menu, and their
    /// choices go to the helper; `__leafChoose` applies the answer as a
    /// person picking it would, with `input` and `change` events.
    static let selectScript = """
        (() => {
          document.addEventListener("mousedown", (event) => {
            const el = event.target && event.target.closest ? event.target.closest("select") : null;
            if (!el || el.multiple || el.size > 1 || el.disabled || event.button !== 0) return;
            event.preventDefault();
            el.focus();
            window.__leafSelect = el;
            // The rows stand for these options, wherever the page moves them.
            window.__leafOptions = Array.from(el.options).slice(0, 1000);
            const rect = el.getBoundingClientRect();
            const options = window.__leafOptions.map((o) => ({
              label: (o.label || o.text || "").trim(),
              disabled: o.disabled || (o.parentElement && o.parentElement.tagName === "OPTGROUP" && o.parentElement.disabled),
            }));
            window.webkit.messageHandlers.leaf.postMessage({ choose: options, selected: el.selectedIndex,
              at: [rect.left, rect.bottom, rect.width] });
          }, true);
          window.__leafChoose = (row) => {
            const el = window.__leafSelect;
            const option = (window.__leafOptions || [])[row];
            if (!el || !option || option.disabled) return;
            const index = Array.from(el.options).indexOf(option);
            if (index < 0 || el.selectedIndex === index) return;
            el.selectedIndex = index;
            el.dispatchEvent(new Event("input", { bubbles: true }));
            el.dispatchEvent(new Event("change", { bubbles: true }));
          };
        })();
        """

    /// Lists `options` under `anchor` (page points: left, bottom, width).
    static func show(over web: WKWebView, in root: NSView, options: [Option], selected: Int,
                     anchor: [CGFloat], done: @escaping (Int?) -> Void) {
        let zoom = web.pageZoom
        let left = (anchor.first ?? 20) * zoom, bottom = (anchor.dropFirst().first ?? 40) * zoom
        let width = max(180, min(420, (anchor.dropFirst(2).first ?? 200) * zoom + 40))
        // The page view isn't flipped: count from its top edge.
        let corner = NSPoint(x: web.frame.minX + left, y: web.frame.maxY - bottom - 4)
        present(Chooser(options: options, selected: selected, done: done), in: root, below: corner, width: width,
                tallest: web.frame.height - 24)
    }

    /// Lists `options` with their top left corner at `point`, in `root`.
    static func show(over web: WKWebView, in root: NSView, options: [Option], selected: Int, at point: NSPoint,
                     done: @escaping (Int?) -> Void) {
        let widest = options.map { ($0.label as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 13)]).width }
            .max() ?? 160
        present(Chooser(options: options, selected: selected, done: done), in: root, below: point,
                width: max(180, min(360, widest + 40)), tallest: web.frame.height - 24)
    }

    private static func present(_ chooser: Chooser, in root: NSView, below corner: NSPoint, width: CGFloat,
                                tallest: CGFloat) {
        root.subviews.compactMap { $0 as? Chooser }.forEach { $0.finish(nil) }
        let height = min(CGFloat(chooser.options.count) * rowHeight + 8, max(120, tallest))
        var origin = NSPoint(x: corner.x, y: corner.y - height)
        origin.x = min(max(8, origin.x), root.bounds.width - width - 8)
        origin.y = max(8, origin.y)
        chooser.frame = NSRect(origin: origin, size: NSSize(width: width, height: height))
        root.addSubview(chooser)
        root.window?.makeFirstResponder(chooser)
        chooser.reveal()
    }

    init(options: [Option], selected: Int, done: @escaping (Int?) -> Void) {
        self.options = options
        highlighted = max(0, min(selected, options.count - 1))
        self.done = done
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 8
        layer?.cornerCurve = .continuous
        layer?.borderWidth = 1
        layer?.shadowOpacity = 0.18
        layer?.shadowRadius = 12
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            layer?.borderColor = NSColor.labelColor.withAlphaComponent(0.12).cgColor
        }
        list.orientation = .vertical
        list.spacing = 0
        list.alignment = .leading
        for (index, option) in options.enumerated() {
            let row = NSButton(title: option.label.isEmpty ? " " : option.label, target: self, action: #selector(pick(_:)))
            row.tag = index
            row.isBordered = false
            row.alignment = .left
            row.font = .systemFont(ofSize: 13)
            row.isEnabled = !option.disabled
            row.wantsLayer = true
            row.layer?.cornerRadius = 5
            row.translatesAutoresizingMaskIntoConstraints = false
            row.heightAnchor.constraint(equalToConstant: Chooser.rowHeight).isActive = true
            list.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: list.widthAnchor).isActive = true
        }
        let document = FlippedView()
        document.addSubview(list)
        scroll.documentView = document
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false
        addSubview(scroll)
        paint()
    }

    required init?(coder: NSCoder) { nil }

    override func layout() {
        super.layout()
        scroll.frame = bounds.insetBy(dx: 4, dy: 4)
        let width = scroll.contentSize.width
        list.frame = NSRect(x: 0, y: 0, width: width, height: CGFloat(options.count) * Chooser.rowHeight)
        scroll.documentView?.frame = list.frame
    }

    func paint() {
        for (index, row) in list.arrangedSubviews.enumerated() {
            guard let button = row as? NSButton else { continue }
            let on = index == highlighted
            button.contentTintColor = on ? .white : nil
            button.attributedTitle = NSAttributedString(string: "  " + button.title.trimmingCharacters(in: .whitespaces), attributes: [
                .font: NSFont.systemFont(ofSize: 13),
                .foregroundColor: on ? NSColor.white : (button.isEnabled ? NSColor.labelColor : NSColor.tertiaryLabelColor),
            ])
            button.layer?.backgroundColor = on ? NSColor.controlAccentColor.cgColor : NSColor.clear.cgColor
        }
    }

    func reveal() {
        layoutSubtreeIfNeeded()
        let top = CGFloat(highlighted) * Chooser.rowHeight
        scroll.contentView.scrollToVisible(NSRect(x: 0, y: top, width: 1, height: Chooser.rowHeight))
    }

    @objc func pick(_ sender: NSButton) { finish(sender.tag) }

    func finish(_ index: Int?) {
        let window = self.window
        removeFromSuperview()
        done(index)
        if let web = window?.contentView?.pageView {
            window?.makeFirstResponder(web)
        }
    }

    func move(_ step: Int) {
        var next = highlighted
        repeat {
            next += step
        } while options.indices.contains(next) && options[next].disabled
        guard options.indices.contains(next) else { return }
        highlighted = next
        paint()
        reveal()
    }

    override func keyDown(with event: NSEvent) {
        switch event.keyCode {
        case 126: move(-1)
        case 125: move(1)
        case 36, 76: if !options[highlighted].disabled { finish(highlighted) }
        case 53: finish(nil)
        default: super.keyDown(with: event)
        }
    }
}

final class FlippedView: NSView {
    override var isFlipped: Bool { true }
}

// MARK: - Dialogs

/// A card over the page that asks or tells the person something: what a
/// page's `alert`, `confirm` and `prompt` show, the paths of files to
/// upload, and leaf's own notices. Sheets and open panels are windows of
/// their own, which the terminal can't show.
final class Dialog: NSView, NSTextFieldDelegate {
    struct Field {
        var value = ""
        var placeholder = ""
    }

    let field: NSTextField?
    /// The message scrolls in its own space, so a long one never pushes the
    /// buttons out of the pane.
    let message = NSTextView()
    let messageScroll = NSScrollView()
    var messageHeight: CGFloat = 0
    let note = NSTextField(labelWithString: "")
    let titleLabel = NSTextField(labelWithString: "")
    var buttons: [NSButton] = []
    /// Checks the field before the first button closes the dialog; a reason
    /// keeps it open with that reason shown.
    let validate: ((String) -> String?)?
    /// The button pressed (0 is the first, the default), or nil for Esc,
    /// and the field's text.
    var done: ((Int?, String) -> Void)?
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { field == nil }

    @discardableResult
    static func show(in root: NSView, title: String, message: String, field: Field? = nil, buttons: [String],
                     validate: ((String) -> String?)? = nil, done: @escaping (Int?, String) -> Void) -> Dialog {
        // One at a time: an earlier one is answered as dismissed.
        root.subviews.compactMap { $0 as? Dialog }.forEach { $0.finish(nil) }
        let dialog = Dialog(title: title, message: message, field: field, buttons: buttons,
                            validate: validate, done: done)
        root.addSubview(dialog)
        dialog.place()
        root.window?.makeFirstResponder(dialog.field ?? dialog)
        dialog.field?.currentEditor()?.moveToEndOfDocument(nil)
        return dialog
    }

    init(title: String, message: String, field: Field?, buttons: [String], validate: ((String) -> String?)?,
         done: @escaping (Int?, String) -> Void) {
        self.field = field.map { spec in
            let input = NSTextField(string: spec.value)
            input.placeholderString = spec.placeholder
            input.font = .systemFont(ofSize: 13)
            return input
        }
        self.validate = validate
        self.done = done
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 12
        layer?.cornerCurve = .continuous
        layer?.borderWidth = 1
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            layer?.borderColor = NSColor.labelColor.withAlphaComponent(0.14).cgColor
        }
        titleLabel.stringValue = title
        titleLabel.font = .boldSystemFont(ofSize: 13)
        titleLabel.lineBreakMode = .byTruncatingTail
        addSubview(titleLabel)
        self.message.string = message
        self.message.font = .systemFont(ofSize: 12)
        self.message.textColor = .labelColor
        self.message.isEditable = false
        self.message.isSelectable = false
        self.message.drawsBackground = false
        self.message.textContainerInset = .zero
        self.message.textContainer?.lineFragmentPadding = 0
        messageScroll.documentView = self.message
        messageScroll.drawsBackground = false
        messageScroll.hasVerticalScroller = true
        messageScroll.autohidesScrollers = true
        addSubview(messageScroll)
        if let input = self.field {
            input.delegate = self
            input.target = self
            input.action = #selector(pressDefault)
            addSubview(input)
        }
        note.font = .systemFont(ofSize: 11)
        note.textColor = .systemRed
        note.lineBreakMode = .byTruncatingTail
        addSubview(note)
        for (index, label) in buttons.enumerated() {
            let button = NSButton(title: label, target: self, action: #selector(press(_:)))
            button.bezelStyle = .rounded
            button.tag = index
            if index == 0 { button.keyEquivalent = "\r" }
            addSubview(button)
            self.buttons.append(button)
        }
    }

    required init?(coder: NSCoder) { nil }

    /// Centered near the top of the page, as tall as its text needs.
    func place() {
        guard let root = superview else { return }
        let width = min(460, root.bounds.width - 24)
        let fieldHeight: CGFloat = field == nil ? 0 : 34
        // The title, the field and the buttons always fit; the message gets
        // what's left of the pane, and scrolls past that.
        let fixed: CGFloat = 32 + fieldHeight + 64 + (message.string.isEmpty ? 0 : 6)
        let room = max(36, root.bounds.height - 24 - fixed)
        messageHeight = message.string.isEmpty ? 0 : min(naturalHeight(width: width - 32), room)
        let height: CGFloat = fixed + messageHeight
        frame = NSRect(x: (root.bounds.width - width) / 2, y: max(12, root.bounds.height - height - 64),
                       width: width, height: height)
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let width = bounds.width
        var y: CGFloat = 14
        titleLabel.frame = NSRect(x: 16, y: y, width: width - 32, height: 18)
        y += 18
        if !message.string.isEmpty {
            messageScroll.frame = NSRect(x: 16, y: y + 6, width: width - 32, height: messageHeight)
            let natural = naturalHeight(width: width - 32)
            message.frame = NSRect(x: 0, y: 0, width: messageScroll.contentSize.width, height: natural)
            y += 6 + messageHeight
        }
        if let field {
            field.frame = NSRect(x: 16, y: y + 10, width: width - 32, height: 24)
            y += 34
        }
        note.frame = NSRect(x: 16, y: y + 4, width: width - 32, height: 16)
        var x = width - 16
        for button in buttons {
            let buttonWidth = max(84, ceil(button.fittingSize.width) + 12)
            x -= buttonWidth
            button.frame = NSRect(x: x, y: bounds.height - 12 - 30, width: buttonWidth, height: 30)
            x -= 8
        }
    }

    /// How tall the message is laid out `width` wide.
    func naturalHeight(width: CGFloat) -> CGFloat {
        guard let container = message.textContainer, let layout = message.layoutManager else { return 0 }
        container.containerSize = NSSize(width: width, height: .greatestFiniteMagnitude)
        layout.ensureLayout(for: container)
        return ceil(layout.usedRect(for: container).height)
    }

    @objc func pressDefault() { press(buttons.first) }

    @objc func press(_ sender: NSButton?) {
        let index = sender?.tag ?? 0
        let text = field?.stringValue ?? ""
        if index == 0, let validate, let problem = validate(text) {
            note.stringValue = problem
            return
        }
        finish(index)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        guard selector == #selector(NSResponder.cancelOperation(_:)) else { return false }
        finish(nil)
        return true
    }

    override func keyDown(with event: NSEvent) {
        switch event.keyCode {
        case 36, 76: pressDefault()
        case 53: finish(nil)
        default: super.keyDown(with: event)
        }
    }

    func finish(_ index: Int?) {
        let window = self.window
        let text = field?.stringValue ?? ""
        removeFromSuperview()
        done?(index, text)
        done = nil
        if let web = window?.contentView?.pageView,
           window?.firstResponder == nil || window?.firstResponder === window {
            window?.makeFirstResponder(web)
        }
    }

    /// Asks for the paths of files to upload, checking each exists.
    static func upload(in root: NSView, multiple: Bool, directories: Bool, done: @escaping ([URL]?) -> Void) {
        func urls(_ text: String) -> Result<[URL], DialogProblem> {
            // A path that exists as typed is one path, commas and all.
            let whole = (text.trimmingCharacters(in: .whitespaces) as NSString).expandingTildeInPath
            let parts = multiple && !FileManager.default.fileExists(atPath: whole)
                ? text.split(separator: ",").map(String.init) : [text]
            var found: [URL] = []
            for part in parts {
                let path = (part.trimmingCharacters(in: .whitespaces) as NSString).expandingTildeInPath
                guard !path.isEmpty else { continue }
                var folder: ObjCBool = false
                guard FileManager.default.fileExists(atPath: path, isDirectory: &folder) else {
                    return .failure(DialogProblem("\(path) doesn't exist. Check the path and press Enter again."))
                }
                if folder.boolValue && !directories {
                    return .failure(DialogProblem("\(path) is a folder, and this page takes files. Name a file in it."))
                }
                found.append(URL(fileURLWithPath: path))
            }
            return found.isEmpty ? .failure(DialogProblem("Type the path of a file, or press Esc to cancel.")) : .success(found)
        }
        show(in: root, title: multiple ? "Upload files" : "Upload a file",
             message: multiple ? "Paths on this Mac, separated by commas." : "A path on this Mac.",
             field: Field(value: "~/", placeholder: "~/Downloads/file.pdf"), buttons: ["Upload", "Cancel"],
             validate: { text in
                 if case .failure(let problem) = urls(text) { return problem.text }
                 return nil
             }) { index, text in
            guard index == 0, case .success(let found) = urls(text) else { return done(nil) }
            done(found)
        }
    }
}

/// Why a dialog's answer can't be used yet, shown under its field.
struct DialogProblem: Error {
    let text: String
    init(_ text: String) { self.text = text }
}
