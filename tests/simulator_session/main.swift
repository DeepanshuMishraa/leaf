// On macOS: xcrun swiftc src/pane.swift tests/simulator_session/main.swift -o /tmp/leaf-session && /tmp/leaf-session
import AppKit

final class TestPane: PaneController {
    var selection: Data?
    override var displaysSession: Bool { Chrome.showsSession(session, selection: selection) }
}

func selection(_ id: String) throws -> Data {
    try JSONSerialization.data(withJSONObject: ["sessionID": id])
}

let _ = NSApplication.shared
let host = NSWindow(contentRect: CGRect(x: 100, y: 100, width: 420, height: 320),
                    styleMask: [.borderless], backing: .buffered, defer: false)
host.orderFrontRegardless()
defer { host.orderOut(nil) }
let pane = TestPane(session: "session:one", block: "block:one")
pane.placement = Placement(rect: CGRect(x: 0, y: 0, width: 1, height: 1), focused: true)
pane.rex = RexWindow(number: CGWindowID(host.windowNumber), pid: -1, bounds: host.frame)
func followSelection() { for _ in 0..<12 { pane.follow() } }

pane.selection = try selection("session:one")
followSelection()
precondition(pane.shown && pane.window.isVisible)
pane.selection = try selection("session:two")
followSelection()
precondition(!pane.shown && !pane.window.isVisible)
pane.takeFocus()
precondition(!pane.focusWhenShown)
pane.selection = try selection("session:one")
followSelection()
precondition(pane.shown && pane.window.isVisible)
pane.hide()
precondition(Chrome.showsSession("session:one", selection: nil))
precondition(Chrome.showsSession("session:one", selection: Data()))
print("Changing sessions hides and restores the simulator pane without changing its layout.")
