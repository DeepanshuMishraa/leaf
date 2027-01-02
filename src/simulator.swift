// Leaf's simulator pane: a live iOS or Android screen on a 3D device, in a
// terminal pane (sim-surface.swift) or in a window kept over a Rex block
// (pane.swift). The iPhone Duo
// (LEAF_SIM_DUO=1) is drawn on a foldable model that swings open and shut.
// A helper inside the device (src/duo-hinge.m) turns iOS's hinge with it, the
// way Xcode's Device Hub does, so iOS moves between the cover screen (folded)
// and the inner one (open); the phone shows whichever faces front, and touches
// go to a digitizer leaf registers for that screen. An iPad (LEAF_SIM_TABLET=1)
// turns its whole body with the display.
//
// The screen is the simulator's own framebuffer: CoreSimulator hands out the
// IOSurface it draws into, and a Metal texture over that surface is the
// phone's screen material. The terminal path reads back the rendered phone
// at pane resolution. The overlay presents it directly.
// Touches and keys go back as Indigo HID messages through SimulatorKit, the
// way Xcode's Simulator app sends them. Both frameworks are private and are
// opened at run time from the selected Xcode; leaf boots the device with
// `simctl`.
//
// An agent drives the same device through a Unix socket (LEAF_SIM_SOCKET):
// `leaf sim tap|swipe|type|key|button` send one JSON line and read one back.
//
// Environment: REX_SESSION, REX_BLOCK, LEAF_REX (overlay only; see pane.swift);
// LEAF_SIM_UDID, LEAF_SIM_NAME, LEAF_SIM_RUNTIME (the device), LEAF_SIM_SOCKET,
// LEAF_DEVELOPER_DIR (the Xcode developer folder), LEAF_AGENT.

import AppKit
import Metal
import MetalKit
import SceneKit

// MARK: - Errors

/// Why the simulator can't be shown or driven; `message` is for the person.
struct SimFailure: Error {
    let message: String
}

// MARK: - CoreSimulator

/// The private CoreSimulator and SimulatorKit calls this pane needs, looked
/// up by name so a missing one fails with a message instead of a crash.
enum CoreSim {
    private typealias ContextFn = @convention(c) (AnyObject, Selector, NSString, UnsafeMutableRawPointer?) -> Unmanaged<AnyObject>?
    private typealias DeviceSetFn = @convention(c) (AnyObject, Selector, UnsafeMutableRawPointer?) -> Unmanaged<AnyObject>?

    /// Opens both frameworks from `developerDir` and returns the device set.
    static func deviceSet(developerDir: String) -> Result<NSObject, SimFailure> {
        let xcode = URL(fileURLWithPath: developerDir).deletingLastPathComponent().path
        let coreSimulator = "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator"
        guard dlopen(coreSimulator, RTLD_NOW) != nil else {
            return .failure(SimFailure(message: "CoreSimulator isn't installed (\(coreSimulator) is missing). Open Xcode once so it can finish installing its components, then try again."))
        }
        let kits = ["\(xcode)/SharedFrameworks/SimulatorKit.framework/SimulatorKit",
                    "\(developerDir)/Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit"]
        guard kits.contains(where: { dlopen($0, RTLD_NOW) != nil }) else {
            return .failure(SimFailure(message: "SimulatorKit wasn't found in \(xcode). Check that `xcode-select -p` points at a full Xcode, not the Command Line Tools."))
        }
        guard let contextClass = NSClassFromString("SimServiceContext") else {
            return .failure(SimFailure(message: unsupported("SimServiceContext")))
        }
        let contextSelector = NSSelectorFromString("sharedServiceContextForDeveloperDir:error:")
        guard let contextMethod = class_getClassMethod(contextClass, contextSelector) else {
            return .failure(SimFailure(message: unsupported("sharedServiceContextForDeveloperDir:error:")))
        }
        var error: Unmanaged<NSError>?
        let context = withUnsafeMutablePointer(to: &error) { pointer in
            unsafeBitCast(method_getImplementation(contextMethod), to: ContextFn.self)(
                contextClass, contextSelector, developerDir as NSString, UnsafeMutableRawPointer(pointer))
        }
        guard let context = context?.takeUnretainedValue() as? NSObject else {
            let why = error?.takeUnretainedValue().localizedDescription ?? "no reason given"
            return .failure(SimFailure(message: "CoreSimulator wouldn't start (\(why)). Run `xcrun simctl list` in a terminal to see whether the simulator service works."))
        }
        let setSelector = NSSelectorFromString("defaultDeviceSetWithError:")
        guard context.responds(to: setSelector) else {
            return .failure(SimFailure(message: unsupported("defaultDeviceSetWithError:")))
        }
        error = nil
        let set = withUnsafeMutablePointer(to: &error) { pointer in
            unsafeBitCast(context.method(for: setSelector), to: DeviceSetFn.self)(
                context, setSelector, UnsafeMutableRawPointer(pointer))
        }
        guard let set = set?.takeUnretainedValue() as? NSObject else {
            let why = error?.takeUnretainedValue().localizedDescription ?? "no reason given"
            return .failure(SimFailure(message: "CoreSimulator couldn't open its device set (\(why))."))
        }
        return .success(set)
    }

    /// The device with `udid` in `set`.
    static func device(_ udid: String, in set: NSObject) -> NSObject? {
        guard set.responds(to: NSSelectorFromString("devices")),
              let devices = set.value(forKey: "devices") as? [NSObject] else { return nil }
        return devices.first { device in
            guard device.responds(to: NSSelectorFromString("UDID")) else { return false }
            return (device.value(forKey: "UDID") as? UUID)?.uuidString.caseInsensitiveCompare(udid) == .orderedSame
        }
    }

    /// The object-valued property `key` of `object`, read by sending the
    /// message. Newer CoreSimulator hands out remote proxies (ROCKRemoteProxy)
    /// for device ports: they forward messages, but KVC's `value(forKey:)`
    /// looks the key up on the proxy's own class and throws.
    static func object(_ object: NSObject, _ key: String) -> AnyObject? {
        let selector = NSSelectorFromString(key)
        guard object.responds(to: selector) else { return nil }
        return object.perform(selector)?.takeUnretainedValue()
    }

    private typealias UInt16Fn = @convention(c) (AnyObject, Selector) -> UInt16

    /// The built-in screens' port descriptors: those that render to an
    /// IOSurface with display class 0, or any that render when none says so.
    /// The iPhone Duo has two, its cover and its inner screen.
    static func builtInDisplays(of device: NSObject) -> [NSObject] {
        guard let io = object(device, "io") as? NSObject,
              let ports = object(io, "ioPorts") as? [NSObject] else { return [] }
        var found: [NSObject] = []
        for port in ports {
            guard let descriptor = object(port, "descriptor") as? NSObject,
                  descriptor.responds(to: NSSelectorFromString("framebufferSurface"))
                    || descriptor.responds(to: NSSelectorFromString("ioSurface")) else { continue }
            found.append(descriptor)
        }
        let displayClass = NSSelectorFromString("displayClass")
        let builtIn = found.filter { descriptor in
            guard let state = object(descriptor, "state") as? NSObject,
                  state.responds(to: displayClass) else { return false }
            // displayClass is a small integer, not an object, so it can't go
            // through perform; the low 16 bits hold it whatever its width.
            return unsafeBitCast(state.method(for: displayClass), to: UInt16Fn.self)(state, displayClass) == 0
        }
        return builtIn.isEmpty ? Array(found.prefix(1)) : builtIn
    }

    /// The surface `descriptor` draws the screen into right now.
    static func surface(of descriptor: NSObject) -> IOSurface? {
        for key in ["framebufferSurface", "ioSurface"] {
            if let surface = object(descriptor, key) as? IOSurface { return surface }
        }
        return nil
    }

    private typealias SurfaceCallbackFn = @convention(c) (AnyObject, Selector, NSUUID, @convention(block) (IOSurface?, IOSurface?) -> Void) -> Void

    /// Calls `changed` (on any queue) when the display swaps its surface, as
    /// it does when the screen's size changes. False when it can't be watched.
    static func watchSurfaces(of descriptor: NSObject, _ changed: @escaping () -> Void) -> Bool {
        let selector = NSSelectorFromString("registerCallbackWithUUID:ioSurfacesChangeCallback:")
        guard descriptor.responds(to: selector) else { return false }
        let block: @convention(block) (IOSurface?, IOSurface?) -> Void = { _, _ in changed() }
        unsafeBitCast(descriptor.method(for: selector), to: SurfaceCallbackFn.self)(descriptor, selector, NSUUID(), block)
        return true
    }

    private typealias UInt32Fn = @convention(c) (AnyObject, Selector) -> UInt32

    /// Which way round iOS draws on `descriptor`'s screen right now. Upright
    /// when the screen doesn't say.
    static func turn(of descriptor: NSObject) -> ScreenTurn {
        let selector = NSSelectorFromString("uiOrientation")
        guard let properties = object(descriptor, "screenProperties") as? NSObject,
              properties.responds(to: selector) else { return .top }
        return ScreenTurn(uiOrientation: unsafeBitCast(properties.method(for: selector), to: UInt32Fn.self)(properties, selector))
    }

    private typealias PropertiesCallbackFn = @convention(c) (AnyObject, Selector, NSUUID, @convention(block) (AnyObject?) -> Void) -> Void

    /// Calls `changed` (on any queue) when the display's properties change,
    /// as they do when iOS turns the screen. False when they can't be watched.
    static func watchProperties(of descriptor: NSObject, _ changed: @escaping () -> Void) -> Bool {
        let selector = NSSelectorFromString("registerCallbackWithUUID:displayPropertiesChanged:")
        guard descriptor.responds(to: selector) else { return false }
        let block: @convention(block) (AnyObject?) -> Void = { _ in changed() }
        unsafeBitCast(descriptor.method(for: selector), to: PropertiesCallbackFn.self)(descriptor, selector, NSUUID(), block)
        return true
    }

    static func unsupported(_ name: String) -> String {
        "This Xcode's simulator frameworks don't have \(name), which leaf's simulator pane needs. The Xcode at `xcode-select -p` may be newer or older than leaf supports; please report it with the Xcode version from `xcodebuild -version`."
    }
}

/// Which edge of the picture the framebuffer's top lies along. iOS turns what
/// it draws, not the framebuffer, so a landscape picture lies on its side in
/// it. Screenshots show the picture upright; touches go to the framebuffer.
/// Points are fractions from the top left of either.
enum ScreenTurn {
    case top, left, bottom, right

    init(uiOrientation: UInt32) {
        switch uiOrientation {
        case 2: self = .bottom
        case 3: self = .right
        case 4: self = .left
        default: self = .top
        }
    }

    /// After the device turns a quarter to the left.
    var turnedLeft: ScreenTurn {
        switch self {
        case .top: return .left
        case .left: return .bottom
        case .bottom: return .right
        case .right: return .top
        }
    }

    /// The quarters to the left from this turn to `other`, the short way.
    func quarters(to other: ScreenTurn) -> Int {
        let order: [ScreenTurn] = [.top, .left, .bottom, .right]
        guard let from = order.firstIndex(of: self), let to = order.firstIndex(of: other) else { return 0 }
        return (to - from + 5) % 4 - 1
    }

    /// The device orientation that draws this way, as `devicectl` names it.
    var deviceOrientation: String {
        switch self {
        case .top: return "portrait"
        case .left: return "landscapeLeft"
        case .bottom: return "portraitUpsideDown"
        case .right: return "landscapeRight"
        }
    }

    /// The picture's size on a framebuffer of `size`, and the other way round.
    func size(_ size: CGSize) -> CGSize {
        self == .left || self == .right ? CGSize(width: size.height, height: size.width) : size
    }

    /// Where a point on the picture is in the framebuffer.
    func framebuffer(_ point: CGPoint) -> CGPoint {
        switch self {
        case .top: return point
        case .left: return CGPoint(x: 1 - point.y, y: point.x)
        case .bottom: return CGPoint(x: 1 - point.x, y: 1 - point.y)
        case .right: return CGPoint(x: point.y, y: 1 - point.x)
        }
    }

    /// Where a point in the framebuffer is on the picture.
    func picture(_ point: CGPoint) -> CGPoint {
        switch self {
        case .top: return point
        case .left: return CGPoint(x: point.y, y: 1 - point.x)
        case .bottom: return CGPoint(x: 1 - point.x, y: 1 - point.y)
        case .right: return CGPoint(x: 1 - point.y, y: point.x)
        }
    }

    /// Where a part of the framebuffer is on the picture.
    func picture(_ rect: CGRect) -> CGRect {
        let from = picture(CGPoint(x: rect.minX, y: rect.minY)), to = picture(CGPoint(x: rect.maxX, y: rect.maxY))
        return CGRect(x: from.x, y: from.y, width: to.x - from.x, height: to.y - from.y).standardized
    }

    /// `framebuffer` as a texture transform.
    var transform: SCNMatrix4 {
        let origin = framebuffer(.zero), across = framebuffer(CGPoint(x: 1, y: 0)), down = framebuffer(CGPoint(x: 0, y: 1))
        var turn = SCNMatrix4Identity
        turn.m11 = across.x - origin.x
        turn.m12 = across.y - origin.y
        turn.m21 = down.x - origin.x
        turn.m22 = down.y - origin.y
        turn.m41 = origin.x
        turn.m42 = origin.y
        return turn
    }
}

// MARK: - HID

/// Touches, hardware buttons and keys for one device, sent the way
/// Simulator.app sends them. Thread-safe: every send goes through `queue`.
final class HID {
    private typealias InitFn = @convention(c) (AnyObject, Selector, AnyObject, UnsafeMutableRawPointer?) -> Unmanaged<AnyObject>?
    private typealias SendFn = @convention(c) (AnyObject, Selector, UnsafeMutableRawPointer, ObjCBool, AnyObject?, AnyObject?) -> Void
    private typealias MouseFn = @convention(c) (UnsafePointer<CGPoint>, UnsafePointer<CGPoint>?, UInt32, UInt, CGSize, UInt) -> UnsafeMutableRawPointer?
    private typealias ButtonFn = @convention(c) (UInt32, UInt32, UInt32) -> UnsafeMutableRawPointer?
    private typealias KeyFn = @convention(c) (UInt32, UInt32) -> UnsafeMutableRawPointer?

    enum Phase { case down, moved, up }

    enum Button: String, CaseIterable {
        case home, lock, side, siri

        /// Indigo's event source for the button.
        var source: UInt32 {
            switch self {
            case .home: return 0x0
            case .lock: return 0x1
            case .side: return 0xbb8
            case .siri: return 0x400002
            }
        }
    }

    private let client: AnyObject
    private let sendFn: SendFn
    private let sendSelector: Selector
    private let mouse: MouseFn
    private let button: ButtonFn
    private let keyboard: KeyFn
    let queue = DispatchQueue(label: "leaf.sim.hid")
    /// Set from the send callback when the device refuses a message.
    private(set) var lastError: String?

    /// Indigo's target for the built-in touch screen and for hardware buttons.
    private static let touchTarget: UInt32 = 0x32
    private static let buttonTarget: UInt32 = 0x33
    /// Set on a target to name a screen by its ID instead.
    private static let screenTargetBit: UInt32 = 0x4000_0000

    /// Where touches land.
    enum TouchScreen {
        /// The built-in digitizer: the screen on every iPhone but the Duo.
        case builtIn
        /// A digitizer leaf registers for one screen, by its simctl screen
        /// ID and unique ID. The Duo's built-in digitizer is bound to its
        /// inner screen, which iOS leaves dark; its iOS runs on the cover.
        case screen(id: UInt32, uniqueID: String)
    }

    /// Read and written on `queue`.
    private var screen = TouchScreen.builtIn

    private init(client: AnyObject, sendFn: SendFn, sendSelector: Selector, mouse: MouseFn, button: ButtonFn, keyboard: KeyFn) {
        self.client = client
        self.sendFn = sendFn
        self.sendSelector = sendSelector
        self.mouse = mouse
        self.button = button
        self.keyboard = keyboard
    }

    static func connect(to device: NSObject) -> Result<HID, SimFailure> {
        func symbol<T>(_ name: String, as type: T.Type) -> T? {
            guard let pointer = dlsym(UnsafeMutableRawPointer(bitPattern: -2), name) else { return nil } // RTLD_DEFAULT
            return unsafeBitCast(pointer, to: type)
        }
        guard let mouse = symbol("IndigoHIDMessageForMouseNSEvent", as: MouseFn.self),
              let button = symbol("IndigoHIDMessageForButton", as: ButtonFn.self),
              let key = symbol("IndigoHIDMessageForKeyboardArbitrary", as: KeyFn.self) else {
            return .failure(SimFailure(message: CoreSim.unsupported("the Indigo HID message functions")))
        }
        guard let type = NSClassFromString("SimulatorKit.SimDeviceLegacyHIDClient")
                ?? NSClassFromString("_TtC12SimulatorKit24SimDeviceLegacyHIDClient") else {
            return .failure(SimFailure(message: CoreSim.unsupported("SimDeviceLegacyHIDClient")))
        }
        let initSelector = NSSelectorFromString("initWithDevice:error:")
        let sendSelector = NSSelectorFromString("sendWithMessage:freeWhenDone:completionQueue:completion:")
        guard let initMethod = class_getInstanceMethod(type, initSelector),
              let sendMethod = class_getInstanceMethod(type, sendSelector),
              let allocated = (type as AnyObject).perform(NSSelectorFromString("alloc"))?.takeUnretainedValue() else {
            return .failure(SimFailure(message: CoreSim.unsupported("the HID client's init and send methods")))
        }
        var error: Unmanaged<NSError>?
        // `init` takes ownership of what `alloc` returned and returns +1.
        let client = withUnsafeMutablePointer(to: &error) { pointer in
            unsafeBitCast(method_getImplementation(initMethod), to: InitFn.self)(
                allocated, initSelector, device, UnsafeMutableRawPointer(pointer))
        }
        guard let client = client?.takeRetainedValue() else {
            let why = error?.takeUnretainedValue().localizedDescription ?? "no reason given"
            return .failure(SimFailure(message: "The simulator wouldn't accept input (\(why)). The screen still shows; close and reopen the pane to try again."))
        }
        return .success(HID(client: client, sendFn: unsafeBitCast(method_getImplementation(sendMethod), to: SendFn.self),
                            sendSelector: sendSelector, mouse: mouse, button: button, keyboard: key))
    }

    /// Sends a message the Indigo functions allocated; the client frees it.
    private func send(_ message: UnsafeMutableRawPointer?) {
        guard let message else { return }
        let done: @convention(block) (NSError?) -> Void = { [weak self] error in
            if let error { self?.lastError = error.localizedDescription }
        }
        sendFn(client, sendSelector, message, true, queue, done as AnyObject)
    }

    /// Sends later touches to `screen`.
    func route(to screen: TouchScreen) {
        queue.async {
            self.screen = screen
            self.registerDigitizer()
        }
    }

    /// Indigo's digitizer service commands.
    private enum DigitizerCommand: UInt32 {
        case create = 1, remove = 2
    }

    /// Gives the routed screen a fresh digitizer, as Xcode's display view
    /// does for screens without the built-in one. backboardd aborts on a
    /// touch for a screen with no digitizer, or for one whose digitizer was
    /// disconnected (as it is when that panel powers off, say when the Duo
    /// folds shut and locks), and a backboardd restart forgets them all. So
    /// before every touch the old one is removed and a new one made.
    private func registerDigitizer() {
        guard case .screen(let id, let uniqueID) = screen else { return }
        send(digitizerCommand(.remove, screenID: id, uniqueID: nil))
        send(digitizerCommand(.create, screenID: id, uniqueID: uniqueID))
    }

    /// Indigo's service command: one 0xa0-byte payload, the command, the
    /// target, built in, then the screen's unique ID as a C string of at
    /// most 63 bytes.
    private func digitizerCommand(_ command: DigitizerCommand, screenID: UInt32, uniqueID: String?) -> UnsafeMutableRawPointer? {
        guard let message = calloc(1, 0xc0) else { return nil }
        message.storeBytes(of: UInt32(0xa0), toByteOffset: 0x18, as: UInt32.self)
        message.storeBytes(of: UInt8(1), toByteOffset: 0x1c, as: UInt8.self)
        message.storeBytes(of: UInt32(0x7fff_0001), toByteOffset: 0x20, as: UInt32.self)
        message.storeBytes(of: command.rawValue, toByteOffset: 0x30, as: UInt32.self)
        message.storeBytes(of: HID.screenTargetBit | screenID, toByteOffset: 0x40, as: UInt32.self)
        message.storeBytes(of: UInt8(1), toByteOffset: 0x44, as: UInt8.self)
        for (offset, byte) in (uniqueID ?? "").utf8.prefix(63).enumerated() {
            message.storeBytes(of: byte, toByteOffset: 0x45 + offset, as: UInt8.self)
        }
        return message
    }

    private var touchTarget: UInt32 {
        switch screen {
        case .builtIn: return HID.touchTarget
        case .screen(let id, _): return HID.screenTargetBit | id
        }
    }

    /// One touch event at `point`, as fractions of the screen from its top left.
    func touch(_ phase: Phase, at point: CGPoint) {
        queue.async { self.touchNow(phase, at: point) }
    }

    private func touchNow(_ phase: Phase, at point: CGPoint) {
        var location = CGPoint(x: min(max(point.x, 0), 1), y: min(max(point.y, 0), 1))
        let type: NSEvent.EventType
        switch phase {
        case .down:
            registerDigitizer()
            type = .leftMouseDown
        case .moved: type = .leftMouseDragged
        case .up: type = .leftMouseUp
        }
        // A move within 16 ms of the last comes back nil: Indigo drops it.
        send(mouse(&location, nil, touchTarget, UInt(type.rawValue), CGSize(width: 1, height: 1), 0))
    }

    /// A tap at `point` (fractions of the screen); returns once it's sent.
    func tap(at point: CGPoint) {
        queue.sync {
            touchNow(.down, at: point)
            usleep(60_000)
            touchNow(.up, at: point)
        }
    }

    /// A straight drag from `start` to `end` over `duration` seconds.
    func swipe(from start: CGPoint, to end: CGPoint, duration: TimeInterval) {
        queue.sync {
            let steps = max(2, Int(duration / 0.017))
            touchNow(.down, at: start)
            for step in 1...steps {
                usleep(17_000)
                let t = CGFloat(step) / CGFloat(steps)
                touchNow(.moved, at: CGPoint(x: start.x + (end.x - start.x) * t, y: start.y + (end.y - start.y) * t))
            }
            touchNow(.up, at: end)
        }
    }

    func press(_ which: Button) {
        queue.sync {
            send(button(which.source, 1, HID.buttonTarget))
            usleep(80_000)
            send(button(which.source, 2, HID.buttonTarget))
        }
    }

    /// A key going down or up, by USB HID usage (page 7).
    func key(_ usage: UInt32, down: Bool) {
        queue.async { self.send(self.keyboard(usage, down ? 1 : 2)) }
    }

    /// Types `text` key by key on a US layout; returns the characters it
    /// couldn't type, which are skipped.
    @discardableResult
    func type(_ text: String) -> [Character] {
        var skipped: [Character] = []
        queue.sync {
            for character in text {
                guard let stroke = Keys.stroke(for: character) else { skipped.append(character); continue }
                if stroke.shift { send(keyboard(Keys.leftShift, 1)) }
                send(keyboard(stroke.usage, 1))
                usleep(12_000)
                send(keyboard(stroke.usage, 2))
                if stroke.shift { send(keyboard(Keys.leftShift, 2)) }
                usleep(12_000)
            }
        }
        return skipped
    }
}

/// USB HID keyboard usages (page 7) for a US layout.
enum Keys {
    static let leftShift: UInt32 = 0xe1

    static let named: [String: UInt32] = [
        "enter": 0x28, "return": 0x28, "escape": 0x29, "esc": 0x29, "backspace": 0x2a, "delete": 0x2a,
        "tab": 0x2b, "space": 0x2c, "right": 0x4f, "left": 0x50, "down": 0x51, "up": 0x52,
        "forwarddelete": 0x4c, "home": 0x4a, "end": 0x4d, "pageup": 0x4b, "pagedown": 0x4e,
    ]

    private static let unshifted: [Character: UInt32] = {
        var map: [Character: UInt32] = [:]
        for (index, letter) in "abcdefghijklmnopqrstuvwxyz".enumerated() { map[letter] = 0x04 + UInt32(index) }
        for (index, digit) in "1234567890".enumerated() { map[digit] = 0x1e + UInt32(index) }
        let rest: [Character: UInt32] = [
            "\n": 0x28, "\t": 0x2b, " ": 0x2c, "-": 0x2d, "=": 0x2e, "[": 0x2f, "]": 0x30, "\\": 0x31,
            ";": 0x33, "'": 0x34, "`": 0x35, ",": 0x36, ".": 0x37, "/": 0x38,
        ]
        map.merge(rest) { first, _ in first }
        return map
    }()

    private static let shifted: [Character: Character] = [
        "!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6", "&": "7", "*": "8", "(": "9", ")": "0",
        "_": "-", "+": "=", "{": "[", "}": "]", "|": "\\", ":": ";", "\"": "'", "~": "`", "<": ",", ">": ".",
        "?": "/",
    ]

    static func stroke(for character: Character) -> (usage: UInt32, shift: Bool)? {
        if let usage = unshifted[character] { return (usage, false) }
        if let base = shifted[character], let usage = unshifted[base] { return (usage, true) }
        if character.isUppercase, let lower = character.lowercased().first, let usage = unshifted[lower] {
            return (usage, true)
        }
        return nil
    }

    /// macOS virtual key codes (ANSI) to HID usages, for typing in the pane.
    static let fromKeyCode: [UInt16: UInt32] = [
        0x00: 0x04, 0x0b: 0x05, 0x08: 0x06, 0x02: 0x07, 0x0e: 0x08, 0x03: 0x09, 0x05: 0x0a, 0x04: 0x0b,
        0x22: 0x0c, 0x26: 0x0d, 0x28: 0x0e, 0x25: 0x0f, 0x2e: 0x10, 0x2d: 0x11, 0x1f: 0x12, 0x23: 0x13,
        0x0c: 0x14, 0x0f: 0x15, 0x01: 0x16, 0x11: 0x17, 0x20: 0x18, 0x09: 0x19, 0x0d: 0x1a, 0x07: 0x1b,
        0x10: 0x1c, 0x06: 0x1d, 0x12: 0x1e, 0x13: 0x1f, 0x14: 0x20, 0x15: 0x21, 0x17: 0x22, 0x16: 0x23,
        0x1a: 0x24, 0x1c: 0x25, 0x19: 0x26, 0x1d: 0x27, 0x24: 0x28, 0x4c: 0x28, 0x35: 0x29, 0x33: 0x2a,
        0x30: 0x2b, 0x31: 0x2c, 0x1b: 0x2d, 0x18: 0x2e, 0x21: 0x2f, 0x1e: 0x30, 0x2a: 0x31, 0x29: 0x33,
        0x27: 0x34, 0x32: 0x35, 0x2b: 0x36, 0x2f: 0x37, 0x2c: 0x38, 0x75: 0x4c, 0x7c: 0x4f, 0x7b: 0x50,
        0x7d: 0x51, 0x7e: 0x52, 0x73: 0x4a, 0x77: 0x4d, 0x74: 0x4b, 0x79: 0x4e,
    ]

    /// Modifier flags to the left-hand modifier usages.
    static let modifiers: [(flag: NSEvent.ModifierFlags, usage: UInt32)] = [
        (.control, 0xe0), (.shift, 0xe1), (.option, 0xe2),
    ]
}

// MARK: - The phone

/// Glass the live screen can be drawn on.
struct Glass {
    /// Its nodes. The Duo's inner screen is two: the half that stays and,
    /// below it in the tree, the half that folds.
    let nodes: [SCNNode]
    /// Its size in `pivot`'s units, the main screen being 1 tall.
    let size: CGSize

    func contains(_ node: SCNNode) -> Bool { nodes.contains { $0 === node } }
}

/// The iPhone Duo's hinge. Its left half turns about the hinge onto the
/// right; folded, the cover on the back of that half faces front.
struct Fold {
    /// Turn these about Y from 0 (open) to π (folded).
    let hinges: [SCNNode]
    /// Moves so the glass in use stays centred.
    let holder: SCNNode
    let cover: Glass
    let openPosition: SIMD3<Float>
    let foldedPosition: SIMD3<Float>
    let openSize: CGSize
    let foldedSize: CGSize
}

/// The device model, turned to face +Z with its screen
/// centred on the origin and 1 unit tall, and the screen mesh given UVs that
/// span the display, (0, 0) at its top left.
struct Phone {
    let scene: SCNScene
    /// The viewing angle stays independent of the iPad's orientation.
    let tilt: SCNNode
    /// Turns the body, glass and touch rings together about the screen normal.
    let pivot: SCNNode
    /// The main screen. In `pivot`'s space it spans ±width/2 across and
    /// ±0.5 up and down, at z = 0.
    var screen: Glass
    /// Shows the simulator. Glass not in use is `dark`.
    let material: SCNMaterial
    let dark: SCNMaterial
    /// The whole phone's size, screen heights.
    var size: CGSize
    /// Present on the iPhone Duo.
    let fold: Fold?

    /// A flat 2D screen with no chassis (`--2d` / `--flat`).
    static func flat(aspect: CGFloat = 9.0 / 20.0) -> Phone {
        let scene = SCNScene()
        let pivot = SCNNode()
        scene.rootNode.addChildNode(pivot)

        let material = SCNMaterial()
        material.lightingModel = .constant
        material.diffuse.contents = NSColor(white: 0.05, alpha: 1)
        material.diffuse.wrapS = .clamp
        material.diffuse.wrapT = .clamp

        let dark = SCNMaterial()
        dark.lightingModel = .constant
        dark.diffuse.contents = NSColor(white: 0.03, alpha: 1)

        let plane = SCNPlane(width: aspect, height: 1.0)
        plane.materials = [material]
        let node = SCNNode(geometry: plane)
        node.categoryBitMask = clickable
        pivot.addChildNode(node)

        let size = CGSize(width: aspect, height: 1.0)
        return Phone(
            scene: scene,
            tilt: pivot,
            pivot: pivot,
            screen: Glass(nodes: [node], size: size),
            material: material,
            dark: dark,
            size: size,
            fold: nil
        )
    }

    /// What leaf needs to know about one of its device models.
    struct Model {
        /// The screen's material.
        let screenMaterial: String
        /// Prefixes of the nodes that sit on the screen (the Dynamic
        /// Island), which are lifted just above it.
        var onScreen: [String] = []
        /// Which way the screen faces in its mesh's own space.
        var facing: Facing = .plusZ
        /// The file holds more than one phone (a showcase of front and
        /// back); every mesh beside the screen's phone is dropped.
        var showcase = false
        /// Materials of the clear cover glass over the screen. Clicks pass
        /// through it to the screen below.
        var coverGlass: [String] = []

        enum Facing { case plusZ, minusZ }
    }

    /// The category of every node a click can land on. Cover glass gets
    /// another, so hit tests that ask for this one skip it.
    static let clickable = 1
    static let clickThrough = 1 << 1

    /// leaf's models, by file name (Rust's `Body::model` picks one).
    static let models: [String: Model] = [
        "galaxy-s26-ultra.usdz": Model(screenMaterial: "Screen"),
        "ipad-pro.usdz": Model(screenMaterial: "screen"),
        "iphone.usdz": Model(screenMaterial: "COLOUR_Cherry_Screen", onScreen: ["Front_Cam", "Front_Sensor"]),
        "iphone-duo-open.usdz": Model(screenMaterial: "COLOUR_Cherry_Screen", onScreen: ["Front_Cam", "Front_Sensor"]),
        "iphone-17-pro-max.usdz": Model(screenMaterial: "_7ProMax_Screen", facing: .minusZ, coverGlass: ["_7ProMax_glass"]),
    ]
    /// The Duo's cover display, on the back of its left half.
    static let coverMaterial = "C_NS_Screen_Outer"
    /// The Duo's hinge line, in the model's own space: x = 0, z = this. Its
    /// open and folded models differ by half a turn about it.
    static let hingeZ: Float = 0.002584

    /// A surface's look: its base colour and how metal and rough it is.
    struct Finish {
        let red: CGFloat, green: CGFloat, blue: CGFloat
        let metalness: CGFloat, roughness: CGFloat

        static func gray(_ level: CGFloat, metalness: CGFloat, roughness: CGFloat) -> Finish {
            Finish(red: level, green: level, blue: level, metalness: metalness, roughness: roughness)
        }

        func apply(to material: SCNMaterial) {
            material.diffuse.contents = NSColor(srgbRed: red, green: green, blue: blue, alpha: 1)
            material.metalness.contents = metalness
            material.roughness.contents = roughness
        }
    }

    /// The Duo's black finish, by material. The model's bake kept only its
    /// sides' colour; every other body part came out the default near-white.
    static let duoFinish: [String: Finish] = {
        let black = Finish.gray(0.012, metalness: 0, roughness: 0.4)
        let backGlass = Finish(red: 0.028, green: 0.03, blue: 0.036, metalness: 0.15, roughness: 0.32)
        let frame = Finish(red: 0.06, green: 0.065, blue: 0.075, metalness: 1, roughness: 0.22)
        let darkMetal = Finish.gray(0.14, metalness: 1, roughness: 0.3)
        return [
            "BASE_Black_Front_Border": black,
            "BASE_Black_Plastic": black,
            "BASE_Black_Pure": black,
            "BASE_Glass_Black": black,
            "BASE_Cam_Edge_Black": black,
            "C_NS_Plastic": black,
            "C_NS_Antenna": Finish.gray(0.03, metalness: 0, roughness: 0.6),
            "C_NS_ButtonCap": frame,
            "C_NS_Side": frame,
            "C_NS_Side_001": frame,
            "C_NS_Side_Matte": Finish(red: 0.06, green: 0.065, blue: 0.075, metalness: 1, roughness: 0.4),
            "C_NS_Backpanel": backGlass,
            "C_NS_Backpanel_Inner": backGlass,
            "C_NS_Apple": Finish.gray(0.1, metalness: 1, roughness: 0.15),
            "BASE_Hinge": Finish.gray(0.04, metalness: 1, roughness: 0.35),
            "BASE_Grey": Finish.gray(0.08, metalness: 0, roughness: 0.8),
            "C_NS_BackCamSpeaker": black,
            "C_NS_BottomTopSpeaker": black,
            "C_NS_Screws": darkMetal,
            "C_NS_Screws_Aniso": darkMetal,
            "BASE_Flash_Base": darkMetal,
            "BASE_Copper": darkMetal,
        ]
    }()

    static func load(_ url: URL, foldable: Bool) -> Result<Phone, SimFailure> {
        guard let model = models[url.lastPathComponent] else {
            return .failure(SimFailure(message: "leaf doesn't know the device model \(url.lastPathComponent). Update leaf and run `leaf sim install`. If it persists, please report it."))
        }
        let screenMaterial = model.screenMaterial
        let scene: SCNScene
        do { scene = try SCNScene(url: url, options: nil) } catch {
            return .failure(SimFailure(message: "leaf's device model at \(url.path) couldn't be read (\(error.localizedDescription)). Run `leaf sim install` to download it again."))
        }
        if foldable {
            scene.rootNode.enumerateHierarchy { node, _ in
                for material in node.geometry?.materials ?? [] {
                    if let name = material.name, let finish = duoFinish[name] { finish.apply(to: material) }
                }
            }
        }
        let backward = model.facing == .minusZ
        guard let screen = node(in: scene, material: screenMaterial),
              let (width, height) = mapUVs(screen, mirrored: backward) else {
            return .failure(SimFailure(message: "leaf's device model at \(url.path) has no screen mesh (material \(screenMaterial)). Run `leaf sim install` to download it again."))
        }
        let (low, high) = screen.boundingBox
        let material = SCNMaterial()
        material.lightingModel = .constant
        if !model.coverGlass.isEmpty {
            // Only the cover glass is translucent. Draw the framebuffer behind it as opaque.
            material.blendMode = .replace
        }
        material.diffuse.contents = NSColor.black
        material.diffuse.mipFilter = .none
        material.diffuse.magnificationFilter = .linear
        material.diffuse.minificationFilter = .linear
        material.diffuse.wrapS = .clamp
        material.diffuse.wrapT = .clamp
        // Letterboxing: a mask in the glass's own UVs blacks out around the picture.
        material.multiply.contents = NSColor.white
        material.isDoubleSided = false
        let dark = SCNMaterial()
        dark.lightingModel = .constant
        dark.diffuse.contents = NSColor.black
        screen.geometry?.materials = [material]

        var cover: (node: SCNNode, width: Float, height: Float)?
        if foldable {
            guard let node = node(in: scene, material: coverMaterial),
                  let (width, height) = mapUVs(node, mirrored: true) else {
                return .failure(SimFailure(message: "leaf's iPhone Duo model at \(url.path) has no cover display (material \(coverMaterial)). Run `leaf sim install` to download it again."))
            }
            node.geometry?.materials = [dark]
            cover = (node, width, height)
        }

        if model.showcase { keepScreensPhone(scene, screen: screen) }
        scene.rootNode.enumerateHierarchy { node, _ in
            if node.geometry?.materials.contains(where: { model.coverGlass.contains($0.name ?? "") }) == true {
                node.categoryBitMask = clickThrough
            }
        }

        // The screen and the island share a depth; lift each a hair (in
        // screen heights, as the models' units differ) so the island stays
        // on top and nothing flickers.
        screen.simdLocalTranslate(by: SIMD3(0, 0, (backward ? -height : height) * 0.00006))
        scene.rootNode.enumerateHierarchy { node, _ in
            if let name = node.name, model.onScreen.contains(where: name.hasPrefix) {
                node.simdLocalTranslate(by: SIMD3(0, 0, height * 0.00013))
            }
        }

        let center = SIMD3<Float>(Float(low.x + high.x) / 2, Float(low.y + high.y) / 2, Float(high.z))
        var move = matrix_identity_float4x4
        move.columns.3 = SIMD4(-center, 1)
        let scale = simd_float4x4(diagonal: SIMD4(1 / height, 1 / height, 1 / height, 1))
        let holder = SCNNode()
        let worldToScreen = screen.simdWorldTransform.inverse
        for child in scene.rootNode.childNodes { holder.addChildNode(child) }
        // A screen facing -Z is turned half a turn about Y to face the camera.
        let toFront = backward ? simd_float4x4(simd_quatf(angle: .pi, axis: SIMD3(0, 1, 0))) : matrix_identity_float4x4
        holder.simdTransform = toFront * scale * move * worldToScreen
        let pivot = SCNNode()
        pivot.addChildNode(holder)
        let tilt = SCNNode()
        tilt.addChildNode(pivot)
        scene.rootNode.addChildNode(tilt)
        // Every mesh's box corners in `pivot`'s space. A node's own bounding
        // box doesn't follow its children's turns until a frame draws.
        func bodySize() -> CGSize {
            var low = SIMD2<Float>(repeating: .infinity), high = SIMD2<Float>(repeating: -.infinity)
            pivot.enumerateHierarchy { node, _ in
                guard node.geometry != nil else { return }
                let (a, b) = node.boundingBox
                for corner in 0..<8 {
                    let local = SIMD3<Float>(Float(corner & 1 == 0 ? a.x : b.x), Float(corner & 2 == 0 ? a.y : b.y),
                                             Float(corner & 4 == 0 ? a.z : b.z))
                    let point = pivot.simdConvertPosition(local, from: node)
                    low = simd_min(low, SIMD2(point.x, point.y))
                    high = simd_max(high, SIMD2(point.x, point.y))
                }
            }
            return low.x <= high.x ? CGSize(width: CGFloat(high.x - low.x), height: CGFloat(high.y - low.y)) : .zero
        }
        let main = Glass(nodes: [screen], size: CGSize(width: CGFloat(width / height), height: 1))

        guard let cover else {
            return .success(Phone(scene: scene, tilt: tilt, pivot: pivot, screen: main, material: material, dark: dark,
                                  size: bodySize(), fold: nil))
        }
        let (hinges, moved) = splitAtHinge(holder)
        let openSize = bodySize()
        let openPosition = holder.simdPosition
        for hinge in hinges { hinge.simdEulerAngles.y = .pi }
        let coverNode = moved[ObjectIdentifier(cover.node)] ?? cover.node
        let (coverLow, coverHigh) = coverNode.boundingBox
        let coverCenter = pivot.simdConvertPosition((SIMD3<Float>(coverLow) + SIMD3<Float>(coverHigh)) / 2, from: coverNode)
        let foldedSize = bodySize()
        for hinge in hinges { hinge.simdEulerAngles.y = 0 }
        let fold = Fold(hinges: hinges, holder: holder,
                        cover: Glass(nodes: [coverNode],
                                     size: CGSize(width: CGFloat(cover.width / height), height: CGFloat(cover.height / height))),
                        openPosition: openPosition, foldedPosition: openPosition - coverCenter,
                        openSize: openSize, foldedSize: foldedSize)
        let screenNodes = [screen] + (moved[ObjectIdentifier(screen)].map { [$0] } ?? [])
        return .success(Phone(scene: scene, tilt: tilt, pivot: pivot, screen: Glass(nodes: screenNodes, size: main.size),
                              material: material, dark: dark, size: openSize, fold: fold))
    }

    /// Drops every mesh that sits beside the screen's phone rather than
    /// within it: a showcase file's other phones.
    static func keepScreensPhone(_ scene: SCNScene, screen: SCNNode) {
        let (low, high) = screen.boundingBox
        let margin = Float(high.x - low.x) * 0.25
        let left = Float(low.x) - margin, right = Float(high.x) + margin
        var beside: [SCNNode] = []
        var screenAndAncestors: [SCNNode] = []
        var walk: SCNNode? = screen
        while let next = walk { screenAndAncestors.append(next); walk = next.parent }
        scene.rootNode.enumerateHierarchy { node, _ in
            guard node.geometry != nil, !screenAndAncestors.contains(where: { $0 === node }) else { return }
            let (a, b) = node.boundingBox
            let middle = screen.simdConvertPosition((SIMD3<Float>(a) + SIMD3<Float>(b)) / 2, from: node)
            if middle.x < left || middle.x > right { beside.append(node) }
        }
        for node in beside { node.removeFromParentNode() }
    }

    /// The first node drawn with `material`.
    static func node(in scene: SCNScene, material: String) -> SCNNode? {
        var found: SCNNode?
        scene.rootNode.enumerateHierarchy { node, stop in
            if node.geometry?.materials.contains(where: { $0.name == material }) == true {
                found = node
                stop.pointee = true
            }
        }
        return found
    }

    /// Gives `node`'s flat mesh UVs straight across it, from its own XY
    /// plane, (0, 0) at the top left; `mirrored` for glass that faces -Z.
    /// Returns its width and height, or nil for a mesh it can't read.
    static func mapUVs(_ node: SCNNode, mirrored: Bool) -> (Float, Float)? {
        guard let geometry = node.geometry, let vertices = geometry.sources(for: .vertex).first,
              vertices.usesFloatComponents, vertices.bytesPerComponent == 4, vertices.componentsPerVector >= 2 else { return nil }
        let (low, high) = node.boundingBox
        let width = Float(high.x - low.x), height = Float(high.y - low.y)
        guard width > 0, height > 0 else { return nil }
        var uvs: [SIMD2<Float>] = []
        uvs.reserveCapacity(vertices.vectorCount)
        vertices.data.withUnsafeBytes { raw in
            for index in 0..<vertices.vectorCount {
                let base = vertices.dataOffset + index * vertices.dataStride
                let x = raw.loadUnaligned(fromByteOffset: base, as: Float.self)
                let y = raw.loadUnaligned(fromByteOffset: base + 4, as: Float.self)
                let u = mirrored ? (Float(high.x) - x) / width : (x - Float(low.x)) / width
                uvs.append(SIMD2(u, (Float(high.y) - y) / height))
            }
        }
        let uvSource = SCNGeometrySource(data: uvs.withUnsafeBufferPointer { Data(buffer: $0) }, semantic: .texcoord,
                                         vectorCount: uvs.count, usesFloatComponents: true, componentsPerVector: 2,
                                         bytesPerComponent: 4, dataOffset: 0, dataStride: MemoryLayout<SIMD2<Float>>.stride)
        // The new UVs follow the positions' indices.
        let kept = geometry.sources.indices.filter { geometry.sources[$0].semantic != .texcoord }
        let channels = geometry.geometrySourceChannels.map { channels in
            kept.map { channels[$0] } + [channels[geometry.sources.firstIndex { $0 === vertices } ?? 0]]
        }
        let mapped = SCNGeometry(sources: kept.map { geometry.sources[$0] } + [uvSource], elements: geometry.elements,
                                 sourceChannels: channels)
        mapped.materials = geometry.materials
        node.geometry = mapped
        return (width, height)
    }

    /// Splits every mesh under `root` at the hinge: triangles left of it move
    /// onto a node that turns about the hinge line. Returns those turning
    /// nodes, and the node each split mesh's left half went to, by the
    /// original node.
    static func splitAtHinge(_ root: SCNNode) -> ([SCNNode], [ObjectIdentifier: SCNNode]) {
        var meshes: [SCNNode] = []
        root.enumerateHierarchy { node, _ in if node.geometry != nil { meshes.append(node) } }
        var hinges: [SCNNode] = []
        var moved: [ObjectIdentifier: SCNNode] = [:]
        for node in meshes {
            guard let geometry = node.geometry, let (points, channel) = positions(geometry) else { continue }
            var stay: [(SCNGeometryElement, SCNMaterial?)] = [], turn: [(SCNGeometryElement, SCNMaterial?)] = []
            // The halves share the vertex data, so each gets the box of the
            // corners it uses rather than the whole mesh's.
            var stayBox = Box(), turnBox = Box()
            for (index, part) in geometry.elements.enumerated() {
                let material = geometry.materials.isEmpty ? nil : geometry.materials[index % geometry.materials.count]
                guard part.primitiveType == .triangles, let triangles = Triangles(part) else {
                    stay.append((part, material))
                    stayBox.add(SIMD3<Float>(geometry.boundingBox.min))
                    stayBox.add(SIMD3<Float>(geometry.boundingBox.max))
                    continue
                }
                var left: [Int] = [], right: [Int] = []
                for triangle in 0..<triangles.count {
                    let corners = (0..<3).compactMap { corner -> SIMD3<Float>? in
                        let vertex = Int(triangles.index(triangle, corner, channel))
                        return vertex < points.count ? points[vertex] : nil
                    }
                    let middle = corners.reduce(Float(0)) { $0 + $1.x } / Float(max(corners.count, 1))
                    if middle < 0 {
                        left.append(triangle)
                        corners.forEach { turnBox.add($0) }
                    } else {
                        right.append(triangle)
                        corners.forEach { stayBox.add($0) }
                    }
                }
                if !right.isEmpty { stay.append((triangles.element(right), material)) }
                if !left.isEmpty { turn.append((triangles.element(left), material)) }
            }
            guard !turn.isEmpty else { continue }
            let flap = SCNNode(geometry: rebuilt(geometry, turn, turnBox))
            node.geometry = stay.isEmpty ? nil : rebuilt(geometry, stay, stayBox)
            let hinge = SCNNode()
            hinge.simdPosition = SIMD3(0, 0, hingeZ)
            flap.simdPosition = SIMD3(0, 0, -hingeZ)
            hinge.addChildNode(flap)
            node.addChildNode(hinge)
            hinges.append(hinge)
            moved[ObjectIdentifier(node)] = flap
        }
        return (hinges, moved)
    }

    /// A bounding box grown one point at a time.
    struct Box {
        var low = SIMD3<Float>(repeating: .infinity)
        var high = SIMD3<Float>(repeating: -.infinity)

        mutating func add(_ point: SIMD3<Float>) {
            low = simd_min(low, point)
            high = simd_max(high, point)
        }
    }

    private static func rebuilt(_ geometry: SCNGeometry, _ parts: [(SCNGeometryElement, SCNMaterial?)], _ box: Box) -> SCNGeometry {
        let result = SCNGeometry(sources: geometry.sources, elements: parts.map(\.0),
                                 sourceChannels: geometry.geometrySourceChannels)
        result.materials = parts.compactMap(\.1)
        if box.low.x <= box.high.x { result.boundingBox = (SCNVector3(box.low), SCNVector3(box.high)) }
        return result
    }

    /// Each vertex's position, and the index channel positions use; nil for
    /// a vertex format this can't read.
    private static func positions(_ geometry: SCNGeometry) -> ([SIMD3<Float>], Int)? {
        guard let vertices = geometry.sources(for: .vertex).first, vertices.usesFloatComponents,
              vertices.bytesPerComponent == 4, vertices.componentsPerVector >= 3 else { return nil }
        let channel = geometry.sources.firstIndex { $0 === vertices }
            .flatMap { index in geometry.geometrySourceChannels.map { $0[index].intValue } } ?? 0
        let points = vertices.data.withUnsafeBytes { raw in
            (0..<vertices.vectorCount).map { index -> SIMD3<Float> in
                let base = vertices.dataOffset + index * vertices.dataStride
                return SIMD3(raw.loadUnaligned(fromByteOffset: base, as: Float.self),
                             raw.loadUnaligned(fromByteOffset: base + 4, as: Float.self),
                             raw.loadUnaligned(fromByteOffset: base + 8, as: Float.self))
            }
        }
        return (points, channel)
    }
}

/// A triangle element's indices, one or more channels of them (positions,
/// normals and UVs can each have their own), interleaved per corner or not.
struct Triangles {
    let count: Int
    let channels: Int
    let interleaved: Bool
    /// Every index, widened, in the element's own order.
    let words: [UInt32]

    init?(_ element: SCNGeometryElement) {
        count = element.primitiveCount
        channels = max(1, element.indicesChannelCount)
        interleaved = element.hasInterleavedIndicesChannels
        let total = count * 3 * channels
        let size = element.bytesPerIndex
        guard [1, 2, 4].contains(size), element.data.count >= total * size else { return nil }
        words = element.data.withUnsafeBytes { raw in
            (0..<total).map { index -> UInt32 in
                switch size {
                case 1: return UInt32(raw.load(fromByteOffset: index, as: UInt8.self))
                case 2: return UInt32(raw.loadUnaligned(fromByteOffset: index * 2, as: UInt16.self))
                default: return raw.loadUnaligned(fromByteOffset: index * 4, as: UInt32.self)
                }
            }
        }
    }

    /// Where corner `corner` of `triangle`'s index in `channel` sits in `words`.
    private func offset(_ triangle: Int, _ corner: Int, _ channel: Int) -> Int {
        interleaved ? (triangle * 3 + corner) * channels + channel : channel * count * 3 + triangle * 3 + corner
    }

    func index(_ triangle: Int, _ corner: Int, _ channel: Int) -> UInt32 {
        words[offset(triangle, corner, min(channel, channels - 1))]
    }

    /// An element of just `triangles`, laid out like this one.
    func element(_ triangles: [Int]) -> SCNGeometryElement {
        var picked: [UInt32] = []
        picked.reserveCapacity(triangles.count * 3 * channels)
        if interleaved {
            for triangle in triangles {
                for corner in 0..<3 { for channel in 0..<channels { picked.append(index(triangle, corner, channel)) } }
            }
        } else {
            for channel in 0..<channels {
                for triangle in triangles { for corner in 0..<3 { picked.append(index(triangle, corner, channel)) } }
            }
        }
        return SCNGeometryElement(data: picked.withUnsafeBufferPointer { Data(buffer: $0) }, primitiveType: .triangles,
                                  primitiveCount: triangles.count, indicesChannelCount: channels,
                                  interleavedIndicesChannels: interleaved, bytesPerIndex: 4)
    }
}

/// The phone's turn and the camera's distance, eased toward their targets.
struct Orbit {
    var yaw: CGFloat = -0.32
    var pitch: CGFloat = 0.1
    var velocity = CGPoint.zero
    var zoom: CGFloat = 1
    var front = false
    var lastTouched = Date.distantPast

    static let pitchLimit: CGFloat = 1.25

    mutating func magnify(by factor: CGFloat) {
        zoom = min(3, max(0.5, zoom * factor))
    }

    mutating func turn(by delta: CGPoint) {
        yaw += delta.x
        pitch = min(max(pitch + delta.y, -Orbit.pitchLimit), Orbit.pitchLimit)
        lastTouched = Date()
    }
}

/// A screen turning in the hand, easing from its last angle to the new one.
struct Swing {
    static let duration: TimeInterval = 0.45
    /// Radians from upright at the start, counterclockwise.
    let from: CGFloat
    let start: TimeInterval

    /// Radians from upright at `time`; nil once it's there.
    func angle(at time: TimeInterval) -> CGFloat? {
        let t = CGFloat(max(0, time - start) / Swing.duration)
        guard t < 1 else { return nil }
        let eased = t < 0.5 ? 4 * t * t * t : 1 - pow(2 - 2 * t, 3) / 2
        return from * (1 - eased)
    }
}

/// The SceneKit view the phone is drawn in; it passes mouse and keys to the
/// simulator pane, which decides what they do.
final class PhoneView: SCNView {
    weak var owner: Simulator?

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) { owner?.mouseDown(event) }
    override func mouseDragged(with event: NSEvent) { owner?.mouseDragged(event) }
    override func mouseUp(with event: NSEvent) { owner?.mouseUp(event) }
    override func scrollWheel(with event: NSEvent) { owner?.scrolled(event) }
    override func magnify(with event: NSEvent) { owner?.magnified(event) }
    override func keyDown(with event: NSEvent) {
        if owner?.keyDown(event) != true { super.keyDown(with: event) }
    }
    override func keyUp(with event: NSEvent) {
        if owner?.keyUp(event) != true { super.keyUp(with: event) }
    }
    override func flagsChanged(with event: NSEvent) { owner?.flagsChanged(event) }

    override func resetCursorRects() {
        if owner?.marking == true { addCursorRect(bounds, cursor: .crosshair) }
    }
}

/// The rectangle being marked on the screen to ask about.
final class Marquee: NSView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func draw(_ dirtyRect: NSRect) {
        NSColor.controlAccentColor.withAlphaComponent(0.16).setFill()
        bounds.fill()
        NSColor.controlAccentColor.setStroke()
        let path = NSBezierPath(rect: bounds.insetBy(dx: 0.75, dy: 0.75))
        path.lineWidth = 1.5
        path.stroke()
    }
}

/// The body drawn around the simulator's screen.
enum Chassis {
    /// The single-screen iPhone.
    case phone
    /// The foldable iPhone Duo, folded or open.
    case duo(Pose)
    /// An iPad turns with its display.
    case tablet

    enum Pose { case folded, open }
}

/// The card at the bottom: the question about the screen, and what became of it.
final class AskCard: NSView {
    let field = NSTextField()
    let note = NSTextField(labelWithString: "")
    let send: ToolButton
    override var isFlipped: Bool { true }

    init(target: AnyObject, action: Selector) {
        send = ToolButton(symbol: "arrow.up.circle.fill", label: "Send", target: target, action: action)
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 12
        layer?.cornerCurve = .continuous
        layer?.borderWidth = 1
        layer?.shadowOpacity = 0.12
        layer?.shadowRadius = 14
        layer?.shadowOffset = CGSize(width: 0, height: -4)
        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = .systemFont(ofSize: 13)
        field.usesSingleLineMode = true
        field.cell?.isScrollable = true
        field.target = target
        field.action = action
        addSubview(field)
        send.image = NSImage(systemSymbolName: "arrow.up.circle.fill", accessibilityDescription: "Send")?
            .withSymbolConfiguration(.init(pointSize: 18, weight: .regular))
        addSubview(send)
        note.font = .systemFont(ofSize: 11)
        note.textColor = .secondaryLabelColor
        note.lineBreakMode = .byTruncatingTail
        addSubview(note)
        applyAppearance()
    }

    required init?(coder: NSCoder) { nil }

    func applyAppearance() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            layer?.borderColor = NSColor.labelColor.withAlphaComponent(0.1).cgColor
            layer?.shadowColor = NSColor.black.cgColor
        }
    }

    static let height: CGFloat = 10 + 26 + 4 + 16 + 10

    override func layout() {
        super.layout()
        field.frame = NSRect(x: 14, y: 14, width: max(0, bounds.width - 14 - 44), height: 18)
        send.frame = NSRect(x: bounds.width - 40, y: 9, width: 30, height: 28)
        note.frame = NSRect(x: 14, y: 10 + 26 + 4, width: max(0, bounds.width - 28), height: 16)
    }
}

// MARK: - Simulator pane

/// Reads the Rust gRPC client's framed RGBA output off the capture queue.
private final class AndroidFrameStream {
    struct Frame {
        let width: Int
        let height: Int
        let pixels: Data
    }

    private let process = Process()
    private let lifetime = Pipe()
    private let lock = NSLock()
    private var latest: Frame?
    private var receivedFrame = false
    private var ended = false
    private let deadline = ProcessInfo.processInfo.systemUptime + 4

    init(leaf: String, id: String) throws {
        let pipe = Pipe()
        process.executableURL = URL(fileURLWithPath: leaf)
        process.arguments = ["sim", "--android-frames", id]
        process.standardInput = lifetime
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        try process.run()
        DispatchQueue.global(qos: .userInteractive).async {
            self.read(pipe.fileHandleForReading)
        }
    }

    private func read(_ input: FileHandle) {
        defer {
            lock.lock()
            ended = true
            lock.unlock()
            try? input.close()
        }
        func readExactly(_ count: Int) -> Data? {
            var data = Data(count: count)
            let complete = data.withUnsafeMutableBytes { bytes -> Bool in
                guard let start = bytes.baseAddress else { return false }
                var offset = 0
                while offset < count {
                    let read = Darwin.read(input.fileDescriptor, start.advanced(by: offset), count - offset)
                    if read < 0 && errno == EINTR { continue }
                    guard read > 0 else { return false }
                    offset += read
                }
                return true
            }
            return complete ? data : nil
        }
        while let header = readExactly(8) {
            let (width, height) = header.withUnsafeBytes { bytes in
                (Int(UInt32(littleEndian: bytes.loadUnaligned(as: UInt32.self))),
                 Int(UInt32(littleEndian: bytes.loadUnaligned(fromByteOffset: 4, as: UInt32.self))))
            }
            guard (1...8192).contains(width), (1...8192).contains(height),
                  width * height <= 16 * 1024 * 1024,
                  let pixels = readExactly(width * height * 4) else { return }
            lock.lock()
            latest = Frame(width: width, height: height, pixels: pixels)
            receivedFrame = true
            lock.unlock()
        }
    }

    func take() -> (frame: Frame?, active: Bool, alive: Bool) {
        lock.lock()
        defer { lock.unlock() }
        let frame = latest
        latest = nil
        let alive = !ended && (receivedFrame || ProcessInfo.processInfo.systemUptime < deadline)
        return (frame, receivedFrame, alive)
    }

    func stop() {
        try? lifetime.fileHandleForWriting.close()
        if process.isRunning { process.terminate() }
    }
}

/// Android streams frames over gRPC and falls back to ADB capture.
/// The Rust driver also handles ADB input when there's no Leaf pane.
final class AndroidDisplay {
    let adb: String
    let serial: String
    let leaf: String
    let id: String
    let input = DispatchQueue(label: "leaf.sim.android.input", qos: .userInitiated)
    let frames = DispatchQueue(label: "leaf.sim.android.frames", qos: .userInteractive)
    var loadingFrame = false
    private let metal: MTLDevice?
    private let textures: MTKTextureLoader?
    // Owned by the capture queue; `scrcpyLock` lets `touch()` read `scrcpy` safely.
    private let scrcpyLock = NSLock()
    private var stream: AndroidFrameStream?
    private var scrcpy: ScrcpyFrameStream?
    private var triedStreaming = false
    private var triedScrcpy = false
    private var decorationDeadline: TimeInterval?
    private var nextDecorationCheck: TimeInterval = -.infinity
    private var lastADBFrameAt: TimeInterval = -.infinity
    private var lastFrame: MTLTexture?
    // Only the input queue reads or changes the shell.
    private var shell: Process?
    private var shellInput: FileHandle?
    private var touchStream: ScrcpyFrameStream?
    private var shellTouchSize: CGSize?

    init?(environment: [String: String], id: String) {
        guard let adb = environment["LEAF_SIM_ADB"], let serial = environment["LEAF_SIM_ANDROID_SERIAL"],
              let leaf = environment["LEAF_SIM_LEAF_EXE"] else { return nil }
        self.adb = adb
        self.serial = serial
        self.leaf = leaf
        self.id = id
        let device = MTLCreateSystemDefaultDevice()
        metal = device
        textures = device.map(MTKTextureLoader.init(device:))
    }

    private func run(_ executable: String, _ arguments: [String], input: Data? = nil) -> Data? {
        let process = Process()
        let output = Pipe()
        let request = input.map { _ in Pipe() }
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.standardInput = request ?? FileHandle.nullDevice
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            if let input, let writer = request?.fileHandleForWriting {
                defer { try? writer.close() }
                try writer.write(contentsOf: input)
            }
        } catch {
            if process.isRunning { process.terminate() }
            return nil
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return process.terminationStatus == 0 ? data : nil
    }

    func frame() -> MTLTexture? {
        let now = ProcessInfo.processInfo.systemUptime
        if !triedStreaming {
            if !id.hasPrefix("android-") {
                triedStreaming = true
            } else if now >= nextDecorationCheck {
                let deadline = decorationDeadline ?? now + 60
                decorationDeadline = deadline
                nextDecorationCheck = now + 1
                if now >= deadline {
                    triedStreaming = true
                } else if Self.makeScreenDecorationsTransparent(command: { run(adb, ["-s", serial, "shell", $0]) }) {
                    triedStreaming = true
                    stream = try? AndroidFrameStream(leaf: leaf, id: id)
                }
            }
        }
        if let stream {
            let (frame, active, alive) = stream.take()
            if let frame {
                lastFrame = frame.pixels.withUnsafeBytes {
                    texture(width: frame.width, height: frame.height, pixels: $0.baseAddress)
                }
                if lastFrame == nil {
                    stream.stop()
                    self.stream = nil
                }
            }
            if alive && active, let lastFrame { return lastFrame }
            if !alive {
                stream.stop()
                self.stream = nil
            }
        }
        // Start scrcpy-server for non-emulator ADB devices, or as a fast
        // fallback when an emulator wasn't booted with gRPC.
        if triedStreaming && stream == nil && !triedScrcpy {
            triedScrcpy = true
            if let metal {
                let started = ScrcpyFrameStream(adb: adb, serial: serial, metal: metal)
                scrcpyLock.lock()
                scrcpy = started
                scrcpyLock.unlock()
            }
        }
        if let scrcpy {
            let (tex, active, alive) = scrcpy.take()
            if let tex {
                lastFrame = tex
            }
            if alive && active, let lastFrame { return lastFrame }
            if !alive {
                scrcpy.stop()
                scrcpyLock.lock()
                self.scrcpy = nil
                scrcpyLock.unlock()
            }
        }
        if now - lastADBFrameAt < 0.1 { return lastFrame }
        lastADBFrameAt = now
        lastFrame = adbFrame()
        return lastFrame
    }

    private func adbFrame() -> MTLTexture? {
        if let data = run(adb, ["-s", serial, "exec-out", "screencap"]),
           let texture = rawTexture(data) { return texture }

        // Older or vendor images can return a different framebuffer format.
        guard let data = run(adb, ["-s", serial, "exec-out", "screencap", "-p"]),
              let src = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateImageAtIndex(src, 0, nil) else { return nil }
        return try? textures?.newTexture(cgImage: image, options: [.origin: MTKTextureLoader.Origin.topLeft])
    }

    private func rawTexture(_ data: Data) -> MTLTexture? {
        // AOSP screencap writes little-endian width, height, pixel format and
        // color space, then one tightly packed row at a time.
        guard data.count >= 12 else { return nil }
        return data.withUnsafeBytes { bytes in
            func header(_ offset: Int) -> Int {
                Int(UInt32(littleEndian: bytes.loadUnaligned(fromByteOffset: offset, as: UInt32.self)))
            }
            let width = header(0), height = header(4), format = header(8)
            guard width > 0, width <= 8192, height > 0, height <= 8192,
                  format == 1 || format == 2 else { return nil }
            let stride = width * 4
            let offset = data.count - stride * height
            guard offset == 12 || offset == 16 else { return nil }
            return texture(width: width, height: height, pixels: bytes.baseAddress?.advanced(by: offset))
        }
    }

    private func texture(width: Int, height: Int, pixels: UnsafeRawPointer?) -> MTLTexture? {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .rgba8Unorm_srgb, width: width, height: height, mipmapped: false)
        descriptor.usage = .shaderRead
        guard let texture = metal?.makeTexture(descriptor: descriptor), let pixels else { return nil }
        texture.replace(region: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0,
                        withBytes: pixels, bytesPerRow: width * 4)
        return texture
    }

    /// ADB capture omits the round-corner overlay. The gRPC stream includes
    /// it, so make it transparent before switching to gRPC. SystemUI may
    /// register the command after Android reports that boot is complete.
    static func makeScreenDecorationsTransparent(command: (String) -> Data?) -> Bool {
        guard let help = command("cmd statusbar screen-decor --help"),
              String(decoding: help, as: UTF8.self).contains("--color") else { return false }
        return command("cmd statusbar screen-decor --debug true --color '#00000000'") != nil
    }

    func booted() -> Bool {
        guard let state = run(adb, ["-s", serial, "shell", "getprop", "sys.boot_completed"]) else { return false }
        return String(decoding: state, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines) == "1"
    }

    func connected() -> Bool {
        guard let state = run(adb, ["-s", serial, "get-state"]) else { return false }
        return String(decoding: state, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines) == "device"
    }

    static func nativeDisplaySize(_ output: String, matching frameSize: CGSize) -> CGSize? {
        let lines = output.split(whereSeparator: \.isNewline)
        for prefix in ["Override size: ", "Physical size: "] {
            guard let line = lines.first(where: { $0.hasPrefix(prefix) }) else { continue }
            let dimensions = line.dropFirst(prefix.count).split(separator: "x")
            guard dimensions.count == 2, let width = Int(dimensions[0]), let height = Int(dimensions[1]),
                  width > 0, height > 0 else { continue }
            let rotated = (width > height) != (frameSize.width > frameSize.height)
            return rotated ? CGSize(width: height, height: width) : CGSize(width: width, height: height)
        }
        return nil
    }

    func displaySize(matching frameSize: CGSize) -> CGSize {
        guard let output = run(adb, ["-s", serial, "shell", "wm", "size"]) else { return frameSize }
        return Self.nativeDisplaySize(String(decoding: output, as: UTF8.self), matching: frameSize) ?? frameSize
    }

    static func touchPixels(_ point: CGPoint, size: CGSize) -> (x: Int, y: Int) {
        (min(Int(size.width) - 1, max(0, Int(point.x * size.width))),
         min(Int(size.height) - 1, max(0, Int(point.y * size.height))))
    }

    func touch(_ phase: String, at point: CGPoint, size: CGSize, failed: @escaping () -> Void) {
        input.async {
            // Keep the gesture on its original input path if scrcpy connects midway.
            if phase == "DOWN" {
                self.scrcpyLock.lock()
                let stream = self.scrcpy
                self.scrcpyLock.unlock()
                self.touchStream = stream
            }
            if let stream = self.touchStream {
                // scrcpy maps encoded video pixels to device coordinates on the server.
                let (x, y) = Self.touchPixels(point, size: size)
                if phase == "UP" { self.touchStream = nil }
                if stream.sendTouch(phase, x: x, y: y, width: Int(size.width), height: Int(size.height)) {
                    return
                }
                if phase != "DOWN" {
                    DispatchQueue.main.async { failed() }
                    return
                }
                self.touchStream = nil
            }
            self.touchThroughShell(phase, at: point, frameSize: size, failed: failed)
        }
    }

    private func touchThroughShell(_ phase: String, at point: CGPoint, frameSize: CGSize, failed: @escaping () -> Void) {
        if phase == "DOWN" || shellTouchSize == nil {
            shellTouchSize = displaySize(matching: frameSize)
        }
        let (x, y) = Self.touchPixels(point, size: shellTouchSize ?? frameSize)
        let line = Data("input motionevent \(phase) \(x) \(y)\n".utf8)
        if phase == "UP" { shellTouchSize = nil }
        for _ in 0..<2 {
            do {
                let writer = try touchShell()
                try writer.write(contentsOf: line)
                return
            } catch {
                closeShell()
            }
        }
        DispatchQueue.main.async(execute: failed)
    }

    private func touchShell() throws -> FileHandle {
        if let shell, shell.isRunning, let shellInput { return shellInput }
        closeShell()
        let process = Process()
        let pipe = Pipe()
        let writer = pipe.fileHandleForWriting
        // The transport can disappear between isRunning and write.
        _ = fcntl(writer.fileDescriptor, F_SETNOSIGPIPE, 1)
        process.executableURL = URL(fileURLWithPath: adb)
        process.arguments = ["-s", serial, "shell", "-T"]
        process.standardInput = pipe
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try process.run()
        shell = process
        shellInput = writer
        return writer
    }

    func stop() {
        input.async { self.closeShell() }
        frames.async {
            self.stream?.stop()
            self.stream = nil
            self.scrcpyLock.lock()
            let activeScrcpy = self.scrcpy
            self.scrcpy = nil
            self.scrcpyLock.unlock()
            activeScrcpy?.stop()
        }
    }

    private func closeShell() {
        try? shellInput?.close()
        shellInput = nil
        if let shell, shell.isRunning { shell.terminate() }
        shell = nil
    }

    // These requests are small enough to write before draining the reply.
    // Leaf's CLI sends an object, and the helper returns its answer unchanged.
    func drive(_ request: [String: Any]) -> [String: Any] {
        guard let data = try? JSONSerialization.data(withJSONObject: request),
              let reply = run(leaf, ["sim", "--android-drive", id], input: data),
              let decoded = (try? JSONSerialization.jsonObject(with: reply)) as? [String: Any] else {
            return Driver.failed("Leaf's Android driver stopped without answering.")
        }
        return decoded
    }
}

final class Simulator: PaneController, SCNSceneRendererDelegate, NSTextFieldDelegate {
    let udid: String
    let name: String
    let runtime: String
    let developerDir: String
    let android: AndroidDisplay?
    var androidSize: CGSize?
    var androidReady = false
    var androidFailedFrames = 0

    let bar = Bar()
    let titleLabel = NSTextField(labelWithString: "")
    let home: ToolButton
    let lock: ToolButton
    let turn: ToolButton
    let fold: ToolButton
    let rotate: ToolButton
    let ask: ToolButton
    let close: ToolButton
    let phoneView = PhoneView(frame: .zero, options: nil)
    let status = NSStackView()
    let spinner = NSProgressIndicator()
    let statusLabel = NSTextField(labelWithString: "")
    let marquee = Marquee()
    var askCard: AskCard!

    var terminalSurface: SimSurface?
    var phone: Phone?
    /// The body the screen is drawn on. The Duo starts folded, as its iOS does.
    var chassis: Chassis
    /// True while the Duo folds or opens; touches wait for it.
    var folding = false
    /// On the Duo: whether touches are routed to the screen shown. Each
    /// screen has its own digitizer, set up after it's shown; until then
    /// touches would land on the other one. Other iPhones are always routed.
    var routed = false
    var touchable: Bool { pose == nil || routed }
    var orbit = Orbit()
    var device: NSObject?
    var display: NSObject?
    /// Polls for surface swaps, when they can't be watched (`pollSurfaces`).
    var surfacePoll: Timer?
    /// The Duo's two screens, once both are up.
    var duoDisplays: (cover: NSObject, inner: NSObject)?
    /// The Duo's hinge helper's stdin, while it runs.
    var hingeInput: FileHandle?
    var lastHingeAngle: Double?
    var surface: IOSurface?
    /// Which way round iOS draws on the screen shown.
    var screenTurn = ScreenTurn.top
    /// How the iPad was last turned from here. iOS draws some apps another
    /// way round, so this can differ from `screenTurn`.
    var heldTurn: ScreenTurn?
    /// Counts leaf's turn requests, so only the latest one's answer counts.
    var rotation = 0
    /// Whether the latest turn request is still waiting for `devicectl`.
    var rotating = false
    /// The error the latest failed turn showed, to clear once a turn works.
    var rotationError: String?
    /// The swing into a new turn, while it lasts.
    var swing: Swing?
    var hid: HID?
    private var didShutDown = false
    private var shutdownMessage: String { "\(name) shut down. Close this pane and open the simulator again." }
    var bootedHere = false
    var server: ControlServer?
    private var claimingServer = false
    var dragging: Dragging = .none
    var heldModifiers: NSEvent.ModifierFlags = []

    // Asking the agent about the screen
    var marking = false
    var askShown = false
    var mark: CGRect?
    var markStart: CGPoint?
    /// Questions sent to leaf and not answered yet. leaf answers them one
    /// at a time, in order, so each reply belongs to the oldest of them.
    var unanswered = 0
    /// Counts openings of the Ask card; a reply or timer meant for an
    /// earlier opening leaves a newer one alone.
    var askOpening = 0
    /// The opening the newest question was sent from.
    var askedFrom: Int?
    /// Whether the open card's question is on its way.
    var asking: Bool { unanswered > 0 && askedFrom == askOpening }
    var agentName: String = {
        let name = ProcessInfo.processInfo.environment["LEAF_AGENT"] ?? ""
        return name.isEmpty ? "your agent" : name
    }()

    /// What a mouse drag that started in the pane is doing.
    enum Dragging {
        case none
        /// A finger on the screen, last at this point (fractions of the screen).
        case touch(CGPoint)
        /// Turning the phone, last at this window point.
        case turning(CGPoint)
        /// Marking part of the screen to ask about, from this view point.
        case marking(CGPoint)
    }

    static let barHeight: CGFloat = 40

    init(session: String, block: String, udid: String, name: String, runtime: String, developerDir: String) {
        self.udid = udid
        self.name = name
        self.runtime = runtime
        self.developerDir = developerDir
        android = AndroidDisplay(environment: ProcessInfo.processInfo.environment, id: udid)
        home = ToolButton(symbol: "house", label: "Home (⇧⌘H)", target: nil, action: #selector(Simulator.pressHome))
        lock = ToolButton(symbol: "lock", label: "Lock (⌘L)", target: nil, action: #selector(Simulator.pressLock))
        turn = ToolButton(symbol: "rotate.3d", label: "Face Front (⌘0)", target: nil, action: #selector(Simulator.toggleFront))
        fold = ToolButton(symbol: "book", label: "Expand iPhone Duo (⌘F)", target: nil, action: #selector(Simulator.toggleFold))
        rotate = ToolButton(symbol: "rotate.left", label: "Rotate Left (⌘←)", target: nil, action: #selector(Simulator.rotateLeft))
        ask = ToolButton(symbol: "text.bubble", label: "Ask", target: nil, action: #selector(Simulator.toggleAsk))
        close = ToolButton(symbol: "xmark", label: "Close Pane (⌘W)", target: nil, action: #selector(Simulator.closePane))
        let environment = ProcessInfo.processInfo.environment
        chassis = environment["LEAF_SIM_DUO"] == "1" ? .duo(.folded) : environment["LEAF_SIM_TABLET"] == "1" ? .tablet : .phone
        super.init(session: session, block: block)
        for button in [home, lock, turn, fold, rotate, ask, close] { button.target = self }
        askCard = AskCard(target: self, action: #selector(sendAsk))
        build()
    }

    // MARK: Building

    func build() {
        window.isReleasedWhenClosed = false
        window.isOpaque = false
        window.backgroundColor = .clear
        window.hasShadow = false
        window.level = .normal
        window.collectionBehavior = [.transient, .fullScreenAuxiliary, .ignoresCycle]
        window.title = "Leaf Simulator"
        window.animationBehavior = .none

        root.wantsLayer = true
        root.layer?.masksToBounds = true
        root.layer?.cornerCurve = .continuous
        window.contentView = root

        phoneView.owner = self
        phoneView.backgroundColor = .clear
        phoneView.antialiasingMode = .multisampling4X
        phoneView.autoenablesDefaultLighting = true
        phoneView.allowsCameraControl = false
        phoneView.rendersContinuously = true
        phoneView.preferredFramesPerSecond = NSScreen.main?.maximumFramesPerSecond ?? 60
        phoneView.delegate = self
        root.addSubview(phoneView)
        window.initialFirstResponder = phoneView

        marquee.isHidden = true
        root.addSubview(marquee)

        root.addSubview(bar)
        titleLabel.font = .systemFont(ofSize: 12.5, weight: .medium)
        titleLabel.textColor = .labelColor
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.stringValue = runtime.isEmpty ? name : "\(name) · \(runtime)"
        bar.addSubview(titleLabel)
        for button in [home, lock, turn, fold, rotate, ask, close] { bar.addSubview(button) }

        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isIndeterminate = true
        statusLabel.font = .systemFont(ofSize: 12)
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.lineBreakMode = .byTruncatingTail
        statusLabel.maximumNumberOfLines = 3
        status.orientation = .horizontal
        status.spacing = 8
        status.alignment = .centerY
        status.addArrangedSubview(spinner)
        status.addArrangedSubview(statusLabel)
        root.addSubview(status)

        askCard.isHidden = true
        askCard.field.delegate = self
        root.addSubview(askCard)
        nameAgent()

        NotificationCenter.default.addObserver(forName: NSView.frameDidChangeNotification, object: root, queue: .main) {
            [weak self] _ in self?.layout()
        }
        root.postsFrameChangedNotifications = true
        applyAppearance()
        DistributedNotificationCenter.default().addObserver(forName: NSNotification.Name("AppleInterfaceThemeChangedNotification"),
                                                            object: nil, queue: .main) { [weak self] _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { self?.applyAppearance() }
        }
        updateControls()
        layout()
    }

    override var focusTarget: NSView? { phoneView }

    override func closePane() {
        if let terminalSurface { terminalSurface.close() }
        else { super.closePane() }
    }

    /// Simulator shortcuts that stay here even when Rex binds them.
    static let reserved: Set<Chord> = Set([
        "cmd+w", "cmd+q", "shift+cmd+h", "cmd+l", "cmd+v", "cmd+0", "cmd+=", "shift+cmd++", "cmd+-", "cmd+f", "cmd+left", "shift+cmd+a",
    ].compactMap(Chord.init))

    override var reservedKeys: Set<Chord> { Simulator.reserved }

    override func applyAppearance() {
        root.effectiveAppearance.performAsCurrentDrawingAppearance {
            root.layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
        }
        bar.needsDisplay = true
        askCard.applyAppearance()
        terminalSurface?.chromeChanged()
    }

    func layout() {
        let width = root.bounds.width, height = root.bounds.height
        let barHeight = Simulator.barHeight
        bar.frame = NSRect(x: 0, y: height - barHeight, width: width, height: barHeight)
        let size: CGFloat = 28, top = (barHeight - size) / 2
        var x = width - 8 - size
        for button in [close, ask, rotate, fold, turn, lock, home] {
            let shown: Bool
            switch button {
            case fold: shown = pose != nil
            case rotate: shown = isTablet
            case turn: shown = !isTablet || !flat
            default: shown = true
            }
            button.isHidden = !shown
            guard shown else { continue }
            button.frame = NSRect(x: x, y: top, width: size, height: size)
            x -= size + 2
        }
        titleLabel.frame = NSRect(x: 14, y: (barHeight - 17) / 2, width: max(40, x - 14), height: 17)
        phoneView.frame = NSRect(x: 0, y: 0, width: width, height: max(0, height - barHeight))
        let cardWidth = max(0, min(520, width - 24))
        askCard.frame = NSRect(x: (width - cardWidth) / 2, y: 12, width: cardWidth, height: AskCard.height)
        let statusWidth = max(0, min(420, width - 32))
        let statusY: CGFloat = askShown ? 12 + AskCard.height + 10 : 16
        status.frame = NSRect(x: (width - statusWidth) / 2, y: statusY, width: statusWidth, height: 34)
        status.alignment = .centerY
        frameCamera()
        terminalSurface?.chromeChanged()
    }

    func updateControls() {
        let live = hid != nil || androidReady
        home.isEnabled = live
        lock.isEnabled = live
        rotate.isEnabled = canRotate
        ask.isEnabled = !didShutDown
        turn.isEnabled = !flat
        let frontSymbol = isTablet ? "ipad" : "iphone"
        turn.setSymbol(orbit.front ? "rotate.3d" : frontSymbol, label: orbit.front ? "Turn in 3D (⌘0)" : "Face Front (⌘0)")
        let open = pose == .open
        fold.setSymbol(open ? "book.closed" : "book",
                       label: open ? "Fold iPhone Duo (⌘F)" : "Expand iPhone Duo (⌘F)")
        fold.isEnabled = !didShutDown && (canFold || folding)
        ask.contentTintColor = askShown ? .controlAccentColor : (ask.isEnabled ? .secondaryLabelColor : .tertiaryLabelColor)
        terminalSurface?.chromeChanged()
    }

    func showStatus(_ text: String, busy: Bool) {
        status.alphaValue = 1
        statusLabel.stringValue = text
        statusLabel.textColor = busy ? .secondaryLabelColor : .labelColor
        spinner.isHidden = !busy
        if busy { spinner.startAnimation(nil) } else { spinner.stopAnimation(nil) }
        status.isHidden = text.isEmpty
        terminalSurface?.chromeChanged()
    }

    func fail(_ failure: SimFailure) {
        guard !didShutDown else { return }
        showStatus(failure.message, busy: false)
        statusLabel.textColor = .systemRed
    }

    // MARK: The phone

    /// The Duo's pose; nil on the iPhone.
    var pose: Chassis.Pose? {
        if case .duo(let pose) = chassis { return pose }
        return nil
    }

    var isTablet: Bool {
        if case .tablet = chassis { return true }
        return false
    }

    /// The glass the simulator is drawn on: the Duo's cover while it's folded.
    var glass: Glass? {
        guard let phone else { return nil }
        if pose == .folded, let fold = phone.fold { return fold.cover }
        return phone.screen
    }

    /// The whole body's size now, screen heights.
    var bodySize: CGSize {
        guard let phone else { return .zero }
        if flat || isTablet {
            // Include the iPad's aspect adjustment and turns part way round.
            let m = phone.pivot.transform
            return CGSize(width: phone.size.width * abs(m.m11) + phone.size.height * abs(m.m21),
                          height: phone.size.width * abs(m.m12) + phone.size.height * abs(m.m22))
        }
        guard let fold = phone.fold else { return phone.size }
        return pose == .folded ? fold.foldedSize : fold.openSize
    }

    /// A flat screen turns its texture. A 3D iPad turns the glass itself,
    /// leaving the framebuffer in its native coordinates. The Duo's inner screen
    /// is portrait in its framebuffer and held landscape, with the
    /// framebuffer's top along the picture's right.
    var glassTurn: ScreenTurn {
        if flat { return screenTurn }
        if isTablet { return .top }
        guard let glass, let surface else { return .top }
        return (surface.width < surface.height) != (glass.size.width < glass.size.height) ? .right : .top
    }

    /// How the framebuffer lies on a screenshot, whose pixels `leaf sim` uses.
    var screenshotTurn: ScreenTurn { pose == nil ? screenTurn : glassTurn }

    private var frameSize: CGSize? {
        if let androidSize { return androidSize }
        guard let surface else { return nil }
        return CGSize(width: surface.width, height: surface.height)
    }

    /// Where the picture sits on the glass, as fractions of it, after any
    /// turn. A picture of another shape than the glass is fitted in
    /// the middle with black beside it.
    var picture: CGRect {
        let whole = CGRect(x: 0, y: 0, width: 1, height: 1)
        guard !isTablet, let glass, let size = frameSize, size.width > 0, size.height > 0 else { return whole }
        let turned = glassTurn.size(size)
        let ratio = (turned.width / turned.height) / (glass.size.width / glass.size.height)
        if abs(ratio - 1) < 0.1 { return whole }
        if ratio < 1 { return CGRect(x: (1 - ratio) / 2, y: 0, width: ratio, height: 1) }
        return CGRect(x: 0, y: (1 - 1 / ratio) / 2, width: 1, height: 1 / ratio)
    }

    let flat = ProcessInfo.processInfo.environment["LEAF_SIM_FLAT"] == "1"

    /// Lights the glass in use and darkens the rest.
    func dressGlass(at time: TimeInterval = CACurrentMediaTime()) {
        if flat, var current = phone, let size = frameSize, size.width > 0, size.height > 0 {
            let turned = glassTurn.size(size)
            let aspect = turned.width / turned.height
            if abs(aspect - current.size.width) > 0.001,
               let plane = current.screen.nodes.first?.geometry as? SCNPlane {
                plane.width = aspect
                plane.height = 1.0
                let updated = CGSize(width: aspect, height: 1.0)
                current.screen = Glass(nodes: current.screen.nodes, size: updated)
                current.size = updated
                self.phone = current
            }
        }
        guard let phone, let live = glass else { return }
        if isTablet && !flat, let size = frameSize, size.width > 0, size.height > 0 {
            // One Pro body fits every iPad. Scale the bezel with the glass
            // so the live pixels stay square, even on the narrower mini.
            phone.pivot.simdScale.x = Float(size.width / size.height / live.size.width)
        }
        if flat || isTablet { swingScreen(at: time) }
        for glass in [phone.screen] + (phone.fold.map { [$0.cover] } ?? []) {
            let lit = glass.nodes.first === live.nodes.first
            for node in glass.nodes { node.geometry?.materials = [lit ? phone.material : phone.dark] }
        }
        let fit = picture
        let fitted = SCNMatrix4Mult(
            SCNMatrix4MakeTranslation(-fit.minX, -fit.minY, 0), SCNMatrix4MakeScale(1 / fit.width, 1 / fit.height, 1))
        phone.material.diffuse.contentsTransform = SCNMatrix4Mult(fitted, glassTurn.transform)
        guard fit != CGRect(x: 0, y: 0, width: 1, height: 1) else {
            phone.material.multiply.contents = NSColor.white
            return
        }
        let side: CGFloat = 512
        phone.material.multiply.contents = NSImage(size: NSSize(width: side, height: side), flipped: true) { rect in
            NSColor.black.setFill()
            rect.fill()
            NSColor.white.setFill()
            NSRect(x: fit.minX * side, y: fit.minY * side, width: fit.width * side, height: fit.height * side).fill()
            return true
        }
    }

    /// Which body to draw: the model `leaf sim install` downloaded, which
    /// leaf passes as LEAF_SIM_MODEL.
    func modelURL() -> URL? {
        guard let path = ProcessInfo.processInfo.environment["LEAF_SIM_MODEL"], !path.isEmpty else { return nil }
        return URL(fileURLWithPath: path)
    }

    func loadPhone() {
        let loaded: Result<Phone, SimFailure>
        if flat {
            loaded = .success(Phone.flat())
        } else if let url = modelURL() {
            loaded = Phone.load(url, foldable: pose != nil)
        } else {
            fail(SimFailure(message: "leaf didn't say which 3D device to draw. Run `leaf sim install`, then open the simulator again with `leaf sim open` (or pass `--2d`)."))
            return
        }
        switch loaded {
        case .success(let phone):
            self.phone = phone
            phoneView.scene = phone.scene
            let camera = SCNCamera()
            camera.fieldOfView = 26
            camera.zNear = 0.01
            camera.zFar = 100
            let cameraNode = SCNNode()
            cameraNode.camera = camera
            phone.scene.rootNode.addChildNode(cameraNode)
            phoneView.pointOfView = cameraNode
            if let fold = phone.fold, pose == .folded {
                for hinge in fold.hinges { hinge.simdEulerAngles.y = .pi }
                fold.holder.simdPosition = fold.foldedPosition
            }
            dressGlass()
            if let surface {
                show(surface)
            } else {
                pulseScreen()
            }
            frameCamera()
            applyOrbit(animated: false)
        case .failure(let failure):
            fail(failure)
        }
    }

    /// Folds or opens the Duo: its left half swings about the hinge, and
    /// iOS's hinge follows. Folded, the cover faces front; open, the inner
    /// screen does. Folding shut locks the phone, as on the device; a tap on
    /// the cover wakes it.
    @objc func toggleFold() {
        guard canFold, let pose, let phone, let fold = phone.fold else { return }
        let opening = pose == .folded
        if case .touch(let last) = dragging {
            hid?.touch(.up, at: last)
            dragging = .none
        }
        folding = true
        chassis = .duo(opening ? .open : .folded)
        updateControls()
        let duration: CGFloat = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? 0.05 : 0.9
        let from: Float = opening ? .pi : 0, to: Float = opening ? 0 : .pi
        let start = fold.holder.simdPosition, end = opening ? fold.openPosition : fold.foldedPosition
        var swapped = false
        let swing = SCNAction.customAction(duration: duration) { [weak self] _, elapsed in
            let t = Float(min(1, elapsed / duration))
            let eased = t < 0.5 ? 4 * t * t * t : 1 - pow(2 - 2 * t, 3) / 2
            for hinge in fold.hinges { hinge.simdEulerAngles.y = from + (to - from) * eased }
            fold.holder.simdPosition = start + (end - start) * eased
            // iOS's hinge follows the model's, so its own fold transition
            // plays in step.
            let degrees = Double(opening ? eased : 1 - eased) * 180
            DispatchQueue.main.async { self?.moveHinge(to: degrees, settled: false) }
            // Halfway, the glass that ends up in front takes the picture.
            if !swapped, eased >= 0.5 {
                swapped = true
                DispatchQueue.main.async {
                    self?.showDuoScreen()
                    self?.dressGlass()
                }
            }
        }
        phone.pivot.runAction(swing, forKey: "fold") { [weak self] in
            DispatchQueue.main.async {
                guard let self else { return }
                self.moveHinge(to: opening ? 180 : 0, settled: true)
                self.folding = false
                self.dressGlass()
                if let surface = self.surface { self.routeTouches(to: surface) }
            }
        }
        SCNTransaction.begin()
        SCNTransaction.animationDuration = Double(duration)
        SCNTransaction.animationTimingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        frameCamera()
        SCNTransaction.commit()
    }

    /// The dark screen breathes while the simulator starts.
    func pulseScreen() {
        guard let phone else { return }
        let period = 2.4
        let material = phone.material
        let pulse = SCNAction.customAction(duration: period) { _, elapsed in
            let phase = (1 - cos(Double(elapsed) / period * 2 * .pi)) / 2
            material.diffuse.contents = NSColor(white: 0.04 + 0.08 * phase, alpha: 1)
        }
        phone.pivot.runAction(.repeatForever(pulse), forKey: "loading")
    }

    /// Moves the camera back far enough that the whole phone fits, with room.
    func frameCamera() {
        guard phone != nil, let camera = phoneView.pointOfView, phoneView.bounds.width > 0, phoneView.bounds.height > 0 else { return }
        let aspect = phoneView.bounds.width / phoneView.bounds.height
        let tangent = tan(26 * CGFloat.pi / 180 / 2)
        let margin: CGFloat = flat ? 1.02 : 1.14
        let forHeight = bodySize.height * margin / (2 * tangent)
        let forWidth = bodySize.width * margin / (2 * tangent * aspect)
        let distance = max(forHeight, forWidth) / orbit.zoom
        camera.simdPosition = SIMD3(0, 0, Float(distance))
    }

    func applyOrbit(animated: Bool) {
        guard let phone, !flat else { return }
        SCNTransaction.begin()
        SCNTransaction.animationDuration = animated ? 0.45 : 0
        SCNTransaction.animationTimingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        phone.tilt.simdEulerAngles = SIMD3(Float(orbit.pitch), Float(orbit.yaw), 0)
        SCNTransaction.commit()
    }

    /// A flat screen finishes upright. A 3D iPad stays turned with iOS.
    func swingScreen(at time: TimeInterval) {
        guard let phone else { return }
        let angle = swing?.angle(at: time)
        let target = flat ? 0 : CGFloat(ScreenTurn.top.quarters(to: screenTurn)) * .pi / 2
        phone.pivot.simdEulerAngles.z = Float(target + (angle ?? 0))
        if angle == nil { self.swing = nil }
        frameCamera()
    }

    /// Idle sway and the coast after a flick at the pane's animation cadence.
    func animate() {
        // Nothing to draw while the pane is hidden.
        let nativeView = terminalSurface == nil && shown
        if phoneView.rendersContinuously != nativeView { phoneView.rendersContinuously = nativeView }
        guard phone != nil, nativeView || terminalSurface != nil else { return }
        if swing != nil { swingScreen(at: CACurrentMediaTime()) }
        if flat { return }
        if case .turning = dragging { return }
        let speed = hypot(orbit.velocity.x, orbit.velocity.y)
        if speed > 0.0004 {
            let step: CGFloat = terminalSurface == nil ? 1 : 0.5
            let drag = pow(0.93, step)
            orbit.turn(by: CGPoint(x: orbit.velocity.x * step, y: orbit.velocity.y * step))
            orbit.velocity = CGPoint(x: orbit.velocity.x * drag, y: orbit.velocity.y * drag)
            applyOrbit(animated: false)
            return
        }
        orbit.velocity = .zero
        guard terminalSurface == nil, !orbit.front, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion,
              Date().timeIntervalSince(orbit.lastTouched) > 2.5 else { return }
        let time = CACurrentMediaTime()
        phone?.tilt.simdEulerAngles = SIMD3(Float(orbit.pitch + 0.03 * sin(time * 0.5)),
                                             Float(orbit.yaw + 0.06 * sin(time * 0.37)), 0)
    }

    @objc func toggleFront() {
        guard !flat else { return }
        orbit.front.toggle()
        orbit.velocity = .zero
        if orbit.front {
            orbit.yaw = 0
            orbit.pitch = 0
        } else {
            orbit.yaw = -0.32
            orbit.pitch = 0.1
        }
        orbit.lastTouched = Date()
        applyOrbit(animated: true)
        updateControls()
    }

    var canRotate: Bool { isTablet && hid != nil && !didShutDown }

    /// Turns the iPad a quarter to the left, as Simulator.app does. The
    /// picture turns when iOS has (`turnChanged`).
    @objc func rotateLeft() {
        guard canRotate else { return }
        let wanted = (heldTurn ?? screenTurn).turnedLeft
        heldTurn = wanted
        rotation += 1
        rotating = true
        let request = rotation
        xcrun(["devicectl", "device", "orientation", "set", "--device", udid, wanted.deviceOrientation]) { [weak self] status, output in
            guard let self, request == self.rotation else { return }
            self.rotating = false
            guard status != 0 else {
                if let error = self.rotationError, self.statusLabel.stringValue == error { self.showStatus("", busy: false) }
                self.rotationError = nil
                return
            }
            self.heldTurn = nil
            let error = "\(self.name) didn't rotate: \(Simulator.lastLine(output) ?? "devicectl exited with \(status)"). Rotating needs an Xcode with `xcrun devicectl device orientation`; check with `xcodebuild -version` and update Xcode if it's missing."
            self.rotationError = error
            self.showStatus(error, busy: false)
        }
    }

    private func magnify(by factor: CGFloat) {
        orbit.magnify(by: factor)
        frameCamera()
    }

    @objc func zoomIn() { magnify(by: 1.15) }
    @objc func zoomOut() { magnify(by: 1 / 1.15) }

    @objc func validateMenuItem(_ item: NSMenuItem) -> Bool {
        if item.action == #selector(toggleFront) { return !flat }
        if item.action == #selector(rotateLeft) { return canRotate }
        guard item.action == #selector(toggleFold) else { return true }
        item.title = pose == .open ? "Fold iPhone Duo" : "Expand iPhone Duo"
        return canFold
    }

    /// Where `event` lands on the simulator's picture, as fractions from its
    /// top left; nil when it misses. `slide` keeps a finger that's already
    /// down on the screen even when the phone's body is in front.
    func screenPoint(_ event: NSEvent, slide: Bool) -> CGPoint? {
        guard let glass, let root = glass.nodes.first, !folding else { return nil }
        let point = phoneView.convert(event.locationInWindow, from: nil)
        var options: [SCNHitTestOption: Any] = [.ignoreHiddenNodes: true, .categoryBitMask: Phone.clickable]
        if slide {
            options[.rootNode] = root
        } else {
            options[.searchMode] = SCNHitTestSearchMode.closest.rawValue
        }
        let hits = terminalSurface?.hitTest(point, options: options) ?? phoneView.hitTest(point, options: options)
        guard let hit = hits.first, glass.contains(hit.node) else { return nil }
        // The UVs `Phone.mapUVs` gave the glass, (0, 0) at its top left, as stored.
        let uv = hit.textureCoordinates(withMappingChannel: 0)
        let fit = picture
        let across = (uv.x - fit.minX) / fit.width, down = (uv.y - fit.minY) / fit.height
        let at = glassTurn.framebuffer(CGPoint(x: across, y: down))
        if slide { return CGPoint(x: min(max(at.x, 0), 1), y: min(max(at.y, 0), 1)) }
        return (0...1).contains(at.x) && (0...1).contains(at.y) ? at : nil
    }

    // MARK: Mouse

    func mouseDown(_ event: NSEvent) {
        checkForShutdown()
        guard !didShutDown else { return }
        lastInputAt = Date()
        window.makeFirstResponder(phoneView)
        if marking {
            let point = phoneView.convert(event.locationInWindow, from: nil)
            dragging = .marking(point)
            markStart = screenPoint(event, slide: false)
            mark = nil
            marquee.isHidden = true
            return
        }
        if let point = screenPoint(event, slide: false) {
            if let android, androidReady, let size = androidSize {
                dragging = .touch(point)
                androidTouch(android, "DOWN", at: point, size: size)
                return
            }
            if let hid {
                // The Duo's screen changed and its touches aren't routed yet.
                guard touchable else { return }
                dragging = .touch(point)
                hid.touch(.down, at: point)
                return
            }
        }
        if flat {
            dragging = .none
            return
        }
        if event.clickCount == 2 {
            toggleFront()
            dragging = .none
            return
        }
        orbit.velocity = .zero
        dragging = .turning(event.locationInWindow)
    }

    func mouseDragged(_ event: NSEvent) {
        lastInputAt = Date()
        switch dragging {
        case .touch(let last):
            let point = screenPoint(event, slide: true) ?? last
            dragging = .touch(point)
            if let android, let size = androidSize { androidTouch(android, "MOVE", at: point, size: size) }
            else { hid?.touch(.moved, at: point) }
        case .turning(let last):
            guard !orbit.front else { return }
            let now = event.locationInWindow
            let delta = CGPoint(x: (now.x - last.x) * 0.008, y: -(now.y - last.y) * 0.008)
            orbit.turn(by: delta)
            orbit.velocity = delta
            applyOrbit(animated: false)
            dragging = .turning(now)
        case .marking(let start):
            let now = phoneView.convert(event.locationInWindow, from: nil)
            let rect = NSRect(x: min(start.x, now.x), y: min(start.y, now.y),
                              width: abs(now.x - start.x), height: abs(now.y - start.y))
            marquee.frame = phoneView.convert(rect, to: root)
            marquee.isHidden = rect.width < 4 || rect.height < 4
            marquee.needsDisplay = true
        case .none:
            break
        }
    }

    func mouseUp(_ event: NSEvent) {
        switch dragging {
        case .touch(let last):
            let point = screenPoint(event, slide: true) ?? last
            if let android, let size = androidSize { androidTouch(android, "UP", at: point, size: size) }
            else { hid?.touch(.up, at: point) }
        case .turning:
            orbit.lastTouched = Date()
        case .marking:
            if let start = markStart, let end = screenPoint(event, slide: true), !marquee.isHidden {
                mark = CGRect(x: min(start.x, end.x), y: min(start.y, end.y),
                              width: abs(end.x - start.x), height: abs(end.y - start.y))
            } else {
                mark = nil
                marquee.isHidden = true
            }
            markStart = nil
            updateAskNote()
            window.makeFirstResponder(askCard.field)
        case .none:
            break
        }
        dragging = .none
    }

    func cancelDrag() {
        if case .touch(let last) = dragging {
            if let android, let size = androidSize { androidTouch(android, "UP", at: last, size: size) }
            else { hid?.touch(.up, at: last) }
        }
        if case .marking = dragging {
            markStart = nil
            marquee.isHidden = true
        }
        dragging = .none
    }

    func scrolled(_ event: NSEvent) {
        scroll(dx: event.scrollingDeltaX, dy: event.scrollingDeltaY,
               precise: event.hasPreciseScrollingDeltas, turn: event.modifierFlags.contains(.option))
    }

    func scroll(dx: CGFloat, dy: CGFloat, precise: Bool, turn: Bool) {
        if !turn {
            let scale: CGFloat = precise ? 0.01 : 0.14
            magnify(by: exp(dy * scale))
            return
        }
        guard !orbit.front else { return }
        let scale: CGFloat = precise ? 0.004 : 0.04
        orbit.turn(by: CGPoint(x: -dx * scale, y: -dy * scale))
        orbit.velocity = .zero
        applyOrbit(animated: false)
    }

    func magnified(_ event: NSEvent) {
        magnify(by: 1 + event.magnification)
    }

    // MARK: Keys

    /// Typing goes to the simulator; command shortcuts stay with the menus.
    func keyDown(_ event: NSEvent) -> Bool {
        lastInputAt = Date()
        guard !event.modifierFlags.contains(.command) else { return false }
        if android != nil { return androidKey(event) }
        guard let hid, let usage = Keys.fromKeyCode[event.keyCode] else { return false }
        hid.key(usage, down: true)
        return true
    }

    func keyUp(_ event: NSEvent) -> Bool {
        guard !event.modifierFlags.contains(.command), let hid,
              let usage = Keys.fromKeyCode[event.keyCode] else { return false }
        hid.key(usage, down: false)
        return true
    }

    func flagsChanged(_ event: NSEvent) {
        guard let hid else { return }
        let flags = event.modifierFlags
        for (flag, usage) in Keys.modifiers where flags.contains(flag) != heldModifiers.contains(flag) {
            hid.key(usage, down: flags.contains(flag))
        }
        heldModifiers = flags.intersection([.control, .shift, .option])
    }

    private static let androidKeys: [UInt16: String] = [
        36: "enter", 48: "tab", 51: "backspace", 53: "escape", 76: "enter",
        115: "home", 116: "pageup", 117: "forwarddelete", 119: "end", 121: "pagedown",
        123: "left", 124: "right", 125: "down", 126: "up",
    ]

    private func androidKey(_ event: NSEvent) -> Bool {
        guard androidReady else { return false }
        let flags = event.modifierFlags
        let modified = flags.contains(.control) || flags.contains(.option)
        let code = Self.androidKeys[event.keyCode]
        if code != nil || modified {
            guard let key = code ?? event.charactersIgnoringModifiers, !key.isEmpty else { return false }
            var chord: [String] = []
            if flags.contains(.control) { chord.append("ctrl") }
            if flags.contains(.option) { chord.append("alt") }
            if flags.contains(.shift) { chord.append("shift") }
            chord.append(key)
            androidAction(["key": ["name": chord.joined(separator: "+")]])
        } else {
            guard let text = event.characters, !text.isEmpty else { return false }
            androidAction(["type": ["text": text]])
        }
        return true
    }

    private func androidTouch(_ android: AndroidDisplay, _ phase: String, at point: CGPoint, size: CGSize) {
        android.touch(phase, at: point, size: size) { [weak self] in
            self?.showStatus("Android stopped receiving touches. Wait for it to reconnect and try again.", busy: false)
        }
    }

    private func androidAction(_ request: [String: Any]) {
        guard let android, androidReady else { return }
        android.input.async { [weak self] in
            let reply = android.drive(request)
            if let failure = reply["failed"] as? [String: String], let message = failure["message"] {
                DispatchQueue.main.async { [weak self] in self?.showStatus(message, busy: false) }
            }
        }
    }

    @objc func pressHome() {
        if android != nil { androidAction(["button": ["name": "home"]]) }
        else { hidAsync { $0.press(.home) } }
    }

    @objc func pressLock() {
        if android != nil { androidAction(["button": ["name": "lock"]]) }
        else { hidAsync { $0.press(.lock) } }
    }

    @objc func pressBack() { androidAction(["button": ["name": "back"]]) }
    @objc func pressRecents() { androidAction(["button": ["name": "recents"]]) }

    /// Pastes the clipboard's text by typing it.
    @objc func paste() {
        // While a question is typed, Paste is the field's, not the phone's.
        if let editor = window.firstResponder as? NSTextView, editor.isFieldEditor {
            editor.paste(nil)
            return
        }
        guard let text = NSPasteboard.general.string(forType: .string), !text.isEmpty else { return }
        typeOnDevice(text)
    }

    func pasteText(_ text: String) {
        guard !text.isEmpty else { return }
        if askShown {
            if let editor = askCard.field.currentEditor() as? NSTextView {
                editor.insertText(text, replacementRange: editor.selectedRange())
            } else {
                askCard.field.stringValue += text
            }
        } else {
            typeOnDevice(text)
        }
    }

    private func typeOnDevice(_ text: String) {
        if android != nil { androidAction(["type": ["text": text]]) }
        else { hidAsync { $0.type(text) } }
    }

    func terminalKey(_ name: String, text: String, mods: [String]) {
        lastInputAt = Date()
        let key = name.isEmpty ? text : name
        guard !key.isEmpty else { return }
        if android != nil {
            if name.isEmpty && mods.allSatisfy({ $0 == "shift" }) {
                let typed = mods.contains("shift") ? text.uppercased() : text
                androidAction(["type": ["text": typed]])
            } else {
                androidAction(["key": ["name": (mods + [key]).joined(separator: "+")]])
            }
        } else {
            hidAsync { _ = Driver.press(key: (mods + [key]).joined(separator: "+"), hid: $0) }
        }
    }

    private let keyboard = DispatchQueue(label: "leaf.sim.keys", qos: .userInitiated)

    func hidAsync(_ work: @escaping (HID) -> Void) {
        guard let hid else { return }
        keyboard.async { work(hid) }
    }

    // MARK: Starting the simulator

    private func bootAndroid(_ android: AndroidDisplay) {
        startServer()
        showStatus("Starting \(name)…", busy: true)
        let start = Date()
        var lastBootPoll: TimeInterval = -.infinity
        let rate = terminalSurface == nil ? 60.0 : 120.0
        surfacePoll = Timer.scheduledTimer(withTimeInterval: 1.0 / rate, repeats: true) { [weak self] _ in
            guard let self, !android.loadingFrame else { return }
            let ready = self.androidReady
            if !ready {
                let now = ProcessInfo.processInfo.systemUptime
                guard now - lastBootPoll >= 0.1 else { return }
                lastBootPoll = now
            }
            android.loadingFrame = true
            let shouldCheckBoot = !ready && Date().timeIntervalSince(start) < 180
            android.frames.async { [weak self] in
                let booted = ready || (shouldCheckBoot && android.booted())
                let texture = booted ? android.frame() : nil
                let disconnected = booted && texture == nil && !android.connected()
                DispatchQueue.main.async { [weak self] in
                    android.loadingFrame = false
                    guard let self else { return }
                    if let texture, let phone = self.phone {
                        let size = CGSize(width: texture.width, height: texture.height)
                        let changed = self.androidSize != size
                        self.androidSize = size
                        self.androidFailedFrames = 0
                        if (phone.material.diffuse.contents as? MTLTexture) !== texture {
                            phone.pivot.removeAction(forKey: "loading")
                            phone.material.diffuse.contents = texture
                        }
                        if changed { self.dressGlass() }
                        if !self.androidReady {
                            self.androidReady = true
                            self.updateControls()
                            self.fadeStatus()
                        }
                    } else if disconnected || !shouldCheckBoot && !ready {
                        self.androidFailedFrames += 1
                        if self.androidFailedFrames >= 3 {
                            self.androidReady = false
                            self.didShutDown = true
                            self.surfacePoll?.invalidate()
                            self.phone?.pivot.removeAction(forKey: "loading")
                            self.phone?.material.diffuse.contents = NSColor.black
                            if self.askShown { self.closeAsk() }
                            self.updateControls()
                            self.showStatus(disconnected ? self.shutdownMessage : "\(self.name) did not finish starting.", busy: false)
                        }
                    } else {
                        self.androidFailedFrames = 0
                    }
                }
            }
        }
    }

    func boot() {
        showStatus("Starting \(name)…", busy: true)
        let developerDir = developerDir, udid = udid, name = name, owner = ownerFile
        DispatchQueue.global(qos: .userInitiated).async {
            let result = CoreSim.deviceSet(developerDir: developerDir).flatMap { set -> Result<(NSObject, NSObject), SimFailure> in
                guard let device = CoreSim.device(udid, in: set) else {
                    return .failure(SimFailure(message: "No simulator with id \(udid) is installed. Pick another with Leaf: Open Simulator…, or list them with `leaf sim list`."))
                }
                return .success((set, device))
            }.flatMap { found -> Result<(NSObject, NSObject), SimFailure> in
                // The device's lock is waited for here, off the main thread:
                // a closed pane's guardian may be shutting it down. `started`
                // reads its state and claims it while it's held.
                guard let owner, !BootOwner.lock(owner, wait: 60) else { return .success(found) }
                return .failure(SimFailure(message: "Another leaf pane is still shutting \(name) down. Wait a moment, then open it again."))
            }
            DispatchQueue.main.async {
                switch result {
                case .failure(let failure): self.fail(failure)
                case .success(let (_, device)): self.started(device)
                }
            }
        }
    }

    func started(_ device: NSObject) {
        self.device = device
        // `boot` took the device's lock: held while the state is read and the
        // device claimed, so a gone pane's guardian can't shut it down in
        // between. One already shutting it down finished first, so the state
        // read here is fresh.
        defer { if let owner = ownerFile { BootOwner.unlock(owner) } }
        let state = CoreSim.object(device, "stateString") as? String
        let booted = state == "Booted"
        // Booted, but by a leaf pane that's gone (with no other viewer panes
        // left): still leaf's to shut down. The Duo is shut down with its pane
        // however it was booted: it's heavy, and nothing but leaf drives its
        // cover.
        let orphaned = BootOwner.orphaned(ownerFile)
        if let owner = ownerFile { BootOwner.joinViewer(owner, pid: getpid()) }
        bootedHere = !booted || orphaned || pose != nil
        if bootedHere, !guardShutdown() {
            bootedHere = false
            // Nothing would shut a device booted now down again.
            if !booted {
                fail(SimFailure(message: "leaf couldn't start the helper that shuts \(name) down when this pane closes, so it didn't boot it. Boot it with `xcrun simctl boot \(udid)` (it then stays on after the pane closes) and open it again."))
                return
            }
        }
        if !booted {
            showStatus("Booting \(name)…", busy: true)
            simctl(["boot", udid]) { [weak self] status, output in
                guard let self else { return }
                // "Unable to boot device in current state: Booted" is fine.
                if status != 0 && !output.contains("current state: Booted") {
                    self.bootedHere = false
                    if let owner = self.ownerFile { BootOwner.release(owner) }
                    self.fail(SimFailure(message: "\(self.name) didn't boot: \(Simulator.lastLine(output) ?? "simctl exited with \(status)"). Try `xcrun simctl boot \(self.udid)` in a terminal to see more."))
                    return
                }
                self.followBoot()
                self.attachDisplay(tries: 0)
            }
        } else {
            followBoot()
            attachDisplay(tries: 0)
        }
    }

    /// Shows what `simctl bootstatus` reports until the device is ready.
    func followBoot() {
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/bin/xcrun")
        task.arguments = ["simctl", "bootstatus", udid]
        task.environment = simctlEnvironment()
        let pipe = Pipe()
        task.standardOutput = pipe
        task.standardError = pipe
        var pending = Data()
        pipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            if chunk.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            pending.append(chunk)
            var latest: String?
            while let end = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = String(decoding: pending[pending.startIndex..<end], as: UTF8.self)
                pending.removeSubrange(pending.startIndex...end)
                if let step = Simulator.bootStep(line) { latest = step }
            }
            if let latest {
                DispatchQueue.main.async {
                    self?.lastBootLine = latest
                    self?.bootProgress(latest)
                }
            }
        }
        task.terminationHandler = { [weak self] finished in
            DispatchQueue.main.async { self?.bootFinished(finished.terminationStatus) }
        }
        do { try task.run() } catch {
            bootFinished(0)
        }
    }

    /// A `bootstatus` line worth showing, cleaned up; nil for noise.
    static func bootStep(_ line: String) -> String? {
        let text = line.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !text.hasPrefix("Monitoring boot status"), !text.contains("<private>") else { return nil }
        if text.hasPrefix("Waiting on ") { return String(text.dropFirst("Waiting on ".count)) }
        if text.hasPrefix("Device already booted") { return nil }
        if text.hasPrefix("Finished") { return nil }
        return text
    }

    func bootProgress(_ step: String) {
        guard !booted, !didShutDown else { return }
        showStatus("Booting \(name): \(step)…", busy: true)
    }

    var booted = false
    /// `bootstatus`'s last line, for when it fails.
    var lastBootLine: String?
    /// True after `bootstatus` failed before the screen appeared.
    var bootFailed = false

    /// `bootstatus` exited. A failure there isn't always fatal (it reports
    /// "Data Migration Failed" on devices that then run fine), so it only
    /// counts while the screen hasn't appeared; `attachDisplay` clears it
    /// if the screen comes after all.
    func bootFinished(_ status: Int32) {
        guard !didShutDown else { return }
        booted = true
        if display == nil, status != 0 {
            bootFailed = true
            let why = lastBootLine.map { " (\($0))" } ?? ""
            fail(SimFailure(message: "\(name) didn't finish booting\(why). leaf keeps waiting for its screen; if it doesn't come, close the pane, run `xcrun simctl shutdown \(udid)`, and open the simulator again."))
        } else if display == nil {
            showStatus("Connecting to the screen…", busy: true)
        } else {
            fadeStatus()
        }
    }

    /// Fades the boot progress out once the screen is live; a message that
    /// isn't progress (a failure) stays.
    func fadeStatus() {
        guard !spinner.isHidden else { return }
        if let terminalSurface {
            status.isHidden = true
            spinner.stopAnimation(nil)
            terminalSurface.chromeChanged()
            return
        }
        NSAnimationContext.runAnimationGroup({ context in
            context.duration = 0.3
            status.animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            guard let self else { return }
            if self.hid != nil || self.androidReady { self.status.isHidden = true }
            self.status.alphaValue = 1
        })
    }

    /// Waits for the display to appear (it does early in the boot, so the
    /// boot animation shows), then puts it on the phone. The Duo has two:
    /// its cover, the smaller, and its inner screen; both are wanted (or
    /// after a few seconds, whichever came), and its hinge starts folded.
    func attachDisplay(tries: Int) {
        guard let device else { return }
        let screens = CoreSim.builtInDisplays(of: device).compactMap { display in
            CoreSim.surface(of: display).map { (display: display, surface: $0) }
        }
        let wanted = pose != nil && tries < 50 ? 2 : 1
        guard screens.count >= wanted,
              let (display, surface) = screens.min(by: { $0.surface.width * $0.surface.height < $1.surface.width * $1.surface.height }) else {
            if tries > 300 {
                fail(SimFailure(message: "\(name) booted, but its screen never appeared. Close this pane and open the simulator again; if it keeps happening, `xcrun simctl shutdown \(udid)` resets it."))
                return
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { [weak self] in self?.attachDisplay(tries: tries + 1) }
            return
        }
        self.display = display
        screenTurn = CoreSim.turn(of: display)
        show(surface)
        if pose != nil, screens.count >= 2,
           let inner = screens.max(by: { $0.surface.width * $0.surface.height < $1.surface.width * $1.surface.height }) {
            duoDisplays = (cover: display, inner: inner.display)
        }
        var watched = true
        for watchedDisplay in duoDisplays.map({ [$0.cover, $0.inner] }) ?? [display] {
            watched = CoreSim.watchSurfaces(of: watchedDisplay) { [weak self] in
                DispatchQueue.main.async { self?.surfaceChanged() }
            } && watched
            watched = CoreSim.watchProperties(of: watchedDisplay) { [weak self] in
                DispatchQueue.main.async { self?.turnChanged() }
            } && watched
        }
        if !watched { pollSurfaces() }
        if pose != nil {
            startHinge()
            // Opened before the screens were up: catch up.
            showDuoScreen()
        }
        switch HID.connect(to: device) {
        case .success(let hid):
            self.hid = hid
            if let shown = self.surface { routeTouches(to: shown) }
            startServer()
        case .failure(let failure):
            fail(failure)
        }
        updateControls()
        if bootFailed, hid != nil {
            // bootstatus gave up, but the screen came: it was a false alarm.
            bootFailed = false
            status.isHidden = true
            statusLabel.textColor = .labelColor
            terminalSurface?.chromeChanged()
        } else if booted {
            fadeStatus()
        }
    }

    func surfaceChanged() {
        guard let display, let latest = CoreSim.surface(of: display), latest !== surface else { return }
        show(latest)
        // A swapped surface can mean a restarted display server, with new IDs.
        routeTouches(to: latest)
    }

    /// iOS may have turned what it draws: leaf's button, another program or an
    /// app that only runs one way round.
    func turnChanged() {
        guard let display else { return }
        let turn = CoreSim.turn(of: display)
        guard turn != screenTurn else { return }
        // A turn leaf didn't ask for, with none of its own in flight, came
        // from another program, so the iPad is held that way now. An app
        // that only runs one way round doesn't turn at all, so `heldTurn`
        // still differs from `screenTurn` for it.
        if let heldTurn, turn != heldTurn, !rotating { self.heldTurn = nil }
        swing(to: turn)
    }

    /// Continue a turn from the current angle, even if another turn just started.
    func swing(to turn: ScreenTurn, at time: TimeInterval = CACurrentMediaTime()) {
        let quarters = screenTurn.quarters(to: turn)
        screenTurn = turn
        if (flat || isTablet), !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            let left = swing?.angle(at: time) ?? 0
            swing = Swing(from: left - CGFloat(quarters) * .pi / 2, start: time)
        } else {
            swing = nil
        }
        dressGlass(at: time)
        terminalSurface?.chromeChanged()
    }

    /// Shows the Duo's screen that faces front: the inner one open, the
    /// cover folded.
    func showDuoScreen() {
        guard !didShutDown else { return }
        if duoDisplays == nil { findDuoDisplays() }
        guard let pose else { return }
        guard let duoDisplays else {
            // The inner screen isn't up yet: look again until it is, or
            // the phone is folded, when the cover will do.
            if pose == .open {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in self?.showDuoScreen() }
            }
            return
        }
        let wanted = pose == .open ? duoDisplays.inner : duoDisplays.cover
        guard wanted !== display else { return }
        display = wanted
        if let latest = CoreSim.surface(of: wanted) {
            show(latest)
            // Mid-fold, the fold's end routes touches; found late, route now.
            if !folding { routeTouches(to: latest) }
        }
    }

    /// Looks again for the Duo's two screens, when the inner one wasn't up
    /// in time for `attachDisplay`, and watches the one that's new.
    func findDuoDisplays() {
        guard pose != nil, let device else { return }
        let screens = CoreSim.builtInDisplays(of: device).compactMap { display in
            CoreSim.surface(of: display).map { (display: display, area: $0.width * $0.height) }
        }
        guard screens.count >= 2,
              let cover = screens.min(by: { $0.area < $1.area }),
              let inner = screens.max(by: { $0.area < $1.area }) else { return }
        duoDisplays = (cover: cover.display, inner: inner.display)
        for found in [cover.display, inner.display] where found !== display {
            let watched = CoreSim.watchSurfaces(of: found) { [weak self] in
                DispatchQueue.main.async { self?.surfaceChanged() }
            }
            if !watched { pollSurfaces() }
        }
    }

    /// Checks the shown screen's surface and turn twice a second, for a
    /// display that can't be watched. One timer serves every display, as
    /// `surfaceChanged` and `turnChanged` read whichever is shown.
    func pollSurfaces() {
        guard surfacePoll == nil else { return }
        surfacePoll = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            self?.surfaceChanged()
            self?.turnChanged()
        }
    }

    /// Starts the hinge helper inside the Duo (src/duo-hinge.m), which tells
    /// iOS where the hinge is, and folds it to match the phone.
    /// The Duo's hinge helper beside this one; nil when this leaf was built
    /// without it, and iOS can't leave the cover screen.
    static let hingeHelper: URL? = {
        guard let helper = Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("leaf-duo-hinge"),
              let size = (try? FileManager.default.attributesOfItem(atPath: helper.path))?[.size] as? Int, size > 0 else { return nil }
        return helper
    }()

    /// Whether the Duo can open now: iOS's hinge has to move with the
    /// model, or the pane would show the inner screen iOS isn't using.
    /// Folding an open one is always allowed.
    var canFold: Bool { !flat && !didShutDown && pose != nil && !folding && (pose == .open || Simulator.hingeHelper != nil) }

    func startHinge() {
        guard hingeInput == nil, let pose else { return }
        guard let helper = Simulator.hingeHelper else {
            fail(SimFailure(message: "This leaf was built without the iPhone Duo's hinge helper (the iOS Simulator SDK wasn't available), so \(name)'s iOS stays on its cover screen. Install Xcode's iOS platform, then reinstall leaf."))
            return
        }
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/bin/xcrun")
        task.arguments = ["simctl", "spawn", udid, helper.path]
        task.environment = simctlEnvironment()
        let input = Pipe(), errors = Pipe()
        task.standardInput = input
        task.standardOutput = FileHandle.nullDevice
        task.standardError = errors
        errors.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let text = String(decoding: handle.availableData, as: UTF8.self)
            guard let line = Simulator.lastLine(text) else { return }
            DispatchQueue.main.async { self?.fail(SimFailure(message: "\(line) Fold and open the phone again to retry.")) }
        }
        task.terminationHandler = { [weak self] _ in
            errors.fileHandleForReading.readabilityHandler = nil
            DispatchQueue.main.async { self?.hingeInput = nil }
        }
        do { try task.run() } catch {
            fail(SimFailure(message: "Couldn't start the iPhone Duo's hinge helper (\(error.localizedDescription)), so \(name)'s iOS stays on its cover screen. Close the pane and open it again."))
            return
        }
        // Writing to a helper that has exited must fail the write, not kill the pane.
        signal(SIGPIPE, SIG_IGN)
        hingeInput = input.fileHandleForWriting
        moveHinge(to: pose == .open ? 180 : 0, settled: true)
    }

    /// Tells iOS the hinge is at `degrees` (0 shut, 180 flat). Mid-swing
    /// steps smaller than a few degrees are skipped; a settled angle is
    /// always sent.
    func moveHinge(to degrees: Double, settled: Bool) {
        guard !didShutDown else { return }
        if hingeInput == nil, !settled { return }
        if hingeInput == nil { startHinge() }
        guard let hingeInput else { return }
        if !settled, let last = lastHingeAngle, abs(degrees - last) < 4 { return }
        lastHingeAngle = degrees
        // A helper that has exited fails the write; its termination handler
        // clears `hingeInput`, and the next settled angle starts it again.
        try? hingeInput.write(contentsOf: Data(String(format: "%.1f\n", degrees).utf8))
    }

    /// Points the Duo's touches at the screen leaf shows, found in `simctl io
    /// enumerate` by its pixel size. Other iPhones keep the built-in
    /// digitizer. Until this resolves, Duo touches go nowhere.
    func routeTouches(to surface: IOSurface, tries: Int = 0) {
        guard pose != nil else { return }
        routed = false
        let size = (surface.width, surface.height)
        simctl(["io", udid, "enumerate"]) { [weak self] status, output in
            guard let self, let hid = self.hid else { return }
            // The phone folded or opened meanwhile; that change routes again.
            guard let shown = self.surface, (shown.width, shown.height) == size else { return }
            guard status == 0, let screen = Simulator.screen(in: output, width: size.0, height: size.1) else {
                // A screen just switched on may not be listed yet.
                if tries < 10 {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                        guard let self, let shown = self.surface, (shown.width, shown.height) == size else { return }
                        self.routeTouches(to: shown, tries: tries + 1)
                    }
                    return
                }
                self.fail(SimFailure(message: "\(self.name)'s screen shows, but touches can't reach it: leaf couldn't find its \(size.0)×\(size.1) screen in `xcrun simctl io \(self.udid) enumerate`\(status == 0 ? "" : " (simctl exited with \(status))"). Close the pane and open it again."))
                return
            }
            // Touches queue on the HID's queue behind the route.
            hid.route(to: screen)
            self.routed = true
        }
    }

    /// The connected screen `width`×`height` pixels in `simctl io enumerate`
    /// output, whose entries read "Screen ID: 1", "Unique ID: <uuid>",
    /// "Pixel Size: {1398, 2034}".
    static func screen(in enumeration: String, width: Int, height: Int) -> HID.TouchScreen? {
        var id: UInt32?, uniqueID: String?
        for line in enumeration.split(whereSeparator: \.isNewline) {
            let field = line.trimmingCharacters(in: .whitespaces)
            func labeled(_ label: String) -> String? {
                field.hasPrefix(label) ? String(field.dropFirst(label.count)) : nil
            }
            if let value = labeled("Screen ID: ") {
                id = UInt32(value)
                uniqueID = nil
            } else if let value = labeled("Unique ID: ") {
                uniqueID = value
            } else if let value = labeled("Pixel Size: "), let id, let uniqueID {
                let numbers = value.split(whereSeparator: { !$0.isNumber }).compactMap { Int($0) }
                if numbers == [width, height] { return .screen(id: id, uniqueID: uniqueID) }
            }
        }
        return nil
    }

    /// Puts `surface` on the phone's screen as a texture over the same memory.
    func show(_ surface: IOSurface) {
        guard let phone, let device = phoneView.device ?? MTLCreateSystemDefaultDevice() else { return }
        let format: MTLPixelFormat
        switch IOSurfaceGetPixelFormat(surface) {
        case 0x52474241: format = .rgba8Unorm_srgb // 'RGBA'
        case 0x6c313072: format = .bgr10a2Unorm // 'l10r'
        default: format = .bgra8Unorm_srgb // 'BGRA'
        }
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: format, width: surface.width,
                                                                  height: surface.height, mipmapped: false)
        descriptor.usage = .shaderRead
        descriptor.storageMode = device.hasUnifiedMemory ? .shared : .managed
        guard let texture = device.makeTexture(descriptor: descriptor, iosurface: surface, plane: 0) else {
            fail(SimFailure(message: "The simulator's screen couldn't be drawn here (Metal refused its \(surface.width)×\(surface.height) surface). Close this pane and try again."))
            return
        }
        self.surface = surface
        phone.pivot.removeAction(forKey: "loading")
        phone.material.diffuse.contents = texture
        dressGlass()
    }

    // MARK: Agent control

    func startServer() {
        guard server == nil, !didShutDown,
              let path = ProcessInfo.processInfo.environment["LEAF_SIM_SOCKET"], !path.isEmpty else { return }
        let control = ControlServer(path: path) { [weak self] request in
            self?.handle(request) ?? ["failed": ["message": "The simulator pane is closing."]]
        }
        switch control.start() {
        case .started:
            server = control
        case .busy:
            // Another pane already serves agent requests for this device; this
            // pane still shows the live screen and claims the socket if that
            // pane closes.
            break
        case .failed(let failure):
            // The pane still works by hand; only the agent can't drive it.
            showStatus(failure.message, busy: false)
        }
    }

    /// Claims the control socket in the background once the pane that held it
    /// closes, without blocking the AppKit main thread.
    private func claimServerIfFree() {
        guard server == nil, !claimingServer, !didShutDown,
              let path = ProcessInfo.processInfo.environment["LEAF_SIM_SOCKET"], !path.isEmpty else { return }
        claimingServer = true
        DispatchQueue.global(qos: .utility).async { [weak self] in
            guard let self else { return }
            if ControlServer.answers(path) {
                DispatchQueue.main.async { self.claimingServer = false }
                return
            }
            let control = ControlServer(path: path) { [weak self] request in
                self?.handle(request) ?? ["failed": ["message": "The simulator pane is closing."]]
            }
            let result = control.start()
            DispatchQueue.main.async {
                self.claimingServer = false
                if case .started = result {
                    if self.didShutDown {
                        control.stop()
                    } else {
                        self.server = control
                    }
                }
            }
        }
    }

    /// One request from `leaf sim`, on the server's thread (see `Driver`).
    func handle(_ request: [String: Any]) -> [String: Any] {
        if request["identify"] as? Bool == true { return ["ok": udid] }
        if let android {
            let (ready, closed, size) = DispatchQueue.main.sync { (androidReady, didShutDown, androidSize) }
            guard ready else { return Driver.failed(closed ? shutdownMessage : "\(name) is still starting. Wait for its home screen, then try again.") }
            let passive = request["snapshot"] != nil || request["info"] != nil
            let reply = passive ? android.drive(request) : android.input.sync { android.drive(request) }
            let tap = request["tap"] as? [String: Any], swipe = request["swipe"] as? [String: Any]
            if reply["ok"] != nil, let size, let at = (tap?["at"] ?? swipe?["from"]) as? [NSNumber], at.count == 2 {
                let display = android.displaySize(matching: size)
                ripple(CGPoint(x: at[0].doubleValue / display.width, y: at[1].doubleValue / display.height))
            }
            return reply
        }
        enum State { case starting, shutDown, folding, live(LiveScreen) }
        let state = DispatchQueue.main.sync { () -> State in
            self.checkForShutdown()
            if self.didShutDown { return .shutDown }
            guard let hid = self.hid, let surface = self.surface, let device = self.device else { return .starting }
            if self.folding || !self.touchable { return .folding }
            var info: [String: Any] = ["udid": self.udid, "name": self.name, "runtime": self.runtime]
            // The Duo's screen in use, for `leaf sim screenshot`.
            if self.pose != nil { info["display"] = self.pose == .open ? "primary-1" : "primary" }
            return .live(LiveScreen(hid: hid, device: device, surface: surface, turn: self.screenshotTurn, info: info))
        }
        switch state {
        case .shutDown:
            return Driver.failed(shutdownMessage)
        case .starting:
            return Driver.failed("\(name) is still starting. Wait for its home screen, then try again.")
        case .folding:
            return Driver.failed("\(name) is folding or opening. Wait a second, take a new screenshot, then try again.")
        case .live(let screen):
            return Driver.handle(request, on: screen) { ripple($0) }
        }
    }

    /// A ring where the agent touches, so the person sees what it does.
    func ripple(_ at: CGPoint) {
        DispatchQueue.main.async { [weak self] in
            guard let self, let phone = self.phone, let glass = self.glass else { return }
            let fit = self.picture
            // `at` is a fraction of the framebuffer; the glass may show it turned.
            let shown = self.glassTurn.picture(at)
            let x = fit.minX + shown.x * fit.width, y = fit.minY + shown.y * fit.height
            let ring = SCNNode(geometry: SCNTorus(ringRadius: 0.035, pipeRadius: 0.004))
            let material = SCNMaterial()
            material.lightingModel = .constant
            material.diffuse.contents = NSColor.white.withAlphaComponent(0.9)
            material.readsFromDepthBuffer = false
            ring.geometry?.materials = [material]
            ring.renderingOrder = 10
            ring.simdPosition = SIMD3(Float((x - 0.5) * glass.size.width), Float((0.5 - y) * glass.size.height), 0.002)
            ring.simdEulerAngles = SIMD3(Float.pi / 2, 0, 0)
            phone.pivot.addChildNode(ring)
            ring.runAction(.sequence([
                .group([.scale(to: 1.8, duration: 0.45), .fadeOut(duration: 0.45)]),
                .removeFromParentNode(),
            ]))
        }
    }

    // MARK: Asking the agent

    @objc func toggleAsk() {
        guard !didShutDown else { return }
        if askShown { closeAsk(); return }
        askShown = true
        askOpening += 1
        marking = true
        mark = nil
        if !orbit.front { toggleFront() }
        askCard.isHidden = false
        askCard.field.stringValue = ""
        updateAskNote()
        window.invalidateCursorRects(for: phoneView)
        layout()
        updateControls()
        window.makeFirstResponder(askCard.field)
        askWhichAgent()
    }

    func closeAsk() {
        askShown = false
        marking = false
        mark = nil
        marquee.isHidden = true
        askCard.isHidden = true
        window.invalidateCursorRects(for: phoneView)
        layout()
        updateControls()
        window.makeFirstResponder(phoneView)
    }

    func updateAskNote() {
        askCard.note.textColor = .secondaryLabelColor
        askCard.note.stringValue = mark == nil
            ? "Drag on the screen to mark part of it, or ask about the whole screen."
            : "Asking about the marked part. Drag again to change it."
    }

    func nameAgent() {
        ask.toolTip = "Ask \(agentName) about the screen (⇧⌘A)"
        askCard.field.placeholderString = "Ask \(agentName) about this screen…"
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        if selector == #selector(NSResponder.cancelOperation(_:)) { closeAsk(); return true }
        return false
    }

    /// Hands the question to leaf, which saves a screenshot and sends both.
    @objc func sendAsk() {
        guard !asking else { return }
        var request: [String: Any] = ["question": askCard.field.stringValue]
        if let mark, let size = frameSize {
            // `mark` is a fraction of the framebuffer; the screenshot may be turned.
            let shot = screenshotTurn.picture(mark), full = screenshotTurn.size(size)
            request["region"] = [Int(shot.minX * full.width), Int(shot.minY * full.height),
                                 Int(shot.width * full.width), Int(shot.height * full.height)]
        }
        guard tellLeaf(["ask": request]) else {
            askCard.note.stringValue = "leaf stopped listening, so nothing was sent. Close this pane and open the simulator again."
            askCard.note.textColor = .systemRed
            return
        }
        unanswered += 1
        askedFrom = askOpening
        askCard.note.textColor = .secondaryLabelColor
        askCard.note.stringValue = "Sending to \(agentName)…"
    }

    func tellLeaf(_ request: [String: Any]) -> Bool {
        if let terminalSurface { return terminalSurface.output.tell(request) }
        guard let data = try? JSONSerialization.data(withJSONObject: request) else { return false }
        do {
            try FileHandle.standardOutput.write(contentsOf: data + Data("\n".utf8))
            return true
        } catch {
            return false
        }
    }

    func askWhichAgent() { _ = tellLeaf(["agent": [String: Any]()]) }

    /// leaf's answer to a question, one JSON line.
    func replied(_ line: Data) {
        guard let object = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any] else { return }
        if let op = object["op"] as? String {
            terminalSurface?.handle(object, op: op)
            return
        }
        defer { terminalSurface?.chromeChanged() }
        if let agent = object["agent"] as? [String: Any] {
            let name = agent["name"] as? String ?? ""
            agentName = name.isEmpty ? "your agent" : name
            nameAgent()
            return
        }
        guard unanswered > 0 else { return }
        unanswered -= 1
        // An earlier question's answer, or one for a card since closed.
        guard unanswered == 0, askShown, askedFrom == askOpening else { return }
        if let sent = object["sent"] as? [String: Any] {
            let agent = sent["agent"] as? String ?? agentName
            agentName = agent
            nameAgent()
            askCard.note.stringValue = "Sent to \(agent). Its answer is in the \(agent) pane."
            let opening = askOpening
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.6) { [weak self] in
                guard let self, self.askShown, self.askOpening == opening, !self.asking else { return }
                self.closeAsk()
            }
        } else if let failed = object["failed"] as? [String: Any] {
            var message = failed["message"] as? String ?? "Sending failed for a reason leaf didn't give."
            if let prompt = failed["prompt"] as? String, !prompt.isEmpty {
                NSPasteboard.general.clearContents()
                if NSPasteboard.general.setString(prompt, forType: .string) {
                    message += " The question was copied to the clipboard."
                }
            }
            askCard.note.stringValue = message
            askCard.note.textColor = .systemRed
        }
    }

    func listenToLeaf() {
        var pending = Data()
        FileHandle.standardInput.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            if chunk.isEmpty {
                handle.readabilityHandler = nil
                DispatchQueue.main.async { self?.shutDown() }
                return
            }
            pending.append(chunk)
            while let end = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = Data(pending[pending.startIndex..<end])
                pending.removeSubrange(pending.startIndex...end)
                DispatchQueue.main.async { self?.replied(line) }
            }
        }
    }

    // MARK: xcrun

    func simctlEnvironment() -> [String: String] {
        var environment = ProcessInfo.processInfo.environment
        environment["DEVELOPER_DIR"] = developerDir
        return environment
    }

    func simctl(_ arguments: [String], done: @escaping (Int32, String) -> Void) {
        xcrun(["simctl"] + arguments, done: done)
    }

    /// Runs `xcrun …` off the main thread; `done` gets its status and output
    /// on the main thread.
    func xcrun(_ arguments: [String], done: @escaping (Int32, String) -> Void) {
        let environment = simctlEnvironment()
        DispatchQueue.global(qos: .userInitiated).async {
            let task = Process()
            task.executableURL = URL(fileURLWithPath: "/usr/bin/xcrun")
            task.arguments = arguments
            task.environment = environment
            let pipe = Pipe()
            task.standardOutput = pipe
            task.standardError = pipe
            var status: Int32 = -1
            var output = ""
            do {
                try task.run()
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                task.waitUntilExit()
                status = task.terminationStatus
                output = String(decoding: data, as: UTF8.self)
            } catch {
                output = "couldn't run xcrun (\(error.localizedDescription))"
            }
            DispatchQueue.main.async { done(status, output) }
        }
    }

    static func lastLine(_ text: String) -> String? {
        text.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }.last { !$0.isEmpty }
    }

    // MARK: Lifecycle

    override func refresh() {
        // The pane refreshes even when the display stops sending surface callbacks.
        checkForShutdown()
        claimServerIfFree()
        super.refresh()
    }

    private func checkForShutdown() {
        guard display != nil, let device, let state = CoreSim.object(device, "stateString") as? String,
              state == "Shutdown" || state == "Shutting Down" else { return }
        didShutDown = true
        self.device = nil
        display = nil
        duoDisplays = nil
        surfacePoll?.invalidate()
        surfacePoll = nil
        surface = nil
        hid = nil
        dragging = .none
        phone?.pivot.removeAction(forKey: "loading")
        phone?.material.diffuse.contents = NSColor.black
        if askShown { closeAsk() }
        updateControls()
        showStatus(shutdownMessage, busy: false)

        // A later boot outside this pane belongs to whoever started it.
        if let owner = ownerFile {
            let releaseOwner = bootedHere
            let pid = getpid()
            DispatchQueue.global(qos: .utility).async {
                guard BootOwner.lock(owner, wait: 60) else { return }
                defer { BootOwner.unlock(owner) }
                BootOwner.leaveViewer(owner, pid: pid)
                if releaseOwner, (try? String(contentsOfFile: owner, encoding: .utf8)) == "\(pid)" {
                    BootOwner.release(owner)
                }
            }
        }
    }

    override func start() {
        if let terminalSurface {
            phoneView.rendersContinuously = false
            terminalSurface.start()
            Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
                self?.checkForShutdown()
                self?.claimServerIfFree()
            }
        } else {
            super.start()
        }
        let rate = terminalSurface == nil ? 60.0 : 120.0
        Timer.scheduledTimer(withTimeInterval: 1.0 / rate, repeats: true) { [weak self] _ in self?.animate() }
            .tolerance = 0.002
        listenToLeaf()
        askWhichAgent()
        loadPhone()
        if let android {
            if phone != nil { bootAndroid(android) }
        } else {
            boot()
        }
    }

    /// A device leaf booted is shut down by its guardian once this helper
    /// exits (see `guardShutdown`); one that was already running is left
    /// running.
    override func willShutDown() {
        didShutDown = true
        server?.stop()
        server = nil
        if let owner = ownerFile { BootOwner.leaveViewer(owner, pid: getpid()) }
        surfacePoll?.invalidate()
        android?.stop()
    }

    /// Records this helper as the device's owner, next to the control
    /// socket. Nil without a socket path.
    var ownerFile: String? {
        guard let socket = ProcessInfo.processInfo.environment["LEAF_SIM_SOCKET"], !socket.isEmpty else { return nil }
        return socket + ".owner"
    }

    /// Starts a guardian that shuts the device down once this helper exits,
    /// however it goes. Closing the pane hangs up its processes and quitting
    /// Rex can kill them outright, so the helper can't count on running its
    /// own cleanup. The guardian runs in its own session, out of reach of
    /// that hangup, and stands down if another pane has taken the device.
    /// False when no guardian could be started; the claim is then dropped.
    func guardShutdown() -> Bool {
        guard let owner = ownerFile else { return true }
        let pid = getpid()
        guard BootOwner.claim(owner, pid: pid) else { return false }
        // The check, the record's removal and the shutdown happen under the
        // device's lock (BootOwner.lock), so a pane adopting the device
        // either goes first, and this stands down, or waits for it to be off.
        // A lock whose holder has exited is taken over, as is one with no
        // pid made over 10 s ago (its holder died before writing it), as
        // BootOwner.stale decides; without the lock after a minute, the
        // guardian leaves everything as it is.
        let script = """
        viewers="$3.viewers"
        has_viewers() {
          for f in "$viewers"/*; do
            [ -e "$f" ] || continue
            p=${f##*/}
            if kill -0 "$p" 2>/dev/null; then
              return 0
            fi
            rm -f "$f"
          done
          return 1
        }
        while true; do
          while kill -0 "$1" 2>/dev/null || has_viewers; do sleep 0.5; done
          lock="$3.lock"
          i=0
          until mkdir "$lock" 2>/dev/null; do
            held=$(cat "$lock/pid" 2>/dev/null)
            if [ -n "$held" ]; then
              ! kill -0 "$held" 2>/dev/null && { rm -rf "$lock"; continue; }
            else
              made=$(stat -f %m "$lock" 2>/dev/null)
              [ -n "$made" ] && [ $(( $(date +%s) - made )) -gt 10 ] && { rm -rf "$lock"; continue; }
            fi
            i=$((i + 1)); [ "$i" -ge 600 ] && exit 0
            sleep 0.1
          done
          echo $$ > "$lock/pid"
          if [ "$(cat "$3" 2>/dev/null)" != "$1" ]; then
            rm -f "$lock/pid"
            rmdir "$lock" 2>/dev/null
            exit 0
          fi
          if has_viewers; then
            rm -f "$lock/pid"
            rmdir "$lock" 2>/dev/null
            continue
          fi
          rm -f "$3"
          rmdir "$viewers" 2>/dev/null
          /usr/bin/xcrun simctl shutdown "$2"
          rm -f "$lock/pid"
          rmdir "$lock" 2>/dev/null
          exit 0
        done
        """
        guard BootOwner.spawnDetached(["/bin/sh", "-c", script, "leaf-sim-guardian", "\(pid)", udid, owner],
                                      environment: simctlEnvironment()) else {
            if (try? String(contentsOfFile: owner, encoding: .utf8)) == "\(pid)" { BootOwner.release(owner) }
            return false
        }
        return true
    }
}

// MARK: - Boot ownership

/// Which helper booted a device: a file holding that helper's pid, so the
/// device is shut down when it goes, even after a crash.
enum BootOwner {
    /// True when `file` names a helper that has exited and no other viewer
    /// pane is still open: leaf booted the device, and nothing shut it down.
    static func orphaned(_ file: String?) -> Bool {
        guard let file, let text = try? String(contentsOfFile: file, encoding: .utf8),
              let pid = pid_t(text.trimmingCharacters(in: .whitespacesAndNewlines)),
              kill(pid, 0) != 0 && errno == ESRCH else { return false }
        return !hasLiveViewers(file)
    }

    static func joinViewer(_ file: String, pid: pid_t) {
        let dir = file + ".viewers"
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        _ = FileManager.default.createFile(atPath: dir + "/\(pid)", contents: Data())
    }

    static func leaveViewer(_ file: String, pid: pid_t) {
        let dir = file + ".viewers"
        try? FileManager.default.removeItem(atPath: dir + "/\(pid)")
        _ = rmdir(dir)
    }

    static func hasLiveViewers(_ file: String) -> Bool {
        let dir = file + ".viewers"
        guard let entries = try? FileManager.default.contentsOfDirectory(atPath: dir) else { return false }
        for entry in entries {
            guard let pid = pid_t(entry) else { continue }
            if kill(pid, 0) == 0 || errno != ESRCH { return true }
            try? FileManager.default.removeItem(atPath: dir + "/\(entry)")
        }
        return false
    }

    /// Records `pid` as the device's owner. The folder is made here: on a
    /// fresh install nothing else has made it yet (the control socket that
    /// lives beside it comes later), and without the record no guardian
    /// shuts the device down.
    static func claim(_ file: String, pid: pid_t) -> Bool {
        let folder = (file as NSString).deletingLastPathComponent
        try? FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true)
        return (try? "\(pid)".write(toFile: file, atomically: true, encoding: .utf8)) != nil
    }

    static func release(_ file: String) {
        try? FileManager.default.removeItem(atPath: file)
    }

    /// Takes `file`.lock: a folder holding its holder's pid, made with
    /// `mkdir` so the guardian's shell script can take it too. A lock whose
    /// holder has exited is taken over; a live holder keeps it however
    /// long it takes, and is waited for up to `wait` seconds. False when
    /// the lock wasn't had in that time.
    static func lock(_ file: String, wait: TimeInterval) -> Bool {
        let lock = file + ".lock"
        try? FileManager.default.createDirectory(atPath: (file as NSString).deletingLastPathComponent,
                                                 withIntermediateDirectories: true)
        let deadline = Date().addingTimeInterval(wait)
        while true {
            if mkdir(lock, 0o700) == 0 {
                if (try? "\(getpid())".write(toFile: lock + "/pid", atomically: true, encoding: .utf8)) != nil { return true }
                rmdir(lock)
                return false
            }
            guard errno == EEXIST else { return false }
            if stale(lock) {
                try? FileManager.default.removeItem(atPath: lock)
                continue
            }
            if Date() >= deadline { return false }
            usleep(100_000)
        }
    }

    /// Whether `lock`'s holder has exited. One that hasn't written its pid
    /// yet is between making the folder and writing it, unless it made the
    /// folder over 10 s ago and died there.
    static func stale(_ lock: String) -> Bool {
        if let text = try? String(contentsOfFile: lock + "/pid", encoding: .utf8),
           let pid = pid_t(text.trimmingCharacters(in: .whitespacesAndNewlines)) {
            return kill(pid, 0) != 0 && errno == ESRCH
        }
        guard let made = (try? FileManager.default.attributesOfItem(atPath: lock))?[.modificationDate] as? Date else { return false }
        return Date().timeIntervalSince(made) > 10
    }

    /// Lets go of `file`.lock, if this process holds it.
    static func unlock(_ file: String) {
        let lock = file + ".lock"
        guard let text = try? String(contentsOfFile: lock + "/pid", encoding: .utf8),
              text.trimmingCharacters(in: .whitespacesAndNewlines) == "\(getpid())" else { return }
        unlink(lock + "/pid")
        rmdir(lock)
    }

    /// Starts `arguments` in a new session with no open files but /dev/null,
    /// so neither the pane's hangup nor its pipes tie it to this process.
    @discardableResult
    static func spawnDetached(_ arguments: [String], environment: [String: String]) -> Bool {
        var attributes: posix_spawnattr_t?
        posix_spawnattr_init(&attributes)
        defer { posix_spawnattr_destroy(&attributes) }
        posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT))
        var actions: posix_spawn_file_actions_t?
        posix_spawn_file_actions_init(&actions)
        defer { posix_spawn_file_actions_destroy(&actions) }
        for fd: Int32 in 0...2 {
            posix_spawn_file_actions_addopen(&actions, fd, "/dev/null", fd == 0 ? O_RDONLY : O_WRONLY, 0)
        }
        let argv = arguments.map { strdup($0) } + [nil]
        let envp = environment.map { strdup("\($0.key)=\($0.value)") } + [nil]
        defer { (argv + envp).forEach { free($0) } }
        var pid: pid_t = 0
        return posix_spawn(&pid, arguments[0], &actions, &attributes, argv, envp) == 0
    }
}

// MARK: - Control socket

/// A Unix socket that takes one JSON line per connection and answers with
/// one. Only this user can connect (the socket is mode 0600).
final class ControlServer {
    let path: String
    let handle: ([String: Any]) -> [String: Any]
    private var listener: Int32 = -1
    /// The socket file this server bound, to tell it from a later one.
    private var inode: ino_t?

    init(path: String, handle: @escaping ([String: Any]) -> [String: Any]) {
        self.path = path
        self.handle = handle
    }

    enum StartResult {
        case started
        case busy
        case failed(SimFailure)
    }

    func start() -> StartResult {
        if ControlServer.answers(path) { return .busy }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8) + [0]
        guard bytes.count <= MemoryLayout.size(ofValue: address.sun_path) else {
            return .failed(SimFailure(message: "The agent can't drive this simulator: the socket path \(path) is longer than macOS allows."))
        }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes) }
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent,
                                                 withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        // From the check to `listen`, under the path's lock: two panes
        // opening the device at once can't both find it free, and the
        // second can't unlink the first one's socket.
        guard BootOwner.lock(path, wait: 5) else { return .busy }
        defer { BootOwner.unlock(path) }
        // A live socket at the path belongs to another pane on this device.
        if ControlServer.answers(path) { return .busy }
        unlink(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return .failed(SimFailure(message: "The agent can't drive this simulator: no socket (\(String(cString: strerror(errno))))).")) }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        }
        guard bound == 0, chmod(path, 0o600) == 0, listen(fd, 8) == 0 else {
            let why = String(cString: strerror(errno))
            close(fd)
            return .failed(SimFailure(message: "The agent can't drive this simulator: \(path) couldn't be opened (\(why))."))
        }
        listener = fd
        var info = stat()
        if stat(path, &info) == 0 { inode = info.st_ino }
        let thread = Thread { [weak self] in self?.serve(fd) }
        thread.name = "leaf.sim.control"
        thread.start()
        return .started
    }

    func stop() {
        if listener >= 0 { close(listener) }
        // Only this server's socket: another pane may have bound the path since.
        var info = stat()
        if let inode, stat(path, &info) == 0, info.st_ino == inode { unlink(path) }
    }

    static func answers(_ path: String) -> Bool {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8) + [0]
        guard bytes.count <= MemoryLayout.size(ofValue: address.sun_path) else { return false }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes) }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        defer { close(fd) }
        return withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        } == 0
    }

    private func serve(_ fd: Int32) {
        while true {
            let client = accept(fd, nil, nil)
            if client < 0 {
                if errno == EINTR { continue }
                return
            }
            var one: Int32 = 1
            setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
            // Requests are served one at a time: a client that stalls while
            // sending its line or reading the answer is cut off after 5 s
            // rather than holding up every request after it.
            var limit = timeval(tv_sec: 5, tv_usec: 0)
            setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
            setsockopt(client, SOL_SOCKET, SO_SNDTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
            let reply: [String: Any]
            if let line = ControlServer.readLine(client),
               let request = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any] {
                reply = handle(request)
            } else {
                reply = ["failed": ["message": "leaf's simulator pane got a request it couldn't read."]]
            }
            if var data = try? JSONSerialization.data(withJSONObject: reply) {
                data.append(UInt8(ascii: "\n"))
                data.withUnsafeBytes { raw in
                    var sent = 0
                    while sent < raw.count {
                        let wrote = write(client, raw.baseAddress?.advanced(by: sent), raw.count - sent)
                        if wrote <= 0 { break }
                        sent += wrote
                    }
                }
            }
            close(client)
        }
    }

    /// One line, at most 1 MB, without its newline.
    private static func readLine(_ fd: Int32) -> Data? {
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while data.count < 1 << 20 {
            let count = read(fd, &buffer, buffer.count)
            if count <= 0 { break }
            if let end = buffer[0..<count].firstIndex(of: UInt8(ascii: "\n")) {
                data.append(contentsOf: buffer[0..<end])
                return data
            }
            data.append(contentsOf: buffer[0..<count])
        }
        return data.isEmpty ? nil : data
    }
}

// MARK: - App

final class SimulatorDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let simulator: Simulator

    init(simulator: Simulator) {
        self.simulator = simulator
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.mainMenu = menu()
        simulator.window.delegate = self
        NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self else { return event }
            if event.window === self.simulator.window { self.simulator.lastInputAt = Date() }
            return self.simulator.handleRexKey(event) ? nil : event
        }
        simulator.start()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func windowDidBecomeKey(_ notification: Notification) { simulator.windowBecameKey() }

    func menu() -> NSMenu {
        let main = NSMenu()
        func submenu(_ title: String, _ items: [NSMenuItem]) {
            let holder = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            let menu = NSMenu(title: title)
            items.forEach(menu.addItem)
            holder.submenu = menu
            main.addItem(holder)
        }
        func item(_ title: String, _ action: Selector, _ key: String, _ modifiers: NSEvent.ModifierFlags = .command,
                  target: AnyObject? = nil) -> NSMenuItem {
            let entry = NSMenuItem(title: title, action: action, keyEquivalent: key)
            entry.keyEquivalentModifierMask = modifiers
            entry.target = target
            return entry
        }
        let s = simulator
        submenu("Leaf", [
            item("Close Pane", #selector(Simulator.closePane), "w", target: s),
            item("Quit", #selector(Simulator.closePane), "q", target: s),
        ])
        submenu("Edit", [
            item("Cut", #selector(NSText.cut(_:)), "x"),
            item("Copy", #selector(NSText.copy(_:)), "c"),
            item("Paste", #selector(Simulator.paste), "v", target: s),
            item("Select All", #selector(NSText.selectAll(_:)), "a"),
            .separator(),
            item("Ask About the Screen", #selector(Simulator.toggleAsk), "a", [.command, .shift], target: s),
        ])
        let commonDeviceItems = [
            item("Home", #selector(Simulator.pressHome), "h", [.command, .shift], target: s),
            item("Lock", #selector(Simulator.pressLock), "l", target: s),
        ]
        if s.android == nil {
            let turning = s.isTablet
                ? item("Rotate Left", #selector(Simulator.rotateLeft), "\u{F702}", target: s)
                : item("Open", #selector(Simulator.toggleFold), "f", target: s)
            submenu("Device", [turning, .separator()] + commonDeviceItems)
        } else {
            submenu("Device", commonDeviceItems + [
                .separator(),
                item("Back", #selector(Simulator.pressBack), "", target: s),
                item("Recents", #selector(Simulator.pressRecents), "", target: s),
            ])
        }
        submenu("View", [
            item("Face Front / Turn in 3D", #selector(Simulator.toggleFront), "0", target: s),
            item("Zoom In", #selector(Simulator.zoomIn), "=", target: s),
            item("Zoom In", #selector(Simulator.zoomIn), "+", target: s),
            item("Zoom Out", #selector(Simulator.zoomOut), "-", target: s),
        ])
        return main
    }
}

@main
enum SimulatorMain {
    static func main() {
        if CommandLine.arguments.dropFirst().first == "--drive" { Headless.run() }
        let environment = ProcessInfo.processInfo.environment
        let terminal = environment["LEAF_SIM_SURFACE"] == "terminal"
        let (session, block) = terminal ? ("", "") : PaneApp.rexBlock(for: "the simulator")
        let developerDir = environment["LEAF_DEVELOPER_DIR"] ?? ""
        guard let udid = environment["LEAF_SIM_UDID"], !udid.isEmpty,
              !developerDir.isEmpty || environment["LEAF_SIM_ADB"] != nil else {
            FileHandle.standardError.write(Data("leaf: open the simulator pane with `leaf sim open`.\n".utf8))
            exit(1)
        }
        let app = NSApplication.shared
        if terminal {
            signal(SIGPIPE, SIG_IGN)
            app.setActivationPolicy(.prohibited)
            if let dark = environment["LEAF_TERMINAL_DARK"] {
                app.appearance = NSAppearance(named: dark == "1" ? .darkAqua : .aqua)
            }
        }
        let simulator = Simulator(session: session, block: block, udid: udid,
                                  name: environment["LEAF_SIM_NAME"] ?? "Simulator",
                                  runtime: environment["LEAF_SIM_RUNTIME"] ?? "", developerDir: developerDir)
        if terminal {
            guard let surface = SimSurface(simulator: simulator) else {
                let output = LeafOutput()
                _ = output.tell(["failed": ["message": "the simulator needs a Metal device"]])
                output.queue.sync {}
                exit(1)
            }
            simulator.terminalSurface = surface
            simulator.applyAppearance()
            DispatchQueue.main.async { simulator.start() }
            withExtendedLifetime(simulator) { app.run() }
        } else {
            PaneApp.run(SimulatorDelegate(simulator: simulator))
        }
    }
}
