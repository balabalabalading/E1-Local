import AppKit
import SwiftUI

@main @MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSPopoverDelegate, NSWindowDelegate {
    private let model = Companion()
    private let audio = AudioActivity()
    private var item: NSStatusItem!
    private let menu = NSPopover()
    private var guide: NSWindow?
    private let guideProgress = GuideProgress(defaults: .standard)
    private var library: NSWindow?
    private var settings: NSWindow?
    private var ending = false
    private var lastIcon: E1StatusIcon?
    private var statusImages: [E1StatusIcon: NSImage] = [:]
    private var appearanceObserver: NSKeyValueObservation?

    static func main() {
        BluetoothPipe.runHelperIfNeeded()
        if let diagnostic = AccessCheck(arguments: Array(CommandLine.arguments.dropFirst())) {
            diagnostic.run()
            return
        }
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(.accessory)
        withExtendedLifetime(delegate) { app.run() }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        BluetoothPipe.register()
        installCommands()
        item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = item.button {
            button.target = self
            button.action = #selector(toggleMenu)
            button.sendAction(on: [.leftMouseUp, .rightMouseUp])
            appearanceObserver = button.observe(\.effectiveAppearance, options: [.new]) { [weak self] _, _ in
                Task { @MainActor in self?.signal() }
            }
        }
        menu.behavior = .transient
        menu.animates = false
        menu.delegate = self
        let controller = NSHostingController(rootView: MenuPanel(model: model))
        controller.sizingOptions = [.preferredContentSize]
        menu.contentViewController = controller
        model.openGuide = { [weak self] in self?.showGuide() }
        model.openSettings = { [weak self] page in self?.showSettings(page) }
        model.openLibrary = { [weak self] in self?.showLibrary() }
        model.updateIcon = { [weak self] in self?.signal() }
        signal()

        let notifications = NSWorkspace.shared.notificationCenter
        for event in [NSWorkspace.willSleepNotification, NSWorkspace.sessionDidResignActiveNotification,
                      NSWorkspace.screensDidSleepNotification] {
            notifications.addObserver(self, selector: #selector(sleeping), name: event, object: nil)
        }
        for event in [NSWorkspace.didWakeNotification, NSWorkspace.sessionDidBecomeActiveNotification,
                      NSWorkspace.screensDidWakeNotification] {
            notifications.addObserver(self, selector: #selector(waking), name: event, object: nil)
        }
        model.boot()
        if guideProgress.shouldPresent {
            DispatchQueue.main.async { [weak self] in self?.showGuide() }
        }
    }

    private func signal() {
        audio.setActive(model.live && !model.suspended)
        guard let button = item?.button else { return }
        let state: E1StatusIcon.State = model.live ? .live : model.transferring ? .syncing : model.keysWaiting ? .attention : .idle
        let dark = button.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let icon = E1StatusIcon(state: state, dark: dark)
        let title = "E1 Local · " + model.phase
        if icon != lastIcon {
            let image = statusImages[icon] ?? icon.makeImage()
            statusImages[icon] = image
            button.image = image
            lastIcon = icon
        }
        if button.toolTip != title {
            button.toolTip = title
            button.setAccessibilityLabel(title)
        }
    }

    @objc private func sleeping() { model.sleep() }
    @objc private func waking() { model.wake() }

    @objc private func toggleMenu() {
        if NSApp.currentEvent?.type == .rightMouseUp || NSApp.currentEvent?.modifierFlags.contains(.control) == true {
            menu.performClose(nil)
            let shortcuts = appCommands()
            item.menu = shortcuts
            item.button?.performClick(nil)
            item.menu = nil
        } else if menu.isShown { menu.performClose(nil) }
        else { showPanel() }
    }

    private func showPanel() {
        guard let button = item.button, button.window?.isVisible == true else { showLibrary(); return }
        model.popoverVisible = true
        NSApp.activate()
        menu.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        if !menu.isShown { model.hideMenu(); showLibrary(); return }
        model.foreground()
    }

    func popoverDidClose(_ notification: Notification) { model.hideMenu() }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { showPanel() }
        else if !menu.isShown {
            [settings, library, guide].compactMap { $0 }.first(where: { $0.isVisible })?.makeKeyAndOrderFront(nil)
        }
        return true
    }

    private func window<V: View>(_ view: V, title: String, id: String, size: CGSize) -> NSWindow {
        let frame = NSRect(x: 0, y: 0, width: size.width, height: size.height)
        let window = NSWindow(contentRect: frame, styleMask: [.titled, .closable, .resizable, .miniaturizable],
                              backing: .buffered, defer: false)
        window.title = title
        window.isReleasedWhenClosed = false
        window.delegate = self
        let content = NSHostingView(rootView: view)
        content.sizingOptions = [.minSize]
        window.contentView = content
        window.setContentSize(frame.size)
        window.center()
        window.setFrameAutosaveName(id)
        return window
    }

    @objc private func showGuide() {
        if guide == nil {
            let view = GettingStarted(model: model) { [weak self] in self?.guide?.close() }
            let panel = window(view, title: "E1 Local · 使用指南", id: "GettingStartedV2", size: HostLayout.guide)
            panel.styleMask.remove(.resizable)
            guide = panel
        }
        menu.performClose(nil)
        NSApp.activate()
        model.guideVisible = true
        guide?.makeKeyAndOrderFront(nil)
        if guide?.isVisible == true { guideProgress.markPresented() }
    }

    @objc private func showLibrary() {
        if library == nil { library = window(Library(model: model), title: "E1 Local · 录音库", id: "Library", size: HostLayout.library) }
        model.libraryVisible = true
        menu.performClose(nil)
        NSApp.activate()
        library?.makeKeyAndOrderFront(nil)
        model.foreground()
    }

    @objc private func preferences() { showSettings(.device) }
    private func showSettings(_ page: Pane) {
        model.pane = page
        if settings == nil { settings = window(Preferences(model: model), title: "E1 Local · 设置", id: "Settings", size: HostLayout.settings) }
        model.settingsVisible = true
        menu.performClose(nil)
        NSApp.activate()
        settings?.makeKeyAndOrderFront(nil)
        model.foreground()
    }

    func windowWillClose(_ notification: Notification) {
        guard let window = notification.object as? NSWindow else { return }
        if window === library {
            model.libraryVisible = false
            model.stopPreview()
            if model.state?.archive.preview == true && model.transferring { model.cancel() }
        }
        if window === settings { model.settingsVisible = false }
        if window === guide {
            model.guideVisible = false
            model.requestedPage = nil
            guide = nil
        }
    }

    private func appCommands() -> NSMenu {
        let result = NSMenu()
        let open = result.addItem(withTitle: "录音库…", action: #selector(showLibrary), keyEquivalent: "l")
        open.target = self
        let prefs = result.addItem(withTitle: "设置…", action: #selector(preferences), keyEquivalent: ",")
        prefs.target = self
        let help = result.addItem(withTitle: "使用指南…", action: #selector(showGuide), keyEquivalent: "")
        help.target = self
        result.addItem(.separator())
        result.addItem(withTitle: "退出 E1 Local", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        return result
    }

    private func installCommands() {
        let root = NSMenu()
        let app = NSMenuItem()
        app.submenu = appCommands()
        root.addItem(app)
        let edit = NSMenuItem()
        let commands = NSMenu(title: "编辑")
        for (title, action, key) in [("剪切", #selector(NSText.cut(_:)), "x"), ("拷贝", #selector(NSText.copy(_:)), "c"),
                                      ("粘贴", #selector(NSText.paste(_:)), "v"), ("全选", #selector(NSText.selectAll(_:)), "a")] {
            commands.addItem(withTitle: title, action: action, keyEquivalent: key)
        }
        commands.addItem(.separator())
        commands.addItem(withTitle: "关闭窗口", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        edit.submenu = commands
        root.addItem(edit)
        NSApp.mainMenu = root
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard !ending else { return .terminateLater }
        ending = true
        Task {
            await model.shutdown()
            audio.setActive(false)
            BluetoothPipe.closeAll()
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }
}
