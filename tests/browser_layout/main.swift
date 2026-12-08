// On macOS: xcrun swiftc src/browser.swift src/rex-layout.swift src/browser/surface.swift src/pane-output.swift tests/browser_layout/main.swift -o /tmp/leaf-layout
import AppKit

typealias Object = [String: Any]

// Run this test executable as a stand-in for Rex so we can observe what actually gets sent.
let args = CommandLine.arguments
if args.contains("--context-menu") { try checkContextMenu() }

if args.dropFirst().starts(with: ["api", "call"]) {
    if args.count == 5, args[3] == "session.resize_layer",
       let log = ProcessInfo.processInfo.environment["LEAF_TEST_RESIZE_LOG"] {
        let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: log))
        try handle.seekToEnd()
        try handle.write(contentsOf: Data((args[4] + "\n").utf8))
        try handle.close()
    }
    exit(0)
}

func checkContextMenu() throws -> Never {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
    let page = directory.appendingPathComponent("page.html")
    let destination = directory.appendingPathComponent("picked.html")
    try "<a href='picked.html' style='position:absolute;inset:0'>Open me</a>".write(to: page, atomically: true, encoding: .utf8)
    try "<title>Picked</title>".write(to: destination, atomically: true, encoding: .utf8)

    func finish(_ error: String? = nil) -> Never {
        try? FileManager.default.removeItem(at: directory)
        if let error { FileHandle.standardError.write(Data("Context menu: \(error)\n".utf8)) }
        exit(error == nil ? 0 : 1)
    }
    func waitFor(_ description: String, until check: @escaping () -> Bool, then next: @escaping () -> Void) {
        let deadline = Date().addingTimeInterval(5)
        func poll() {
            if check() { next() }
            else if Date() >= deadline { finish("timed out waiting for \(description)") }
            else { DispatchQueue.main.asyncAfter(deadline: .now() + 0.02, execute: poll) }
        }
        poll()
    }

    let app = NSApplication.shared
    app.setActivationPolicy(.prohibited)
    let surface = Surface(output: LeafOutput())
    let web = surface.browser.web
    let root = surface.browser.root
    let observer = NotificationCenter.default.addObserver(
        forName: NSMenu.didBeginTrackingNotification, object: nil, queue: nil
    ) { _ in finish("a native menu began tracking") }
    func click(_ button: String, at point: NSPoint) {
        for action in ["down", "up"] {
            surface.handle(["op": "mouse", "button": button, "action": action,
                            "x": point.x * surface.scale, "y": (surface.window.frame.height - point.y) * surface.scale])
        }
    }
    DispatchQueue.main.async {
        surface.window.orderFrontRegardless()
        surface.window.makeFirstResponder(web)
        surface.browser.load(page)
        waitFor("the fixture to load", until: { web.url == page && !web.isLoading }) {
            click("right", at: NSPoint(x: web.frame.midX, y: web.frame.midY))
            waitFor("the in-pane menu", until: { root.subviews.last is Chooser }) {
                guard let chooser = root.subviews.last as? Chooser,
                      let index = chooser.options.firstIndex(where: { $0.label == "Open Link" }) else {
                    finish("the link action is missing")
                }
                let row = chooser.list.arrangedSubviews[index]
                let point = NSPoint(x: chooser.bounds.width - 28, y: row.bounds.midY)
                click("left", at: row.convert(point, to: nil))
                waitFor("Open Link to navigate", until: { web.url == destination }) {
                    guard !(root.subviews.last is Chooser) else { finish("the menu stayed open after selection") }
                    finish()
                }
            }
        }
    }
    withExtendedLifetime(observer) { app.run() }
    finish("the app stopped before the test finished")
}

var failures = [String]()
func checkResize(_ condition: Bool, _ message: String) {
    if !condition { failures.append(message) }
}
// Read the tab bar's configured edge rather than always reserving its row above the panes.
for compact in [false, true] {
    let edge: CGFloat = compact ? 0 : 8
    let toolbar: CGFloat = compact ? 41 : 46
    let preferences: Object = ["paneDensity": compact ? "compact" : "comfortable",
                               "tabStyle": "horizontal", "toolbarBehavior": "alwaysShow"]
    func configured(_ overrides: Object = [:], fullScreen: Bool = false) -> Chrome {
        let values = preferences.merging(overrides) { _, new in new }
        return Chrome.current(fullScreen: fullScreen, setting: { values[$0] })
    }
    let top = configured(["tabBarEdge": "top"])
    let bottom = configured(["tabBarEdge": "bottom"])
    precondition(configured() == top)
    precondition(top.top == toolbar && top.bottom == edge && top.floatTop == toolbar)
    precondition(bottom.top == edge && bottom.bottom == toolbar && bottom.floatTop == edge + 34,
                 "windowed bottom tabs leave a title strip above the floating canvas")
    let fullscreenBottom = configured(["tabBarEdge": "bottom"], fullScreen: true)
    precondition(fullscreenBottom.top == edge && fullscreenBottom.floatTop == edge && fullscreenBottom.bottom == toolbar)
    let window = CGRect(x: 100, y: 50, width: 1000, height: 700)
    for floating in [false, true] {
        let pane = Placement(rect: CGRect(x: 0, y: 0, width: 1, height: 1), focused: true,
                             floating: floating, gapOffset: .zero, layerBounds: nil)
        let a = top.body(pane, in: window)!, b = bottom.body(pane, in: window)!
        let title: CGFloat = floating ? 34 : 0
        precondition(a.width == b.width && a.height - b.height == title)
        precondition(a.minY - b.minY == toolbar - edge - title)
        precondition(b.maxY == window.maxY - toolbar - (floating || !compact ? 1 : 0))
    }
    let partial = CGRect(x: 0.125, y: 0.25, width: 0.5, height: 0.5)
    let outer = bottom.floatingFrame(partial, in: window)
    let canvasHeight = window.height - edge - 34 - toolbar
    precondition(outer.minY == window.minY + edge + 34 + partial.minY * canvasHeight)
    precondition(outer.height == partial.height * canvasHeight)
    let hidden = configured(["tabBarEdge": "bottom", "toolbarBehavior": "autoHide"])
    precondition(hidden.top == edge && hidden.bottom == edge && hidden.floatTop == edge)
    for side in ["left", "right"] {
        let values: Object = ["tabStyle": "vertical", "sidebarPosition": side, "sidebarWidth": 230]
        let sidebarTop = configured(values.merging(["tabBarEdge": "top"]) { _, new in new })
        let sidebarBottom = configured(values.merging(["tabBarEdge": "bottom"]) { _, new in new })
        precondition(sidebarTop == sidebarBottom)
        precondition(sidebarTop.top == edge && sidebarTop.bottom == edge)
        precondition(sidebarTop.floatTop == edge + (side == "right" ? 34 : 0))
        precondition(side == "left" ? sidebarTop.left == 230 : sidebarTop.right == 230)
        for fullscreen in [false, true] {
            let sidebar = configured(values, fullScreen: fullscreen)
            precondition(sidebar.left == sidebarTop.left && sidebar.right == sidebarTop.right)
            precondition(sidebar.floatTop == (fullscreen ? edge : sidebarTop.floatTop))
            let collapsed = configured(values.merging(["sidebarCollapsed": true]) { _, new in new }, fullScreen: fullscreen)
            precondition(collapsed.left == edge && collapsed.right == edge && collapsed.floatTop == edge + (fullscreen ? 0 : 34))
        }
    }
}

// Visible browser frames recorded for the same Rex float in both window modes.
let partialFloat = Placement(rect: CGRect(x: 0.1, y: 0.2, width: 0.5, height: 0.6), focused: true,
                             floating: true, gapOffset: .zero, layerBounds: nil)
let windowedHost = CGRect(x: 122, y: 87, width: 1512, height: 938)
let fullscreenHost = CGRect(x: 0, y: 33, width: 1728, height: 1084)
let frameCases: [(Object, CGRect, CGRect)] = [
    (["tabStyle": "vertical", "sidebarPosition": "right"], CGRect(x: 258, y: 343, width: 635, height: 495), CGRect(x: 158, y: 291, width: 743, height: 603)),
    (["tabStyle": "vertical", "sidebarPosition": "left"], CGRect(x: 480, y: 315, width: 635, height: 517), CGRect(x: 380, y: 291, width: 743, height: 603)),
    (["tabStyle": "horizontal", "tabBarEdge": "top"], CGRect(x: 281, y: 346, width: 746, height: 493), CGRect(x: 180, y: 321, width: 854, height: 581)),
    // Rex's windowed card spans y=299..<809: the header takes 36pt and the bottom border 1pt.
    (["tabStyle": "horizontal", "tabBarEdge": "bottom"], CGRect(x: 281, y: 335, width: 746, height: 473), CGRect(x: 180, y: 283, width: 854, height: 581)),
]
for (settings, windowed, fullscreen) in frameCases {
    let values = settings.merging(["sidebarWidth": 230]) { first, _ in first }
    for (mode, host, expected) in [(false, windowedHost, windowed), (true, fullscreenHost, fullscreen)] {
        let chrome = Chrome.current(fullScreen: mode) { values[$0] }
        precondition(chrome.body(partialFloat, in: host) == expected, "incorrect floating frame for \(settings), fullscreen=\(mode)")
    }
}

let full = [0.0, 0, 1, 1]
let card = [0.125, 0.25, 0.5, 0.5]
func layer(_ kind: String, _ rect: [Double], _ id: String) -> Object {
    ["kind": kind, "layer_id": "layer-\(id)", "bounds": rect, "layout": ["rect": rect, "block_id": id] as Object]
}
func view(_ layers: [Object], zoom: String = "", active: String = "w") -> Object {
    ["active_window_id": active, "windows": [["window_id": "w", "layers": layers,
        "zoomed_block_id": zoom, "focused_block_id": "web"] as Object]]
}
let chrome = Chrome(top: 8, left: 8, right: 323, bottom: 8, gap: 8, header: 36, radius: 10, floatTop: 42)
let host = CGRect(x: 100, y: 50, width: 1931, height: 1050)
func frame(_ snapshot: Object, _ id: String = "web") -> CGRect? {
    SessionView.placement(snapshot, block: id).flatMap { chrome.body($0, in: host) }
}
let tile = layer("tiled", full, "base")
var floating = layer("floating", card, "web")
// Float frame: (308, 342) to (1108, 842). Paint to the 1pt border, but yield input in the outer 8pt.
let whole = frame(view([tile, floating]))!
let placed = SessionView.placement(view([tile, floating]), block: "web")!
precondition(whole == CGRect(x: 309, y: 378, width: 798, height: 463))
for point in [CGPoint(x: 312, y: 590), CGPoint(x: 1104, y: 590), CGPoint(x: 700, y: 838), CGPoint(x: 1104, y: 838)] {
    precondition(whole.contains(point) && chrome.resizeGrip(at: point, placement: placed, in: host) != nil)
}
precondition(chrome.resizeGrip(at: CGPoint(x: 1098, y: 830), placement: placed, in: host) == nil)
let corner = chrome.resizeGrip(at: CGPoint(x: 1104, y: 838), placement: placed, in: host)!
precondition(corner.resized(dx: 200, dy: 125) == CGRect(x: 0.125, y: 0.25, width: 0.625, height: 0.625))
precondition(corner.resized(dx: 4000, dy: 4000) == CGRect(x: 0.125, y: 0.25, width: 0.875, height: 0.75))
precondition(frame(view([tile, floating]), "base") == nil)

// A narrow float still uses the same visible border and minimum size.
func smallFloat(_ w: Double, _ h: Double) -> CGRect? {
    frame(view([tile, layer("floating", [0.125, 0.25, w / 1600, h / 1000], "web")]))
}
precondition(smallFloat(96, 104)?.size == CGSize(width: 94, height: 67))
precondition(smallFloat(83, 98) != nil)  // original body 81 × 61
precondition(smallFloat(82, 104) == nil) // original width exactly 80
precondition(smallFloat(96, 97) == nil)  // original height exactly 60

floating["layout"] = ["rect": card, "split": ["direction": "horizontal",
    "before": ["block_id": "left", "rect": [0.125, 0.25, 0.25, 0.5]] as Object,
    "after": ["block_id": "web", "rect": [0.375, 0.25, 0.25, 0.5]] as Object] as Object] as Object
// Both children keep the same outer frame, not a second grip at their shared divider.
precondition(frame(view([tile, floating]), "left") == CGRect(x: 309, y: 378, width: 394, height: 463))
let right = CGRect(x: 713, y: 378, width: 394, height: 463)
precondition(frame(view([tile, floating])) == right)
let splitChild = SessionView.placement(view([tile, floating]), block: "web")!
precondition(chrome.resizeGrip(at: CGPoint(x: right.minX + 2, y: right.midY), placement: splitChild, in: host) == nil)
precondition(frame(view([tile, floating, layer("floating", [0.625, 0.25, 0.25, 0.5], "edge")])) == right)
let cover = layer("floating", [0.5, 0.25, 0.25, 0.5], "upper")
precondition(frame(view([tile, floating, cover])) == nil)
precondition(frame(view([tile, cover, floating])) == right)
precondition(frame(view([tile, floating], zoom: "web")) == CGRect(x: 109, y: 94, width: 1598, height: 997))
precondition(frame(view([tile, floating], zoom: "base")) == nil)
let otherTab = view([tile, floating], active: "other")
precondition(frame(otherTab) == nil && SessionView.contains(otherTab, block: "web"))
floating["state"] = "minimized"
let minimized = view([tile, floating])
precondition(frame(minimized) == nil && SessionView.contains(minimized, block: "web"))
precondition(frame(minimized, "base") == frame(view([tile]), "base"))

// The float's lower edge and tiled split share a fraction, but not a screen coordinate.
var splitTile = tile
splitTile["layout"] = ["rect": full, "split": ["direction": "vertical",
    "before": ["block_id": "top", "rect": [0, 0, 1, 0.5]] as Object,
    "after": ["block_id": "web", "rect": [0, 0.5, 1, 0.5]] as Object] as Object] as Object
var noHeaders = chrome
noHeaders.header = 0
let shortHost = CGRect(x: 0, y: 0, width: 1048, height: 616)
let lower = SessionView.placement(view([splitTile]), block: "web")!
precondition(noHeaders.body(lower, in: shortHost)?.minY == 313)
let upper = layer("floating", [0, 0, 1, 0.5], "upper")
let covered = SessionView.placement(view([splitTile, upper]), block: "web")!
precondition(noHeaders.body(covered, in: shortHost) == nil)

// Shrink a two-direction split from either corner. Only the grabbed child's body must stay visible.
func splitCorner(_ r: CGRect, first: Bool) -> Object {
    func rect(_ r: CGRect) -> [Double] { [Double(r.minX), Double(r.minY), Double(r.width), Double(r.height)] }
    func leaf(_ r: CGRect, _ id: String) -> Object { ["rect": rect(r), "block_id": id] }
    let (column, other) = r.divided(atDistance: r.width / 2, from: first ? .minXEdge : .maxXEdge)
    let (target, sibling) = column.divided(atDistance: column.height / 4, from: first ? .minYEdge : .maxYEdge)
    let row: Object = ["rect": rect(column), "split": ["direction": "vertical",
        "before": first ? leaf(target, "web") : leaf(sibling, "other-row"),
        "after": first ? leaf(sibling, "other-row") : leaf(target, "web")] as Object]
    var result = layer("floating", rect(r), "web")
    result["layout"] = ["rect": rect(r), "split": ["direction": "horizontal",
        "before": first ? row : leaf(other, "other-col"), "after": first ? leaf(other, "other-col") : row] as Object] as Object
    return view([tile, result])
}
for first in [true, false] {
    let child = SessionView.placement(splitCorner(placed.rect, first: first), block: "web")!
    let outer = chrome.floatingFrame(placed.rect, in: host)
    let point = first ? CGPoint(x: outer.minX + 2, y: outer.minY + 2) : CGPoint(x: outer.maxX - 2, y: outer.maxY - 2)
    let grip = chrome.resizeGrip(at: point, placement: child, in: host)!
    let delta: CGFloat = first ? 900 : -900
    let clamped = grip.resized(dx: delta, dy: delta)
    precondition(clamped.width < placed.rect.width && clamped.height < placed.rect.height)
    precondition(frame(splitCorner(clamped, first: first)) != nil, "a valid drag hid its own split child")
}

// On a canvas starting at -650, the clamped child's two edges can straddle half-point ties.
let offsetHost = CGRect(x: -658, y: 0, width: 1331, height: 1050)
let offsetLayer = CGRect(x: 0.5625, y: 0.25, width: 0.25, height: 0.5)
let offsetChild = SessionView.placement(splitCorner(offsetLayer, first: false), block: "web")!
precondition(chrome.body(offsetChild, in: offsetHost) != nil)
let offsetGrip = chrome.resizeGrip(at: CGPoint(x: 160, y: 750), placement: offsetChild, in: offsetHost)!
let offsetClamped = offsetGrip.resized(dx: -1000, dy: 0)
let roundedChild = SessionView.placement(splitCorner(offsetClamped, first: false), block: "web")!
precondition(offsetClamped.width < offsetLayer.width && chrome.body(roundedChild, in: offsetHost) != nil,
             "rounding the clamped edges hid the split child")

// Keep the first request in flight on the main queue until the desired sequence of input events is complete.
enum DragSequence: CaseIterable { case switchAfterRelease, cancelSecond, finishSecond, continueSecond, differentLayer }
func checkResizeDelivery(_ sequence: DragSequence) throws {
    let log = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try Data().write(to: log)
    defer { try? FileManager.default.removeItem(at: log) }
    setenv("LEAF_REX", URL(fileURLWithPath: args[0]).standardizedFileURL.path, 1)
    setenv("LEAF_TEST_RESIZE_LOG", log.path, 1)
    _ = NSApplication.shared
    let browser = Browser(host: .rex(session: "fixture", block: "web"))
    browser.placement = placed
    browser.shown = true
    func mouse(_ type: NSEvent.EventType, _ x: CGFloat) -> NSEvent {
        NSEvent.mouseEvent(with: type, location: CGPoint(x: x, y: 20), modifierFlags: [], timestamp: 0,
                           windowNumber: browser.window.windowNumber, context: nil, eventNumber: 1,
                           clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1)!
    }
    let down = mouse(.leftMouseDown, 20)
    browser.resizeStart = (corner, browser.window.convertPoint(toScreen: down.locationInWindow), down)
    precondition(browser.handleEdgeEvent(mouse(.leftMouseDragged, 40)))
    precondition(browser.handleEdgeEvent(mouse(.leftMouseUp, 90)))
    let final = corner.resized(dx: 70, dy: 0)
    browser.apply(view([tile, layer("floating", [0.125, 0.25, 0.5125, 0.5], "web")]))
    precondition(browser.shown, "an older layout hid the pane before mouse-up was delivered")
    func drain() {
        let deadline = Date().addingTimeInterval(5)
        while browser.resizeInFlight != nil && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        precondition(browser.resizeInFlight == nil)
    }
    var expected = [(corner.id, corner.resized(dx: 20, dy: 0)), (corner.id, final)]
    if sequence != .switchAfterRelease {
        let grip = sequence == .differentLayer ? ResizeGrip(id: "new-layer", bounds: final, canvas: corner.canvas,
                       minimum: corner.minimum, horizontal: corner.horizontal, vertical: corner.vertical) : corner
        browser.resizeStart = (grip, browser.window.convertPoint(toScreen: down.locationInWindow), down)
        precondition(browser.handleEdgeEvent(mouse(.leftMouseDragged, 60)))
        if sequence == .continueSecond {
            drain()
            expected.append((grip.id, grip.resized(dx: 40, dy: 0)))
        }
        if sequence != .cancelSecond {
            precondition(browser.handleEdgeEvent(mouse(.leftMouseUp, 120)))
            if sequence == .finishSecond { expected.removeLast() } // newest completed size for this layer wins
            expected.append((grip.id, grip.resized(dx: 100, dy: 0)))
        }
    }
    browser.shownSession = "another-session"
    browser.follow()
    precondition(!browser.shown)
    drain()
    let requests = try String(contentsOf: log, encoding: .utf8).split(separator: "\n").map {
        try JSONSerialization.jsonObject(with: Data($0.utf8)) as! Object
    }
    checkResize(requests.count == expected.count && zip(requests, expected).allSatisfy { request, target in
        request["session_id"] as? String == "fixture" && request["layer_id"] as? String == target.0 &&
            SessionView.rect(request["bounds"]) == target.1
    }, "incorrect resize delivery for \(sequence)")
}
for sequence in DragSequence.allCases { try checkResizeDelivery(sequence) }

// The same snapshots reach both helpers, including after the sender's async resize has completed.
let initialLayout = splitCorner(placed.rect, first: true)
let resizedBounds = corner.resized(dx: 200, dy: 125)
let resizedLayout = splitCorner(resizedBounds, first: true)
for block in ["web", "other-col"] {
    let browser = Browser(host: .rex(session: "fixture", block: block))
    browser.wasFocusedInRex = block == "web"
    browser.placement = SessionView.placement(initialLayout, block: block)
    browser.shown = true
    browser.apply(resizedLayout)
    checkResize(browser.shown && browser.settleUntil < Date(), "layer resize hid \(block)")
    // A different split within the same outer bounds is still a layout transition.
    browser.apply(splitCorner(resizedBounds, first: false))
    precondition(!browser.shown && browser.settleUntil > Date())
    // Coalesced snapshots may change both the layer bounds and the split at once.
    browser.shown = true
    browser.settleUntil = .distantPast
    browser.apply(initialLayout)
    precondition(!browser.shown && browser.settleUntil > Date())
    // Dragging the float moves the layer without resizing it; the page follows it live.
    browser.shown = true
    browser.settleUntil = .distantPast
    browser.placement = SessionView.placement(initialLayout, block: block)
    browser.apply(splitCorner(placed.rect.offsetBy(dx: 0.1, dy: -0.05), first: true))
    checkResize(browser.shown && browser.settleUntil < Date(), "layer move hid \(block)")
}

// Dragging a float by its header moves the page with the pointer, but not from the resize edge.
let dragBody = NSRect(x: 300, y: 200, width: 800, height: 460)
let dragRect = CGRect(x: 0.1, y: 0.2, width: 0.5, height: 0.5)
let drag = FloatDrag.start(at: NSPoint(x: 600, y: 680), frame: dragBody, header: 36, rect: dragRect)
precondition(drag?.frame(at: NSPoint(x: 650.4, y: 600)) == NSRect(x: 350, y: 120, width: 800, height: 460))
precondition(FloatDrag.start(at: NSPoint(x: 600, y: 695), frame: dragBody, header: 36, rect: dragRect) == nil)
precondition(FloatDrag.start(at: NSPoint(x: 302, y: 680), frame: dragBody, header: 36, rect: dragRect) == nil)
precondition(FloatDrag.start(at: NSPoint(x: 600, y: 400), frame: dragBody, header: 36, rect: dragRect) == nil)
precondition(FloatDrag.start(at: NSPoint(x: 600, y: 202), frame: dragBody, header: 0, rect: dragRect) == nil)

// The drag handler moves the page, keeps it above Rex's window, and places it at the release point.
// A window of this process stands in for Rex's.
let rexStandIn = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 200, height: 200), styleMask: [], backing: .buffered, defer: false)
rexStandIn.orderFront(nil)
let dragged = Browser(host: .rex(session: "fixture", block: "web"))
dragged.placement = placed
dragged.shown = true
dragged.rex = RexWindow(number: CGWindowID(rexStandIn.windowNumber), pid: getpid(), bounds: .zero)
dragged.window.setFrame(dragBody, display: false)
dragged.lastFrame = dragBody
dragged.floatDrag = drag
dragged.followFloatDrag(to: NSPoint(x: 650, y: 600), released: false)
precondition(dragged.window.frame == NSRect(x: 350, y: 120, width: 800, height: 460))
let orderDeadline = Date().addingTimeInterval(2) // the window server applies ordering asynchronously
while !dragged.directlyAbove(CGWindowID(rexStandIn.windowNumber)) && Date() < orderDeadline {
    RunLoop.main.run(until: Date().addingTimeInterval(0.01))
}
precondition(dragged.directlyAbove(CGWindowID(rexStandIn.windowNumber)), "the dragged page fell behind Rex")
dragged.followFloatDrag(to: NSPoint(x: 700, y: 650), released: true)
precondition(dragged.window.frame == NSRect(x: 400, y: 170, width: 800, height: 460) && dragged.floatDrag?.released != nil,
             "the release point wasn't applied before the drag ended")
dragged.followFloatDrag(to: NSPoint(x: 900, y: 900), released: false)
precondition(dragged.lastFrame.origin == NSPoint(x: 400, y: 170)) // ignores events after the release
dragged.window.orderOut(nil)

// Mission Control can hide the window while Leaf still expects it to be shown.
// Re-present the existing view, even when the browser block isn't focused.
let recovered = Browser(host: .rex(session: "fixture", block: "web"))
let existingWebView = recovered.web
let hostWindow = RexWindow(number: CGWindowID(rexStandIn.windowNumber), pid: getpid(), bounds: dragBody)
recovered.rex = hostWindow
recovered.window.setFrame(dragBody, display: false)
recovered.window.level = .floating
recovered.window.orderFrontRegardless()
recovered.shown = true
recovered.window.orderOut(nil)
recovered.syncPresentation(above: hostWindow, body: dragBody)
precondition(recovered.window.isVisible && recovered.web === existingWebView,
             "Leaf must restore the transient window without recreating the browser")
precondition(!recovered.window.isKeyWindow, "recovering a window must not move focus")
recovered.window.orderOut(nil)
rexStandIn.orderOut(nil)

if !failures.isEmpty {
    FileHandle.standardError.write(Data((failures.joined(separator: "\n") + "\n").utf8))
    exit(1)
}

// A different session in Rex's sidebar doesn't change this session's focused block.
let selected = #"{"sessionID":"fixture"}"#
precondition(Chrome.sessionID(from: Data(selected.utf8)) == "fixture")
precondition(Chrome.sessionID(from: selected) == "fixture")
for invalid: Any? in [nil, "broken JSON", "{}", #"{"sessionID":""}"#, Data([0xff])] {
    precondition(Chrome.sessionID(from: invalid) == nil)
}
let sidebar = Browser(host: .rex(session: "fixture", block: "web"))
let page = sidebar.web
sidebar.shown = true
sidebar.focusWhenShown = true
sidebar.placement = placed
sidebar.shownSession = "other"
sidebar.follow()
sidebar.takeFocus()
precondition(!sidebar.shown && !sidebar.focusWhenShown && sidebar.placement?.focused == true)
sidebar.shownSession = "fixture"
precondition(sidebar.sessionIsShown && sidebar.web === page)
sidebar.shownSession = nil
precondition(sidebar.sessionIsShown) // unreadable preference: use session.view

sidebar.chrome = chrome
sidebar.lastFrame = CGRect(x: 100, y: 100, width: 400, height: 200) // AppKit origin
sidebar.lastExternalClick = (CGPoint(x: 300, y: 318), 10) // this pane's 36pt header
precondition(!sidebar.clickedOutsidePane(at: 10.25))
sidebar.lastExternalClick = (CGPoint(x: 300, y: 180), 10) // body
precondition(!sidebar.clickedOutsidePane(at: 10.25))
sidebar.lastExternalClick = (CGPoint(x: 50, y: 200), 10) // sidebar or sibling pane
precondition(sidebar.clickedOutsidePane(at: 10.25) && !sidebar.clickedOutsidePane(at: 10.76))

// Exercise activation reclaim during the settle interval without taking focus from the real Rex app.
if let front = NSWorkspace.shared.frontmostApplication {
    sidebar.rex = RexWindow(number: 0, pid: front.processIdentifier, bounds: .zero)
    sidebar.settleUntil = Date().addingTimeInterval(1)
    sidebar.lastExternalClick = (CGPoint(x: 50, y: 200), ProcessInfo.processInfo.systemUptime)
    sidebar.shown = true
    sidebar.reclaimFocusAfterActivation()
    precondition(!sidebar.window.isKeyWindow && sidebar.focusRequestedByActivation == nil && !sidebar.focusWhenShown)
    sidebar.shown = false // lastFrame may not yet include the new header: decide only once shown.
    sidebar.lastExternalClick = (CGPoint(x: 50, y: 200), 10)
    sidebar.reclaimFocusAfterActivation(at: 10.25)
    precondition(sidebar.focusRequestedByActivation == 10.25 && !sidebar.focusWhenShown)
    precondition(sidebar.clickedOutsidePane(at: sidebar.focusRequestedByActivation!))
    sidebar.shownSession = "other"
    sidebar.reclaimFocusAfterActivation()
    precondition(sidebar.focusRequestedByActivation == nil && !sidebar.focusWhenShown)
}

// Rex raises its normal window before delivering the next activation notification.
let pane = Browser(host: .rex(session: "fixture", block: "web"))
pane.applicationActivated(Notification(name: NSWorkspace.didActivateApplicationNotification,
    userInfo: [NSWorkspace.applicationUserInfoKey: NSRunningApplication.current]))
precondition(pane.window.level == .floating, "Leaf is still at normal level before Rex activation")

let executable = Bundle.main.executableURL!
let lookalike = URL(fileURLWithPath: "/another-app/" + executable.lastPathComponent)
let rexWindow = RexWindow(number: CGWindowID.max, pid: -10, bounds: host)
pane.rex = rexWindow
pane.chrome = chrome
let webLayout = view([layer("tiled", full, "web")])
let terminalLayout = webLayout.merging(["windows": [["window_id": "w", "focused_block_id": "terminal",
    "layers": [layer("tiled", full, "web")]]]]) { _, new in new }
pane.placement = SessionView.placement(webLayout, block: "web")
func activated(_ pid: pid_t, _ exe: URL?, _ level: NSWindow.Level, body: CGRect? = nil, above: [Object] = []) {
    pane.updateLevel(for: pid, executable: exe, body: body, windowsAbove: { _ in above })
    precondition(pane.window.level == level && !pane.window.isKeyWindow)
}
activated(-11, executable, .floating)    // Same executable, different PID.
activated(rexWindow.pid, nil, .floating)
activated(-12, lookalike, .normal)       // Matching basename alone isn't another Leaf pane.
activated(-11, executable, .floating)
activated(-12, nil, .normal)

func window(_ number: CGWindowID, _ owner: pid_t, _ bounds: CGRect, level: NSWindow.Level = .normal) -> Object {
    [kCGWindowNumber as String: number, kCGWindowOwnerPID as String: owner, kCGWindowLayer as String: level.rawValue,
     kCGWindowBounds as String: bounds.dictionaryRepresentation]
}
let body = chrome.body(pane.placement!, in: host)!
let rexEntry = window(rexWindow.number, rexWindow.pid, host)
let thirdWindow = window(45, -12, body)
for level in [NSWindow.Level.normal, .floating] {
    let occluder = window(45, -12, body, level: level)
    activated(-11, executable, .floating, body: body.offsetBy(dx: body.width + 1, dy: 0), above: [occluder])
    activated(-11, executable, .normal, body: body, above: [occluder])
}
// Pop-up menus already sit above the level Leaf can reach.
activated(-11, executable, .floating, body: body, above: [window(45, -12, body, level: .popUpMenu)])
activated(rexWindow.pid, nil, .floating)
precondition(pane.rexOverlay(covering: body, of: rexWindow, windows: [window(43, rexWindow.pid, body), rexEntry]))
let panel = window(44, rexWindow.pid, body, level: .floating)
precondition(pane.rexOverlay(covering: body, of: rexWindow, windows: [panel, rexEntry]))
precondition(!pane.rexOverlay(covering: body, of: rexWindow, windows: [rexEntry, panel]))
precondition(!pane.rexOverlay(covering: body, of: rexWindow, windows: [thirdWindow, rexEntry]))

// A click dismisses the panel while an older session.view request is in flight.
// Wait for the next snapshot, which selects the terminal.
pane.shown = true
pane.wasFocusedInRex = true
pane.refreshing = true
pane.requestFocusAfterRefresh(at: 10.25)
pane.apply(webLayout)
precondition(pane.shown && pane.reclaimAfterRefresh == 10.25 && pane.refreshing && !pane.focusWhenShown)
pane.apply(terminalLayout)
precondition(pane.reclaimAfterRefresh == nil && pane.placement?.focused == false && !pane.focusWhenShown)
