// Leaf Links: the default app for Markdown while `leaf rex links on` is set
// (src/links.rs writes its Info.plist). A file cmd-clicked in Rex goes to
// `leaf rex links open`, which opens it in a Leaf pane beside the focused
// pane. Any other file goes to the app that was the default before. It's a
// background-only app, so it never takes focus from Rex, and it quits once
// the files are handed on.
//
// `leaf-links handler` prints the default app for Markdown and
// `leaf-links set-handler ID` changes it, for `leaf rex links on` and `off`.

import AppKit
import UniformTypeIdentifiers

let markdown = UTType("net.daringfireball.markdown")!

@main
enum LeafLinks {
  static func main() {
    let args = Array(CommandLine.arguments.dropFirst())
    switch args.first {
    case "handler":
      let app = NSWorkspace.shared.urlForApplication(toOpen: markdown)
      print(app.flatMap { Bundle(url: $0)?.bundleIdentifier } ?? "")
    case "set-handler" where args.count == 2:
      exit(setHandler(args[1]) ? 0 : 1)
    default:
      let delegate = Delegate()
      NSApplication.shared.delegate = delegate
      NSApplication.shared.run()
    }
  }

  /// Makes the app `bundleID` the default for Markdown. macOS may ask the
  /// person to confirm first.
  static func setHandler(_ bundleID: String) -> Bool {
    guard let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleID) else {
      FileHandle.standardError.write("no app has the identifier \(bundleID)\n".data(using: .utf8)!)
      return false
    }
    var finished = false
    var failure: Error?
    NSWorkspace.shared.setDefaultApplication(at: app, toOpen: markdown) { error in
      DispatchQueue.main.async {
        failure = error
        finished = true
      }
    }
    let deadline = Date().addingTimeInterval(120)
    while !finished && Date() < deadline {
      RunLoop.current.run(until: Date().addingTimeInterval(0.05))
    }
    if let failure {
      FileHandle.standardError.write("\(failure.localizedDescription)\n".data(using: .utf8)!)
    }
    return finished && failure == nil
  }
}

final class Delegate: NSObject, NSApplicationDelegate {
  let info = Bundle.main.infoDictionary ?? [:]
  /// Files are handed on one at a time, off the main thread, since leaf
  /// waits on Rex.
  let work = DispatchQueue(label: "leaf-links")
  /// Files not handed on yet. Read and written on the main thread only.
  var pending = 0
  var quit: DispatchWorkItem?

  func application(_ application: NSApplication, open urls: [URL]) {
    let front = NSWorkspace.shared.frontmostApplication
    let rex =
      front?.bundleIdentifier?.hasPrefix("com.superlogical.rex") == true
      ? front?.processIdentifier : nil
    pending += urls.count
    quit?.cancel()
    for file in urls {
      work.async {
        if !self.openInLeaf(file, rex: rex) { self.handOn(file) }
        DispatchQueue.main.async {
          self.pending -= 1
          self.quitWhenIdle()
        }
      }
    }
  }

  func applicationDidFinishLaunching(_ notification: Notification) {
    quitWhenIdle()
  }

  /// Quits a moment after the last file is handed on, so a file macOS sends
  /// in the meantime is still taken.
  func quitWhenIdle() {
    quit?.cancel()
    guard pending == 0 else { return }
    let item = DispatchWorkItem { NSApp.terminate(nil) }
    quit = item
    DispatchQueue.main.asyncAfter(deadline: .now() + 1, execute: item)
  }

  /// Sends `file` to leaf when the Rex app `rex` was in front, with the
  /// clipboard put back as it was, since leaf reads the focused pane's ID
  /// from it. Runs on `work`.
  func openInLeaf(_ file: URL, rex: pid_t?) -> Bool {
    guard let rex, let leaf = info["LeafBinary"] as? String else { return false }
    let (saved, before) = DispatchQueue.main.sync { () -> ([NSPasteboardItem], Int) in
      let board = NSPasteboard.general
      let items = (board.pasteboardItems ?? []).map { item -> NSPasteboardItem in
        let copy = NSPasteboardItem()
        for type in item.types {
          if let data = item.data(forType: type) { copy.setData(data, forType: type) }
        }
        return copy
      }
      return (items, board.changeCount)
    }
    let opened = run(leaf, ["rex", "links", "open", String(rex), file.path])
    DispatchQueue.main.sync {
      let board = NSPasteboard.general
      if board.changeCount != before {
        board.clearContents()
        if !saved.isEmpty { board.writeObjects(saved) }
      }
    }
    return opened
  }

  /// Opens `file` in the app that was the default for Markdown before.
  func handOn(_ file: URL) {
    let fallback = info["LeafLinksFallback"] as? String ?? "com.apple.TextEdit"
    _ = run("/usr/bin/open", ["-b", fallback, file.path])
  }

  func run(_ program: String, _ args: [String]) -> Bool {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: program)
    process.arguments = args
    process.standardOutput = FileHandle.nullDevice
    process.standardError = FileHandle.nullDevice
    guard (try? process.run()) != nil else { return false }
    process.waitUntilExit()
    return process.terminationStatus == 0
  }
}
