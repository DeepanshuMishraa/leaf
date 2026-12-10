import AppKit
import CoreVideo
import IOSurface
import SceneKit
@testable import LeafSim

let _ = NSApplication.shared
let flat = CommandLine.arguments.contains("--flat")
let pane = Simulator(session: "session:test", block: "block:test", udid: "test",
                     name: "Test phone", runtime: "", developerDir: "")
precondition(pane.flat == flat)
pane.chassis = .duo(.open)
pane.updateControls()

let turn = NSMenuItem(title: "Turn", action: #selector(Simulator.toggleFront), keyEquivalent: "0")
let fold = NSMenuItem(title: "Fold", action: #selector(Simulator.toggleFold), keyEquivalent: "f")
precondition(pane.turn.isEnabled == !flat && pane.validateMenuItem(turn) == !flat)
precondition(pane.fold.isEnabled == !flat && pane.validateMenuItem(fold) == !flat)
let facedFront = pane.orbit.front
pane.toggleFront()
precondition((pane.orbit.front == facedFront) == flat)

if flat {
    pane.phone = Phone.flat()
    for (width, height) in [(32, 64), (64, 32), (32, 64)] {
        guard let surface = IOSurface(properties: [
            .width: width, .height: height, .bytesPerElement: 4, .pixelFormat: kCVPixelFormatType_32BGRA
        ]) else { fatalError("Could not create the test framebuffer") }
        pane.surface = surface
        precondition(!pane.quarterTurned, "Flat mode must keep the framebuffer's orientation before resizing")
        pane.dressGlass()

        let expected = CGSize(width: CGFloat(width) / CGFloat(height), height: 1)
        guard let phone = pane.phone, let plane = phone.screen.nodes.first?.geometry as? SCNPlane else {
            fatalError("Missing flat screen plane")
        }
        precondition(CGSize(width: plane.width, height: plane.height) == expected)
        precondition(phone.screen.size == expected)
        precondition(!pane.quarterTurned)
        precondition(SCNMatrix4IsIdentity(phone.material.diffuse.contentsTransform))
    }
}
