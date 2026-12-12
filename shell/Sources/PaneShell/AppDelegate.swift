import AppKit
import SwiftUI

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private var statusItem: NSStatusItem!
    private let statusMenu = StatusMenu()
    private let events = SystemEvents()
    private var editor: ProfileEditorWindow?
    private var settings: SettingsWindowController?
    private var shownAxPrompt = false
    /// Full-colour app icons over the template image in the button.
    private let iconOverlay = PassThroughImageView()

    func applicationDidFinishLaunching(_ notification: Notification) {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.button?.image = StatusIconRenderer.placeholder()
        statusItem.button?.imagePosition = .imageOnly
        statusItem.button?.toolTip = "Pane"
        statusItem.menu = statusMenu.menu
        if let button = statusItem.button {
            // Same bounds, centred, unscaled: lines up with the button's image.
            iconOverlay.frame = button.bounds
            iconOverlay.autoresizingMask = [.width, .height]
            iconOverlay.imageScaling = .scaleNone
            iconOverlay.imageAlignment = .alignCenter
            button.addSubview(iconOverlay)
        }
        NoticeHUD.shared.anchor = statusItem.button
        statusMenu.openEditor = { [weak self] in self?.showEditor() }
        statusMenu.openSettings = { [weak self] in self?.showSettings() }
        statusMenu.reviewDrift = { [weak self] name in self?.reviewDrift(name) }

        let core = PaneCore.shared
        core.onSnapshot = { [weak self] s in
            self?.redrawIcon(s)
            self?.editor?.model.snapshot = s
            FocusBorder.shared.update(s)
        }
        core.onRequest = { [weak self] r in self?.handle(request: r) }
        if let err = core.start() {
            let a = NSAlert()
            a.messageText = "Pane could not start"
            a.informativeText = err
            a.runModal()
            NSApp.terminate(nil)
            return
        }
        events.start()
        UpdateChecker.shared.start()
    }

    func applicationWillTerminate(_ notification: Notification) {
        // Unpark every window before we go (bounded to ~3 s by the core).
        PaneCore.shared.shutdown()
    }

    private func handle(request r: [String: Any]) {
        switch r["request"] as? String {
        case "launch_app":
            guard let bundle = r["bundle_id"] as? String, let id = r["request_id"] as? Int else { return }
            launch(bundle: bundle, args: r["args"] as? [String] ?? [], requestId: id)
        case "notice":
            if let m = r["message"] as? String { NoticeHUD.shared.show(m) }
        case "gesture_overlay":
            guard let frame = GestureOverlay.rect(r["frame"]) else { return }
            GestureOverlay.shared.show(
                frame: frame,
                target: GestureOverlay.rect(r["target"]),
                label: r["label"] as? String ?? ""
            )
        case "gesture_overlay_hide":
            GestureOverlay.shared.hide()
        case "open_editor":
            showEditor()
        case "profile_picker":
            statusMenu.popUpProfilePicker()
        case "palette":
            CommandPalette.shared.toggle()
        case "ax_permission_missing":
            if !shownAxPrompt {
                shownAxPrompt = true
                // macOS shows its own prompt first; explain only if still missing.
                DispatchQueue.main.asyncAfter(deadline: .now() + 2) {
                    MainActor.assumeIsolated {
                        if !Permissions.accessibilityGranted { Permissions.explain() }
                    }
                }
            }
        default:
            break
        }
    }

    private func launch(bundle: String, args: [String], requestId: Int) {
        guard let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundle) else {
            PaneCore.shared.event(["event": "app_open_result", "request_id": requestId, "ok": false, "error": "not installed"])
            return
        }
        let cfg = NSWorkspace.OpenConfiguration()
        cfg.activates = false
        cfg.arguments = args
        NSWorkspace.shared.openApplication(at: url, configuration: cfg) { _, error in
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    var ev: [String: Any] = ["event": "app_open_result", "request_id": requestId, "ok": error == nil]
                    if let error { ev["error"] = error.localizedDescription }
                    PaneCore.shared.event(ev)
                }
            }
        }
    }

    private func redrawIcon(_ snapshot: Snapshot? = nil) {
        guard let button = statusItem.button else { return }
        let s = snapshot ?? PaneCore.shared.snapshot
        let r = StatusIconRenderer.render(s)
        button.image = r.image
        iconOverlay.image = r.icons
        button.toolTip = s?.profile_drift == true
            ? "Pane: the desk differs from “\(s?.active_profile ?? "")”"
            : "Pane"
    }

    func showEditor() {
        if editor == nil { editor = ProfileEditorWindow() }
        editor?.model.snapshot = PaneCore.shared.snapshot
        editor?.show()
    }

    /// Open the editor on the diff between the desk and saved profile `name`.
    func reviewDrift(_ name: String) {
        showEditor()
        editor?.model.compareWithDesk(name)
    }

    func showSettings() {
        if settings == nil { settings = SettingsWindowController() }
        settings?.show()
    }
}

/// An image view that never takes the mouse, so clicks reach the status button.
private final class PassThroughImageView: NSImageView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}
