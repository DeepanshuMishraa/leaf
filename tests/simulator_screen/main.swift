// From the repository root on a Mac with the Leaf simulator models installed:
//   build=$(mktemp -d)
//   xcrun swiftc -parse-as-library -emit-library -emit-module -enable-testing -module-name LeafSim \
//     src/{pane,rex-layout,scrcpy,simulator,simagent,pane-output,sim-surface}.swift -o "$build/libLeafSim.dylib" -emit-module-path "$build/LeafSim.swiftmodule"
//   xcrun swiftc -I "$build" -L "$build" -lLeafSim -Xlinker -rpath -Xlinker "$build" \
//     tests/simulator_screen/main.swift -o "$build/test" && "$build/test"
import AppKit
import CoreVideo
import IOSurface
import Metal
import SceneKit
@testable import LeafSim

let encodedPortrait = CGSize(width: 1152, height: 2560)
let encodedLandscape = CGSize(width: 2560, height: 1152)
let display = "Physical size: 1440x3200\n"
guard let portrait = AndroidDisplay.nativeDisplaySize(display, matching: encodedPortrait),
      let landscape = AndroidDisplay.nativeDisplaySize(display, matching: encodedLandscape) else {
    fatalError("Could not read Android display dimensions")
}
precondition(portrait == CGSize(width: 1440, height: 3200))
precondition(landscape == CGSize(width: 3200, height: 1440))
let center = AndroidDisplay.touchPixels(CGPoint(x: 0.5, y: 0.5), size: portrait)
precondition(center.x == 720 && center.y == 1600)
let edge = AndroidDisplay.touchPixels(CGPoint(x: 1, y: 1), size: landscape)
precondition(edge.x == 3199 && edge.y == 1439)
precondition(
    AndroidDisplay.nativeDisplaySize(display + "Override size: 720x1600\n", matching: encodedLandscape)
        == CGSize(width: 1600, height: 720)
)
precondition(AndroidDisplay.nativeDisplaySize("error", matching: encodedPortrait) == nil)
print("ADB touch maps downscaled and rotated frames to device coordinates.")

let models = FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent("Library/Application Support/leaf/simulator")
let phone = try Phone.load(models.appendingPathComponent("iphone-17-pro-max.usdz"), foldable: false).get()
guard let device = MTLCreateSystemDefaultDevice() else { fatalError("This test needs Metal.") }
let renderer = SCNRenderer(device: device, options: nil)
renderer.scene = phone.scene
renderer.autoenablesDefaultLighting = true
let camera = SCNNode()
camera.camera = SCNCamera()
camera.camera?.fieldOfView = 26
camera.camera?.zNear = 0.01
camera.simdPosition.z = 2.6
phone.scene.rootNode.addChildNode(camera)
renderer.pointOfView = camera

// Repaint the same BGRA surface, as a running simulator does.
let side = 64
let properties: [IOSurfacePropertyKey: Any] = [
    .width: side, .height: side, .bytesPerElement: 4, .pixelFormat: kCVPixelFormatType_32BGRA
]
guard let surface = IOSurface(properties: properties) else { fatalError("Could not create the framebuffer.") }
let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm_srgb,
                                                          width: side, height: side, mipmapped: false)
descriptor.usage = .shaderRead
descriptor.storageMode = device.hasUnifiedMemory ? .shared : .managed
guard let texture = device.makeTexture(descriptor: descriptor, iosurface: surface, plane: 0) else {
    fatalError("Could not bind the framebuffer to Metal.")
}
phone.material.diffuse.contents = texture

func centerColor(pixel: UInt32, yaw: Float) -> NSColor {
    IOSurfaceLock(surface, [], nil)
    for row in 0..<side {
        let address = IOSurfaceGetBaseAddress(surface).advanced(by: row * IOSurfaceGetBytesPerRow(surface))
        address.assumingMemoryBound(to: UInt32.self).update(repeating: pixel, count: side)
    }
    IOSurfaceUnlock(surface, [], nil)
    phone.pivot.simdEulerAngles.y = yaw
    SCNTransaction.flush()
    let image = renderer.snapshot(atTime: 0, with: CGSize(width: 120, height: 200), antialiasingMode: .none)
    let bitmap = NSBitmapImageRep(data: image.tiffRepresentation!)!
    return bitmap.colorAt(x: bitmap.pixelsWide / 2, y: bitmap.pixelsHigh / 2)!.usingColorSpace(.sRGB)!
}

for yaw: Float in [0, -0.7, 1.1, .pi] {
    let red = centerColor(pixel: 0xffff0000, yaw: yaw)
    let blue = centerColor(pixel: 0xff0000ff, yaw: yaw)
    let redChange = red.redComponent - blue.redComponent
    let blueChange = blue.blueComponent - red.blueComponent
    if yaw == .pi {
        precondition(abs(redChange) < 0.1 && abs(blueChange) < 0.1, "Screen visible through the back")
    } else {
        precondition(redChange > 0.5 && blueChange > 0.5, "Framebuffer changes hidden at yaw \(yaw)")
    }
}
print("Live screen visible from the front and both sides, hidden from the back.")

// Feed the view real scroll events and check that the camera moves without
// changing the phone's angle, even when the phone is locked facing forward.
let _ = NSApplication.shared
let pane = Simulator(session: "session:test", block: "block:test", udid: "test",
                     name: "Test phone", runtime: "", developerDir: "")
pane.phone = phone
pane.phoneView.scene = phone.scene
pane.phoneView.pointOfView = camera
pane.phoneView.frame.size = CGSize(width: 320, height: 520)
pane.orbit.front = true
pane.frameCamera()
let fitted = camera.simdPosition.z
let yaw = pane.orbit.yaw
let pitch = pane.orbit.pitch

func scroll(_ amount: Int32, flags: CGEventFlags = []) {
    let event = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 1,
                        wheel1: amount, wheel2: 0, wheel3: 0)!
    event.flags = flags
    pane.phoneView.scrollWheel(with: NSEvent(cgEvent: event)!)
}

scroll(1)
precondition(camera.simdPosition.z < fitted && pane.orbit.zoom > 1)
precondition(pane.orbit.yaw == yaw && pane.orbit.pitch == pitch)
scroll(-1)
precondition(abs(camera.simdPosition.z - fitted) < 0.001)
scroll(-1)
precondition(camera.simdPosition.z > fitted)
pane.zoomIn()
pane.zoomOut()
scroll(100)
precondition(pane.orbit.zoom == 3)
scroll(-100)
precondition(pane.orbit.zoom == 0.5)

pane.orbit.front = false
scroll(1, flags: .maskAlternate)
precondition(pane.orbit.zoom == 0.5 && pane.orbit.pitch != pitch)
print("Simulator wheel zoom changes camera distance and preserves Option-scroll orbit.")

// The iPad turns the body, with the texture and hit coordinates fixed to
// its glass. Try a 4:3 display and a mini on the same model.
let tablet = try Phone.load(models.appendingPathComponent("ipad-pro.usdz"), foldable: false).get()
pane.chassis = .tablet
pane.phone = tablet
pane.phoneView.scene = tablet.scene
renderer.scene = tablet.scene
tablet.scene.rootNode.addChildNode(camera)
pane.phoneView.pointOfView = camera
renderer.pointOfView = camera
pane.orbit = Orbit(yaw: 0, pitch: 0)
let viewport = CGSize(width: 400, height: 400)
pane.phoneView.frame.size = viewport
for (width, height) in [(96, 128), (148, 226)] {
    guard let frame = IOSurface(properties: [
        .width: width, .height: height, .bytesPerElement: 4, .pixelFormat: kCVPixelFormatType_32BGRA
    ]) else { fatalError("Could not create the iPad framebuffer") }
    IOSurfaceLock(frame, [], nil)
    for y in 0..<height {
        let row = IOSurfaceGetBaseAddress(frame).advanced(by: y * IOSurfaceGetBytesPerRow(frame))
            .assumingMemoryBound(to: UInt32.self)
        for x in 0..<width { row[x] = x < width / 2 && y < height / 2 ? 0xffff_ffff : 0xff00_0000 }
    }
    IOSurfaceUnlock(frame, [], nil)
    pane.show(frame)
    let aspect = CGFloat(width) / CGFloat(height)
    precondition(abs(tablet.screen.size.width * CGFloat(tablet.pivot.simdScale.x) - aspect) < 0.001)
    for turn in [ScreenTurn.left, .bottom, .right, .top] {
        pane.swing(to: turn, at: 1)
        pane.swingScreen(at: 2)
        pane.applyOrbit(animated: false)
        precondition(pane.glassTurn == .top && pane.screenshotTurn == turn)
        precondition((pane.bodySize.width > pane.bodySize.height) == (turn == .left || turn == .right))
        let image = renderer.snapshot(atTime: 0, with: viewport, antialiasingMode: .none)
        guard let data = image.tiffRepresentation, let pixels = NSBitmapImageRep(data: data) else {
            fatalError("Could not read the iPad render")
        }
        guard let lens = camera.camera else { fatalError("Missing camera") }
        let screenHeight = 1 / (2 * tan(lens.fieldOfView * .pi / 360) * CGFloat(camera.simdPosition.z))
        for x in [0.25, 0.75] {
            for y in [0.25, 0.75] {
                let at = turn.picture(CGPoint(x: 0.5 + (x - 0.5) * aspect * screenHeight,
                                              y: 0.5 + (y - 0.5) * screenHeight))
                let color = pixels.colorAt(x: Int(at.x * CGFloat(pixels.pixelsWide)), y: Int(at.y * CGFloat(pixels.pixelsHigh)))
                let lit = (color?.usingColorSpace(.deviceRGB)?.redComponent ?? 0) > 0.5
                precondition(lit == (x < 0.5 && y < 0.5), "iPad screen rotated incorrectly at \(turn)")
                let point = CGPoint(x: at.x * viewport.width, y: (1 - at.y) * viewport.height)
                guard let hit = renderer.hitTest(point, options: nil).first, tablet.screen.contains(hit.node) else {
                    fatalError("Touch missed the iPad glass at \(turn)")
                }
                let uv = hit.textureCoordinates(withMappingChannel: 0)
                precondition(abs(uv.x - x) < 0.01 && abs(uv.y - y) < 0.01, "Touch offset at \(turn): \(uv)")
            }
        }
    }
}
print("The iPad body, live screen and touches stay aligned in all four orientations.")

// Android can expose the boot-complete property before SystemUI accepts the
// decoration command. In that interval the pane must keep using ADB frames.
var commands: [String] = []
func prepareAndroidStream(help: String, applySucceeded: Bool = true) -> Bool {
    commands.removeAll()
    return AndroidDisplay.makeScreenDecorationsTransparent { command in
        commands.append(command)
        if command.hasSuffix("--help") { return Data(help.utf8) }
        return applySucceeded ? Data() : nil
    }
}
precondition(!prepareAndroidStream(help: "Unknown command") && commands.count == 1)
precondition(!prepareAndroidStream(help: "--color <arg>", applySucceeded: false) && commands.count == 2)
precondition(prepareAndroidStream(help: "--color <arg>") && commands.last?.hasSuffix("'#00000000'") == true)
print("Android prepares its screen decorations before switching from ADB to gRPC.")
