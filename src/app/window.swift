// Captures one window and maps the preview back to that window's input and AX tree.
import AppKit
import ApplicationServices
import CoreImage
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

struct PreviewError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

struct AppWindow: Equatable {
    let pid: pid_t
    let id: CGWindowID

    var bounds: CGRect? {
        // Window IDs are raw values in this CFArray, without CFNumber boxing.
        var idValue = UnsafeRawPointer(bitPattern: UInt(id))
        guard let ids = CFArrayCreate(nil, &idValue, 1, nil),
              let list = CGWindowListCreateDescriptionFromArray(ids) as? [[String: Any]],
              let entry = list.first,
              entry[kCGWindowNumber as String] as? CGWindowID == id,
              entry[kCGWindowOwnerPID as String] as? pid_t == pid,
              let rect = entry[kCGWindowBounds as String] as? [String: Any],
              let bounds = CGRect(dictionaryRepresentation: rect as CFDictionary),
              bounds.width > 0, bounds.height > 0 else { return nil }
        return bounds
    }

    static func best(in windows: [SCWindow], for pid: pid_t) -> SCWindow? {
        let candidates = windows.filter {
            $0.owningApplication?.processID == pid && $0.windowLayer == 0 &&
            $0.frame.width >= 80 && $0.frame.height >= 60
        }
        // Prefer the app's AX main window when it can be matched. Core Graphics
        // and AX both describe this rectangle in desktop points from the top left.
        if AXIsProcessTrusted() {
            let root = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(root, 0.25)
            if let main: AXUIElement = AppAccessibility.attribute(root, kAXMainWindowAttribute) {
                if let id = AppAccessibility.windowID(main),
                   let match = candidates.first(where: { $0.windowID == id }) {
                    return match
                }
                if let frame = AppAccessibility.bounds(main),
                   let match = candidates.first(where: { AppAccessibility.sameRect($0.frame, frame) }) {
                    return match
                }
            }
        }
        return candidates.max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }
    }

    func mouse(_ type: CGEventType, at fraction: CGPoint, button: CGMouseButton,
               clickCount: Int = 1, flags: CGEventFlags = []) {
        guard let bounds,
              let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: .zero, mouseButton: button),
              address(event, at: fraction, in: bounds) else { return }
        event.flags = flags
        event.setIntegerValueField(.mouseEventClickState, value: Int64(clickCount))
        event.postToPid(pid)
    }

    func click(at fraction: CGPoint, count: Int, flags: CGEventFlags) {
        let modifiers: CGEventFlags = [.maskCommand, .maskShift, .maskAlternate, .maskControl]
        if count == 1, flags.intersection(modifiers).isEmpty,
           AppAccessibility.click(self, at: fraction) { return }

        mouse(.leftMouseDown, at: fraction, button: .left, clickCount: count, flags: flags)
        usleep(20_000)
        mouse(.leftMouseUp, at: fraction, button: .left, clickCount: count, flags: flags)
    }

    func scroll(_ event: NSEvent, at fraction: CGPoint) {
        let scale: CGFloat = event.hasPreciseScrollingDeltas ? 1 : 16
        let delta = CGPoint(x: event.scrollingDeltaX * scale, y: event.scrollingDeltaY * scale)
        if event.modifierFlags.isDisjoint(with: Chord.relevant),
           AppAccessibility.scroll(self, at: fraction, delta: delta) { return }
        guard let bounds, let input = event.cgEvent?.copy(),
              address(input, at: fraction, in: bounds) else { return }
        mouse(.mouseMoved, at: fraction, button: .left)
        input.postToPid(pid)
    }

    func key(_ event: NSEvent) {
        guard bounds != nil, let input = event.cgEvent?.copy() else { return }
        if let windowField = WindowInput.windowField {
            input.setIntegerValueField(windowField, value: Int64(id))
        }
        input.postToPid(pid)
    }

    private func address(_ event: CGEvent, at fraction: CGPoint, in bounds: CGRect) -> Bool {
        guard let setWindowLocation = WindowInput.setWindowLocation,
              let windowField = WindowInput.windowField else { return false }
        let x = fraction.x * bounds.width
        let y = fraction.y * bounds.height
        event.location = CGPoint(x: bounds.minX + x, y: bounds.minY + y)
        event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(id))
        event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(id))
        event.setIntegerValueField(windowField, value: Int64(id))
        // The setter takes window points from the top left. AppKit flips
        // them when the receiving view reads NSEvent.locationInWindow.
        setWindowLocation(event, CGPoint(x: x, y: y))
        return true
    }
}

enum WindowInput {
    typealias SetWindowLocation = @convention(c) (CGEvent, CGPoint) -> Void

    static let windowField = CGEventField(rawValue: 51)
    static var available: Bool { setWindowLocation != nil && windowField != nil }

    // CGEvent's public location is in desktop coordinates. Background app
    // input also needs the receiving window and its AppKit-local point.
    static let setWindowLocation: SetWindowLocation? = {
        guard let function = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation")
        else { return nil }
        return unsafeBitCast(function, to: SetWindowLocation.self)
    }()
}

struct AppFrame {
    let image: CGImage
    let windowSize: CGSize

    var size: CGSize { CGSize(width: image.width, height: image.height) }

    func png() throws -> Data {
        let data = NSMutableData()
        guard let file = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) else {
            throw PreviewError("Couldn't create a PNG for the preview.")
        }
        CGImageDestinationAddImage(file, image, nil)
        guard CGImageDestinationFinalize(file) else {
            throw PreviewError("Couldn't encode the preview as PNG.")
        }
        return data as Data
    }
}

final class WindowCapture: NSObject, SCStreamOutput, SCStreamDelegate {
    private let context = CIContext(options: [.cacheIntermediates: false])
    private let queue = DispatchQueue(label: "leaf.app.frames", qos: .userInteractive)
    private let onFrame: (AppFrame) -> Void
    private let onStop: (String) -> Void
    private let onPause: () -> Void
    private var stream: SCStream?

    init(onFrame: @escaping (AppFrame) -> Void, onPause: @escaping () -> Void, onStop: @escaping (String) -> Void) {
        self.onFrame = onFrame
        self.onPause = onPause
        self.onStop = onStop
    }

    func start(_ window: SCWindow) async throws {
        let pointSize = window.frame.size
        let scale = min(2, 2000 / max(pointSize.width, pointSize.height))
        let configuration = SCStreamConfiguration()
        configuration.width = Int((pointSize.width * scale).rounded(.up))
        configuration.height = Int((pointSize.height * scale).rounded(.up))
        configuration.minimumFrameInterval = CMTime(value: 1, timescale: 24)
        configuration.queueDepth = 3
        configuration.pixelFormat = kCVPixelFormatType_32BGRA
        configuration.showsCursor = false
        configuration.scalesToFit = true
        if #available(macOS 14, *) { configuration.ignoreShadowsSingleWindow = true }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
        self.stream = stream
    }

    func stop() async {
        guard let stream else { return }
        self.stream = nil
        try? await stream.stopCapture()
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        let reason = error.localizedDescription
        DispatchQueue.main.async { self.onStop(reason) }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen,
              let metadata = (CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
                              as? [[SCStreamFrameInfo: Any]])?.first,
              let status = (metadata[.status] as? Int).flatMap(SCFrameStatus.init(rawValue:)) else { return }
        if status == .suspended || status == .blank {
            DispatchQueue.main.async { self.onPause() }
        }
        guard status == .complete || status == .started, let buffer = sample.imageBuffer,
              let rect = (metadata[.contentRect] as? NSDictionary).flatMap({ CGRect(dictionaryRepresentation: $0) }),
              let displayScale = (metadata[.scaleFactor] as? NSNumber)?.doubleValue, displayScale > 0,
              let contentScale = (metadata[.contentScale] as? NSNumber)?.doubleValue, contentScale > 0
        else { return }
        let source = CIImage(cvPixelBuffer: buffer)
        let pixels = rect.applying(CGAffineTransform(scaleX: displayScale, y: displayScale))
        // ScreenCaptureKit describes its surface from the top left. Core Image
        // crops from the bottom left, so flip the crop before removing padding.
        let crop = CGRect(x: pixels.minX, y: source.extent.height - pixels.maxY,
                          width: pixels.width, height: pixels.height)
            .integral.intersection(source.extent)
        guard crop.width > 0, crop.height > 0, let image = context.createCGImage(source, from: crop) else { return }
        let points = CGSize(width: rect.width / contentScale, height: rect.height / contentScale)
        let frame = AppFrame(image: image, windowSize: points)
        DispatchQueue.main.async { self.onFrame(frame) }
    }
}

/// The preview has one AX reader. The next request may act on the exact AX
/// object it returned, as long as the selected window and tree token still match.
final class AppAccessibility {
    private var token: UInt64 = 0
    private var target: AppWindow?
    private var nodes: [AXUIElement] = []

    static func attribute<T>(_ element: AXUIElement, _ name: String) -> T? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else { return nil }
        return value as? T
    }

    static func bounds(_ element: AXUIElement) -> CGRect? {
        guard let position: AXValue = attribute(element, kAXPositionAttribute),
              let size: AXValue = attribute(element, kAXSizeAttribute),
              AXValueGetType(position) == .cgPoint, AXValueGetType(size) == .cgSize else { return nil }
        var origin = CGPoint.zero, dimensions = CGSize.zero
        guard AXValueGetValue(position, .cgPoint, &origin), AXValueGetValue(size, .cgSize, &dimensions)
        else { return nil }
        return CGRect(origin: origin, size: dimensions)
    }

    static func sameRect(_ left: CGRect, _ right: CGRect) -> Bool {
        abs(left.minX - right.minX) < 3 && abs(left.minY - right.minY) < 3 &&
        abs(left.width - right.width) < 3 && abs(left.height - right.height) < 3
    }

    /// A covered AppKit window can ignore its first pointer down. For a
    /// click on a standard control, use the action from that window's tree.
    static func click(_ target: AppWindow, at fraction: CGPoint) -> Bool {
        guard AXIsProcessTrusted(), let rect = target.bounds,
              let (_, window) = window(target, at: rect) else { return false }
        let point = CGPoint(x: rect.minX + rect.width * fraction.x, y: rect.minY + rect.height * fraction.y)
        let deadline = ProcessInfo.processInfo.systemUptime + 0.25
        var pending = [window]
        var seen = Set<AXUIElement>()
        while let node = pending.popLast(), seen.count < 240, ProcessInfo.processInfo.systemUptime < deadline {
            guard seen.insert(node).inserted, bounds(node)?.contains(point) != false else { continue }
            let role: String? = attribute(node, kAXRoleAttribute)
            let enabled: Bool = attribute(node, kAXEnabledAttribute) ?? true
            if enabled, role == kAXTextFieldRole || role == kAXTextAreaRole {
                return AXUIElementSetAttributeValue(node, kAXFocusedAttribute as CFString, kCFBooleanTrue) == .success
            }
            if enabled, let role, [kAXButtonRole, kAXCheckBoxRole, kAXRadioButtonRole, "AXLink"].contains(role) {
                let pressed = AXUIElementPerformAction(node, kAXPressAction as CFString)
                // A modal action may already have run when the call times out.
                return pressed == .success || pressed == .cannotComplete
            }
            let children: [AXUIElement] = attribute(node, kAXChildrenAttribute) ?? []
            pending.append(contentsOf: children.reversed())
        }
        return false
    }

    static func scroll(_ target: AppWindow, at fraction: CGPoint, delta: CGPoint) -> Bool {
        guard AXIsProcessTrusted(), let rect = target.bounds,
              let (_, window) = window(target, at: rect) else { return false }
        let point = CGPoint(x: rect.minX + rect.width * fraction.x, y: rect.minY + rect.height * fraction.y)
        let deadline = ProcessInfo.processInfo.systemUptime + 0.15
        var pending = [window]
        var area: (AXUIElement, CGRect)?
        var seen = Set<AXUIElement>()
        while let node = pending.popLast(), seen.count < 180, ProcessInfo.processInfo.systemUptime < deadline {
            guard seen.insert(node).inserted else { continue }
            let frame = bounds(node)
            guard frame?.contains(point) != false else { continue }
            if let frame, (attribute(node, kAXRoleAttribute) as String?) == kAXScrollAreaRole,
               area.map({ $0.1.contains(frame) }) ?? true {
                area = (node, frame)
            }
            let children: [AXUIElement] = attribute(node, kAXChildrenAttribute) ?? []
            pending.append(contentsOf: children)
        }
        guard let (scrollArea, viewport) = area else { return false }
        let children: [AXUIElement] = attribute(scrollArea, kAXChildrenAttribute) ?? []
        let content = children.reduce(CGRect.null) { sum, child in
            let role: String? = attribute(child, kAXRoleAttribute)
            return role == kAXScrollBarRole ? sum : sum.union(bounds(child) ?? .null)
        }
        var handled = false
        for (axis, offset, travel, visible) in [
            (kAXVerticalScrollBarAttribute, delta.y, content.height - viewport.height, viewport.height),
            (kAXHorizontalScrollBarAttribute, delta.x, content.width - viewport.width, viewport.width),
        ] {
            guard offset != 0, let bar: AXUIElement = attribute(scrollArea, axis),
                  let value: NSNumber = attribute(bar, kAXValueAttribute) else { continue }
            let distance = travel.isFinite && travel > 1 ? travel : max(1, visible * 3)
            let next = max(0, min(1, value.doubleValue - offset / distance))
            if AXUIElementSetAttributeValue(bar, kAXValueAttribute as CFString, NSNumber(value: next)) == .success {
                handled = true
            }
        }
        return handled
    }

    // Window IDs keep AX commands attached to the same window during a move
    // or resize. The public bounds are a fallback when this SPI is unavailable.
    private typealias AXWindowNumber = @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> Int32
    private static let axWindowNumber: AXWindowNumber? = {
        guard let function = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow")
        else { return nil }
        return unsafeBitCast(function, to: AXWindowNumber.self)
    }()

    static func windowID(_ element: AXUIElement) -> CGWindowID? {
        var id: CGWindowID = 0
        guard let axWindowNumber, axWindowNumber(element, &id) == 0, id != 0 else { return nil }
        return id
    }

    private static func window(_ target: AppWindow, at rect: CGRect) -> (AXUIElement, AXUIElement)? {
        let app = AXUIElementCreateApplication(target.pid)
        AXUIElementSetMessagingTimeout(app, 0.25)
        let windows: [AXUIElement] = attribute(app, kAXWindowsAttribute) ?? []
        let main: AXUIElement? = attribute(app, kAXMainWindowAttribute)
        if let window = windows.first(where: { windowID($0) == target.id }) {
            return (app, window)
        }
        let matching = windows.filter {
            windowID($0) == nil && (bounds($0).map { sameRect($0, rect) } ?? false)
        }
        if matching.count == 1, let window = matching.first {
            return (app, window)
        }
        if let main, matching.contains(where: { CFEqual(main, $0) }) {
            return (app, main)
        }
        return nil
    }

    func read(_ target: AppWindow, name: String, pixelSize: CGSize) throws -> [String: Any] {
        guard AXIsProcessTrusted() else {
            throw PreviewError("Allow Accessibility for Leaf in System Settings, then run `leaf app snapshot` again.")
        }
        guard let windowBounds = target.bounds else { throw PreviewError("The app window closed.") }
        guard let (app, window) = Self.window(target, at: windowBounds) else {
            throw PreviewError("Accessibility couldn't identify the previewed window. Use Show App and check which window is open.")
        }

        let deadline = ProcessInfo.processInfo.systemUptime + 3
        let sx = pixelSize.width / windowBounds.width, sy = pixelSize.height / windowBounds.height
        var elements: [[String: Any]] = [
            ["depth": 0, "role": "Application", "label": name,
             "frame": [0, 0, Int(pixelSize.width), Int(pixelSize.height)]]
        ]
        var refs = [app]
        var seen = Set<AXUIElement>()
        var pending = [(window, 1, windowBounds)]
        while let (item, depth, parentBounds) = pending.popLast() {
            guard seen.insert(item).inserted, depth <= 24 else { continue }
            guard refs.count < 4000, ProcessInfo.processInfo.systemUptime < deadline else {
                throw PreviewError("The app's Accessibility tree is too large or slow to read.")
            }
            let role: String = Self.attribute(item, kAXRoleAttribute) ?? "AXUnknown"
            let title: String = Self.attribute(item, kAXTitleAttribute) ?? ""
            let description: String = Self.attribute(item, kAXDescriptionAttribute) ?? ""
            let identifier: String = Self.attribute(item, kAXIdentifierAttribute) ?? ""
            let subrole: String = Self.attribute(item, kAXSubroleAttribute) ?? ""
            let enabled: Bool = Self.attribute(item, kAXEnabledAttribute) ?? true
            let raw: NSObject? = subrole == kAXSecureTextFieldSubrole ? nil : Self.attribute(item, kAXValueAttribute)
            let value = (raw as? String) ?? (raw as? NSNumber)?.stringValue ?? ""
            let bounds = Self.bounds(item) ?? parentBounds
            let frame = [(bounds.minX - windowBounds.minX) * sx, (bounds.minY - windowBounds.minY) * sy,
                         bounds.width * sx, bounds.height * sy].map { $0.isFinite ? Int(max(-1e8, min(1e8, $0.rounded()))) : 0 }
            elements.append(["depth": depth, "role": String(role.dropFirst(role.hasPrefix("AX") ? 2 : 0)),
                             "label": String((title.isEmpty ? description : title).prefix(512)),
                             "value": String(value.prefix(512)), "id": String(identifier.prefix(512)),
                             "disabled": !enabled, "frame": frame])
            refs.append(item)
            let children: [AXUIElement] = Self.attribute(item, kAXChildrenAttribute) ?? []
            pending.append(contentsOf: children.reversed().map { ($0, depth + 1, bounds) })
        }
        token += 1
        self.target = target
        nodes = refs
        return ["token": token, "window": target.id, "pid": target.pid, "width": Int(pixelSize.width),
                "height": Int(pixelSize.height), "elements": elements]
    }

    func act(_ target: AppWindow, token: UInt64, index: Int, text: String?) throws {
        guard self.target == target, self.token == token, index > 0, nodes.indices.contains(index) else {
            throw PreviewError("The app window changed. Run `leaf app snapshot -i` again.")
        }
        let node = nodes[index]
        let enabled: Bool = Self.attribute(node, kAXEnabledAttribute) ?? true
        guard enabled else { throw PreviewError("That element is disabled.") }
        let result: AXError
        if let text {
            let subrole: String = Self.attribute(node, kAXSubroleAttribute) ?? ""
            guard subrole != kAXSecureTextFieldSubrole else {
                throw PreviewError("Type into secure fields in the app itself.")
            }
            var settable = DarwinBoolean(false)
            guard AXUIElementIsAttributeSettable(node, kAXValueAttribute as CFString, &settable) == .success, settable.boolValue else {
                throw PreviewError("That element has no writable Accessibility value.")
            }
            result = AXUIElementSetAttributeValue(node, kAXValueAttribute as CFString, text as CFString)
        } else {
            var actions: CFArray?
            AXUIElementCopyActionNames(node, &actions)
            if (actions as? [String])?.contains(kAXPressAction) == true {
                result = AXUIElementPerformAction(node, kAXPressAction as CFString)
            } else {
                result = AXUIElementSetAttributeValue(node, kAXFocusedAttribute as CFString, kCFBooleanTrue)
            }
        }
        guard result == .success else {
            throw PreviewError("The app refused the Accessibility action (\(result.rawValue)). Run `leaf app snapshot -i` to check the window.")
        }
    }
}
