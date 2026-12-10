import AppKit

let environment = ProcessInfo.processInfo.environment
signal(SIGPIPE, SIG_IGN)
let app = NSApplication.shared

// `leaf design shot`: draw the canvas off screen, save a PNG and quit.
if environment["LEAF_DESIGN_SHOT"] != nil {
    DesignShot.run()
}

// Drawn by the terminal (src/browser/surface.swift): the window is off
// screen, so no Dock icon and no activation either.
if environment["LEAF_BROWSER_SURFACE"] == "terminal" {
    app.setActivationPolicy(.prohibited)
    let surface = Surface(output: LeafOutput())
    // Its menu bar is never shown; it gives the ⌘ shortcuts their actions.
    let menus = AppDelegate(browser: surface.browser)
    app.mainMenu = menus.menu()
    DispatchQueue.main.async { surface.start() }
    // The frame timer and stdin handler hold `surface` weakly, and the menu
    // items target `menus` weakly. Swift may free a local after its last
    // use, and the release compiler did: the page loaded, but no frame was
    // sent and input was dropped (#119). Keep both until the app quits.
    withExtendedLifetime((surface, menus)) { app.run() }
    exit(0)
}

guard let session = environment["REX_SESSION"], !session.isEmpty,
      let block = environment["REX_BLOCK"], !block.isEmpty else {
    FileHandle.standardError.write(Data("leaf: the browser needs REX_SESSION and REX_BLOCK; open it from a Rex pane.\n".utf8))
    exit(1)
}
app.setActivationPolicy(.accessory)
let browser = Browser(host: .rex(session: session, block: block))
let delegate = AppDelegate(browser: browser)
app.delegate = delegate
app.run()
