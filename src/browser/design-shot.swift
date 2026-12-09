// `leaf design shot`: renders the design canvas page off screen and saves a
// PNG. The page (src/design/canvas.html, with the design built in) posts
// `{shot: {width, height}}` once fonts and pictures have settled; the view is
// sized to that, drawn, and saved to LEAF_DESIGN_SHOT.
import AppKit
import WebKit

final class DesignShot: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
    let web: WKWebView
    let window: NSWindow
    let output: URL
    var taken = false

    init(page: URL, output: URL, width: CGFloat, height: CGFloat) {
        self.output = output
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        web = WKWebView(frame: NSRect(x: 0, y: 0, width: width, height: height), configuration: configuration)
        window = NSWindow(contentRect: NSRect(x: -20000, y: -20000, width: width, height: height),
                          styleMask: [.borderless], backing: .buffered, defer: false)
        super.init()
        configuration.userContentController.add(self, name: "leafDesign")
        web.navigationDelegate = self
        // An off-screen window counts as hidden, and WebKit stops drawing
        // and animation frames for it. The switch is private API, looked up
        // by name, as `Surface` does.
        let occlusion = NSSelectorFromString("_setWindowOcclusionDetectionEnabled:")
        if web.responds(to: occlusion) { web.perform(occlusion, with: false) }
        window.contentView = web
        window.orderFrontRegardless()
        // Pictures beside the design are read from anywhere on disk. The page
        // never runs a design's scripts.
        web.loadFileURL(page, allowingReadAccessTo: URL(fileURLWithPath: "/"))
    }

    static func run() -> Never {
        let environment = ProcessInfo.processInfo.environment
        guard let out = environment["LEAF_DESIGN_SHOT"], let page = environment["LEAF_BROWSER_URL"],
              let url = URL(string: page) else {
            fail("leaf: the picture helper needs LEAF_DESIGN_SHOT and LEAF_BROWSER_URL.")
        }
        let number = { (name: String, fallback: CGFloat) in
            CGFloat(Double(environment[name] ?? "") ?? Double(fallback))
        }
        let app = NSApplication.shared
        app.setActivationPolicy(.prohibited)
        if let dark = environment["LEAF_DESIGN_DARK"] {
            app.appearance = NSAppearance(named: dark == "1" ? .darkAqua : .aqua)
        }
        let shot = DesignShot(page: url, output: URL(fileURLWithPath: out),
                              width: number("LEAF_DESIGN_WIDTH", 1600), height: number("LEAF_DESIGN_HEIGHT", 1000))
        DispatchQueue.main.asyncAfter(deadline: .now() + 30) {
            fail("leaf: the design didn't finish drawing within 30 seconds, so no picture was saved. A picture or font that never loads can cause this.")
        }
        withExtendedLifetime(shot) { app.run() }
        exit(0)
    }

    static func fail(_ message: String) -> Never {
        FileHandle.standardError.write(Data((message + "\n").utf8))
        exit(1)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        DesignShot.fail("leaf: the canvas page failed to load (\(error.localizedDescription)).")
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        DesignShot.fail("leaf: the canvas page failed to load (\(error.localizedDescription)).")
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let body = message.body as? [String: Any] else { return }
        if let problem = body["problem"] as? String {
            DesignShot.fail("leaf: \(problem)")
        }
        guard !taken, let shot = body["shot"] as? [String: Any] else { return }
        let artboard = shot["artboard"] as? String
        guard let width = (shot["width"] as? NSNumber).map({ CGFloat(truncating: $0) }),
              let height = (shot["height"] as? NSNumber).map({ CGFloat(truncating: $0) }),
              width >= 1, height >= 1 else {
            let name = artboard.map { "artboard \"\($0)\"" } ?? "canvas"
            DesignShot.fail("leaf: the \(name) has nothing to draw: it measures less than 1 pixel on a side. No picture was saved. Give the artboard a `height`, or add content to it.")
        }
        taken = true
        // WebKit can't draw a bigger picture in one piece; a cropped one
        // would pass for the whole artboard.
        let limit: CGFloat = 16000
        if width > limit || height > limit {
            DesignShot.fail("leaf: the artboard is \(Int(width))x\(Int(height)) pixels, and `leaf design shot` saves up to \(Int(limit)) pixels on a side. No picture was saved. Make the artboard smaller, or split it into several.")
        }
        let size = NSSize(width: width, height: height)
        window.setContentSize(size)
        web.frame = NSRect(origin: .zero, size: size)
        // Artboards sized by the viewport move and grow when it does. Once the
        // page has the new size, it puts the camera back on its artboard,
        // measures it again, and gets a turn to draw.
        let settle = """
            const frames = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
            await frames();
            const measured = window.__leafDesignAnchor ? window.__leafDesignAnchor() : null;
            await frames();
            return measured;
            """
        web.callAsyncJavaScript(settle, arguments: [:], in: nil, in: .page) { [weak self] result in
            guard let self else { return }
            var measured: [String: Any]?
            if case .success(let value) = result { measured = value as? [String: Any] }
            let nowWidth = (measured?["width"] as? NSNumber).map { CGFloat(truncating: $0) }
            let nowHeight = (measured?["height"] as? NSNumber).map { CGFloat(truncating: $0) }
            // An artboard's picture is right only if the artboard still
            // measures the size the window took. A canvas shot has no anchor.
            if let artboard, nowWidth == nil || nowHeight == nil {
                DesignShot.fail("leaf: the canvas couldn't measure artboard \"\(artboard)\" again after resizing to it, so the picture could be cut off. No picture was saved. Run `leaf design check` on the file, then try again.")
            }
            if let nowWidth, let nowHeight, nowWidth != width || nowHeight != height {
                DesignShot.fail("leaf: the artboard measured \(Int(width))x\(Int(height)) pixels, then \(Int(nowWidth))x\(Int(nowHeight)) once the window was that size, because part of it is sized by the window (`vh`, `vw` or `%` of the page). No picture was saved. Give the artboard a fixed height, or size its layers without window units.")
            }
            self.snapshot(size)
        }
    }

    func snapshot(_ size: NSSize) {
        let configuration = WKSnapshotConfiguration()
        configuration.rect = NSRect(origin: .zero, size: size)
        configuration.snapshotWidth = NSNumber(value: Double(size.width))
        configuration.afterScreenUpdates = true
        web.takeSnapshot(with: configuration) { [weak self] image, error in
            guard let self else { return }
            guard let image, let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                DesignShot.fail("leaf: WebKit gave no picture (\(error?.localizedDescription ?? "no reason given")).")
            }
            let rep = NSBitmapImageRep(cgImage: cg)
            rep.size = size
            guard let png = rep.representation(using: .png, properties: [:]) else {
                DesignShot.fail("leaf: couldn't encode the picture as PNG.")
            }
            do {
                try png.write(to: self.output)
            } catch {
                DesignShot.fail("leaf: couldn't save \(self.output.path) (\(error.localizedDescription)).")
            }
            print("\(cg.width)x\(cg.height)")
            exit(0)
        }
    }
}
