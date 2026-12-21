import AppKit
import CoreVideo
import IOSurface
import Metal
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
        precondition(pane.glassTurn == .top, "Flat mode must keep the framebuffer's orientation before resizing")
        pane.dressGlass()

        let expected = CGSize(width: CGFloat(width) / CGFloat(height), height: 1)
        guard let phone = pane.phone, let plane = phone.screen.nodes.first?.geometry as? SCNPlane else {
            fatalError("Missing flat screen plane")
        }
        precondition(CGSize(width: plane.width, height: plane.height) == expected)
        precondition(phone.screen.size == expected)
        precondition(pane.glassTurn == .top)
        precondition(SCNMatrix4IsIdentity(phone.material.diffuse.contentsTransform))
    }
}

// Every turn maps a point to the picture and back.
let turns: [ScreenTurn] = [.top, .left, .bottom, .right]
let corner = CGPoint(x: 0.25, y: 0.125)
for turn in turns { precondition(turn.framebuffer(turn.picture(corner)) == corner) }
precondition([1, 4, 2, 3].map { ScreenTurn(uiOrientation: $0) } == turns)
precondition(ScreenTurn(uiOrientation: 0) == .top, "A screen that doesn't say is upright")
precondition(turns.map(\.turnedLeft) == [.left, .bottom, .right, .top])
precondition(turns.map { ScreenTurn.top.quarters(to: $0) } == [0, 1, 2, -1])
precondition(ScreenTurn.right.quarters(to: .top) == 1)
// An iPad turned to the left has its top on the left, so a touch at the
// picture's top left lands at the framebuffer's top right.
precondition(ScreenTurn.left.framebuffer(.zero) == CGPoint(x: 1, y: 0))
precondition(ScreenTurn.left.picture(CGRect(x: 0.5, y: 0, width: 0.5, height: 0.25))
    == CGRect(x: 0, y: 0, width: 0.25, height: 0.5))

// An iPad always has Rotate Left. In 3D it also has Face Front.
pane.layout()
precondition(pane.rotate.isHidden && !pane.turn.isHidden)
pane.chassis = .tablet
pane.layout()
precondition(!pane.rotate.isHidden && pane.turn.isHidden == flat && pane.fold.isHidden)

if flat {
    // Paint the framebuffer's top left quarter white and the rest black, and
    // find it where each turn puts it on the picture.
    let (width, height) = (32, 64)
    guard let surface = IOSurface(properties: [
        .width: width, .height: height, .bytesPerElement: 4, .pixelFormat: kCVPixelFormatType_32BGRA
    ]), let device = MTLCreateSystemDefaultDevice() else { fatalError("This test needs Metal.") }
    IOSurfaceLock(surface, [], nil)
    for y in 0..<height {
        let row = IOSurfaceGetBaseAddress(surface).advanced(by: y * IOSurfaceGetBytesPerRow(surface))
            .assumingMemoryBound(to: UInt32.self)
        for x in 0..<width { row[x] = x < width / 2 && y < height / 2 ? 0xffff_ffff : 0xff00_0000 }
    }
    IOSurfaceUnlock(surface, [], nil)

    pane.phone = Phone.flat()
    pane.screenTurn = .top
    pane.show(surface)
    guard let phone = pane.phone else { fatalError("Missing flat screen") }
    let renderer = SCNRenderer(device: device, options: nil)
    renderer.scene = phone.scene
    let camera = SCNNode()
    camera.camera = SCNCamera()
    camera.camera?.usesOrthographicProjection = true
    camera.camera?.orthographicScale = 0.5
    camera.simdPosition.z = 2
    phone.scene.rootNode.addChildNode(camera)
    renderer.pointOfView = camera

    for turn in turns {
        pane.screenTurn = turn
        pane.dressGlass()
        let sideways = turn == .left || turn == .right
        guard let aspect = pane.phone?.size.width else { fatalError("Missing flat screen") }
        precondition(aspect == (sideways ? 2 : 0.5), "The flat screen takes the turned picture's shape")
        let size = CGSize(width: 200 * aspect, height: 200)
        let image = renderer.snapshot(atTime: 0, with: size, antialiasingMode: .none)
        guard let data = image.tiffRepresentation, let pixels = NSBitmapImageRep(data: data) else {
            fatalError("Could not read the rendered screen")
        }
        for x in [0.25, 0.75] {
            for y in [0.25, 0.75] {
                let at = turn.picture(CGPoint(x: x, y: y))
                let color = pixels.colorAt(x: Int(at.x * CGFloat(pixels.pixelsWide)), y: Int(at.y * CGFloat(pixels.pixelsHigh)))
                let lit = (color?.usingColorSpace(.deviceRGB)?.redComponent ?? 0) > 0.5
                precondition(lit == (x < 0.5 && y < 0.5), "\(turn) draws the framebuffer's (\(x), \(y)) in the wrong place")
            }
        }
    }

    // A turn starts with the picture where it was and ends upright, and the
    // whole screen stays in the pane on the way.
    pane.screenTurn = .top
    pane.dressGlass()
    if !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
        let before = pane.bodySize
        func near(_ a: CGFloat, _ b: CGFloat) -> Bool { abs(a - b) < 0.001 }
        pane.swing(to: .left, at: 10)
        let started = pane.bodySize
        precondition(near(CGFloat(phone.pivot.simdEulerAngles.z), -.pi / 2), "A left turn starts a quarter to the right")
        precondition(near(started.width / started.height, before.width / before.height), "The screen jumped as it began to turn")
        pane.swingScreen(at: 10 + Swing.duration / 2)
        precondition(near(CGFloat(phone.pivot.simdEulerAngles.z), -.pi / 4))
        // Turned again half way, it goes on from there.
        pane.swing(to: .bottom, at: 10 + Swing.duration / 2)
        precondition(near(CGFloat(phone.pivot.simdEulerAngles.z), -.pi * 3 / 4))
        pane.swingScreen(at: 20)
        precondition(pane.swing == nil && phone.pivot.simdEulerAngles.z == 0 && pane.bodySize == before)
    }
    print("A flat screen turns with iOS, and touches follow.")
}
