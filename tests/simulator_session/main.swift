// On macOS: xcrun swiftc src/pane.swift src/rex-layout.swift tests/simulator_session/main.swift -o /tmp/leaf-session && /tmp/leaf-session
import AppKit

final class TestPane: PaneController {
    let hostNumber: CGWindowID = 42
    let hostFrame = CGRect(x: 100, y: 100, width: 420, height: 320)
    var selection: Data?
    var focusRequests = 0
    var presented = false
    override var displaysSession: Bool { Chrome.sessionID(from: selection).map { $0 == session } ?? true }
    override var primaryScreenHeight: CGFloat? { 800 }

    override func windowBounds(of number: CGWindowID) -> CGRect? {
        if number == hostNumber { return hostFrame }
        return presented && number == CGWindowID(exactly: window.windowNumber) ? window.frame : nil
    }

    override func showWindow(above number: CGWindowID) {
        precondition(number == hostNumber)
        presented = true
    }

    override func hideWindow() { presented = false }

    override func takeFocus() {
        focusRequests += 1
        super.takeFocus()
    }
}

func selection(_ id: String) throws -> Data {
    try JSONSerialization.data(withJSONObject: ["sessionID": id])
}

let _ = NSApplication.shared
let pane = TestPane(session: "session:one", block: "block:one")
let chrome = Chrome(top: 0, left: 0, right: 0, bottom: 0, gap: 8, header: 36, radius: 10, floatTop: 0)
pane.chrome = chrome
pane.placement = Placement(rect: CGRect(x: 0, y: 0, width: 1, height: 1), focused: true, floating: false, gapOffset: .zero, layerBounds: nil)
pane.rex = RexWindow(number: pane.hostNumber, pid: -1, bounds: pane.hostFrame)
func followSelection() { for _ in 0..<12 { pane.follow() } }

pane.selection = try selection("session:one")
followSelection()
precondition(pane.shown && pane.presented, "The overlay is presented in its selected session")
let hostApp = NSRunningApplication.current
pane.rex = RexWindow(number: pane.hostNumber, pid: hostApp.processIdentifier, bounds: pane.hostFrame)
let requestsBeforeActivation = pane.focusRequests
pane.refreshing = true
pane.applicationActivated(Notification(name: NSWorkspace.didActivateApplicationNotification,
                                       userInfo: [NSWorkspace.applicationUserInfoKey: hostApp]))
precondition(pane.focusRequests == requestsBeforeActivation, "Rex activation must keep the keyboard in Rex")
pane.refreshing = false
pane.refreshAgain = false
pane.rex = RexWindow(number: pane.hostNumber, pid: -1, bounds: pane.hostFrame)
pane.selection = try selection("session:two")
followSelection()
precondition(!pane.shown && !pane.presented, "Leaving the session hides the overlay")
pane.takeFocus()
precondition(!pane.focusWhenShown)
pane.selection = try selection("session:one")
followSelection()
precondition(pane.shown && pane.presented, "Returning to the session presents the overlay again")
let tabChanged = Data(#"{"type":"session_event","payload":{"event":{"type":"active_window_changed","payload":{"window_id":"window:other"}}}}"#.utf8)
precondition(PaneController.eventType(tabChanged) == "active_window_changed")
let tabLayout: [String: Any] = [
    "active_window_id": "window:sim",
    "windows": [[
        "window_id": "window:sim",
        "focused_block_id": "block:one",
        "layers": [["kind": "tiled", "layout": ["block_id": "block:one", "rect": [0, 0, 1, 1]]]]
    ]]
]
pane.refreshing = true
pane.activeTabChanged()
precondition(!pane.shown && pane.placement == nil)
precondition(pane.refreshAgain, "The tab change must request a fresh layout")
pane.refreshAgain = false
pane.apply(tabLayout)
followSelection()
precondition(!pane.shown, "An in-flight layout from the previous tab must not show the pane")
pane.apply(tabLayout)
pane.settleUntil = .distantPast
followSelection()
precondition(pane.shown, "Returning to the simulator tab must show the pane again")
pane.placement = Placement(rect: CGRect(x: 0, y: 0, width: 1, height: 1), focused: false, floating: false, gapOffset: .zero, layerBounds: nil)
pane.window.alphaValue = 0
pane.presented = false
followSelection()
precondition(pane.presented && pane.window.alphaValue == 1,
             "An unfocused simulator must recover when AppKit orders its window out")
pane.hide()

let floatingRect = [0.2, 0.25, 0.6, 0.5]
let floatingLayer: [String: Any] = ["kind": "floating", "layer_id": "layer:sim", "bounds": floatingRect,
                                    "layout": ["block_id": "block:one", "rect": floatingRect]]
let floatLayout: [String: Any] = ["active_window_id": "window:sim",
                                 "windows": [["window_id": "window:sim", "layers": [floatingLayer]]]]
let floating = SessionView.placement(floatLayout, block: "block:one")!
precondition(floating.floating && !floating.focused)
precondition(chrome.body(floating, in: pane.hostFrame) == CGRect(x: 185, y: 216, width: 250, height: 123),
             "The simulator's overlay fits inside the floating pane and leaves its header free")
var minimizedLayer = floatingLayer
minimizedLayer["state"] = "minimized"
let minimizedLayout: [String: Any] = ["active_window_id": "window:sim",
                                     "windows": [["window_id": "window:sim", "layers": [minimizedLayer]]]]
precondition(SessionView.contains(minimizedLayout, block: "block:one"))
precondition(SessionView.placement(minimizedLayout, block: "block:one") == nil)

func overlayWindow(_ number: CGWindowID, _ pid: pid_t, _ level: NSWindow.Level, _ bounds: CGRect) -> [String: Any] {
    [kCGWindowNumber as String: number, kCGWindowOwnerPID as String: pid,
     kCGWindowLayer as String: level.rawValue, kCGWindowBounds as String: bounds.dictionaryRepresentation]
}
let rex = RexWindow(number: 30, pid: 2, bounds: CGRect(x: 0, y: 0, width: 400, height: 400))
let body = CGRect(x: 0, y: 0, width: 200, height: 200)
let rexWindow = overlayWindow(rex.number, rex.pid, .normal, rex.bounds)
let palette = overlayWindow(31, rex.pid, .floating, body)
let paletteOutsidePane = overlayWindow(32, rex.pid, .normal, body.offsetBy(dx: 200, dy: 0))
let paletteAsNormalWindow = RexWindow(number: 31, pid: rex.pid, bounds: body)
precondition(pane.pickRexWindow([paletteAsNormalWindow, rex])?.number == rex.number)
precondition(pane.rexOverlay(covering: body, of: rex, windows: [palette, rexWindow]))
precondition(!pane.rexOverlay(covering: body, of: rex, windows: [rexWindow, palette]))
precondition(!pane.rexOverlay(covering: body, of: rex, windows: [paletteOutsidePane, rexWindow]))
precondition(pane.rexOverlay(covering: nil, of: rex, windows: [paletteOutsidePane, rexWindow]))

precondition(Chrome.sessionID(from: nil) == nil)
precondition(Chrome.sessionID(from: Data()) == nil)
precondition(Chrome.sessionID(from: #"{"sessionID":"session:two"}"#) == "session:two")
print("The simulator follows Rex tabs and sessions and gives palettes the keyboard.")

let flatTests = Process()
flatTests.executableURL = URL(fileURLWithPath: "/bin/bash")
flatTests.arguments = ["tests/simulator_session/run-flat-tests.sh"]
try flatTests.run()
flatTests.waitUntilExit()
precondition(flatTests.terminationStatus == 0, "The flat simulator regression tests failed")
