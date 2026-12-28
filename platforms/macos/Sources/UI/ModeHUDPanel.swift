import AppKit

/// 中 / 英模式切换时在光标旁短暂浮现的毛玻璃提示胶囊（约 0.65 秒自动淡出，不抢焦点）。
@MainActor
final class ModeHUDPanel {
    private final class HUDPanel: NSPanel {
        override var canBecomeKey: Bool { false }
        override var canBecomeMain: Bool { false }
    }

    private let panel: HUDPanel
    private let label: NSTextField
    private var dismissWorkItem: DispatchWorkItem?

    init() {
        let size = NSSize(width: 34, height: 34)
        let effect = NSVisualEffectView(frame: NSRect(origin: .zero, size: size))
        effect.material = .hudWindow
        effect.blendingMode = .behindWindow
        effect.state = .active
        effect.wantsLayer = true
        effect.layer?.cornerRadius = 9
        effect.layer?.cornerCurve = .continuous
        effect.layer?.masksToBounds = true
        effect.layer?.borderWidth = 0.5
        effect.layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.35).cgColor

        let text = NSTextField(labelWithString: "中")
        text.alignment = .center
        text.font = NSFont.systemFont(ofSize: 16, weight: .semibold)
        text.frame = NSRect(x: 0, y: 6, width: size.width, height: 22)
        effect.addSubview(text)

        let panel = HUDPanel(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.hidesOnDeactivate = false
        panel.level = NSWindow.Level(Int(CGWindowLevelForKey(.popUpMenuWindow)) + 2)
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .stationary]
        panel.contentView = effect

        self.panel = panel
        self.label = text
    }

    func show(isEnglish: Bool, near caretRect: NSRect, theme: MacSettings.ThemeMode) {
        dismissWorkItem?.cancel()
        switch theme {
        case .system: panel.appearance = nil
        case .light: panel.appearance = NSAppearance(named: .aqua)
        case .dark: panel.appearance = NSAppearance(named: .darkAqua)
        }
        label.stringValue = isEnglish ? "英" : "中"
        label.textColor = isEnglish ? .secondaryLabelColor : .controlAccentColor

        let anchor: NSPoint
        if caretRect == .zero {
            let m = NSEvent.mouseLocation
            anchor = NSPoint(x: m.x + 12, y: m.y - 44)
        } else {
            anchor = NSPoint(x: caretRect.minX, y: caretRect.minY - 40)
        }
        let screen = NSScreen.screens.first(where: { $0.frame.contains(anchor) }) ?? NSScreen.main
        let visible = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let x = min(max(anchor.x, visible.minX + 8), visible.maxX - 42)
        let y = min(max(anchor.y, visible.minY + 8), visible.maxY - 42)

        panel.alphaValue = 1.0
        panel.setFrameOrigin(NSPoint(x: round(x), y: round(y)))
        panel.orderFrontRegardless()

        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.22
                self.panel.animator().alphaValue = 0
            }, completionHandler: { [weak self] in
                Task { @MainActor in
                    if self?.panel.alphaValue == 0 {
                        self?.panel.orderOut(nil)
                    }
                }
            })
        }
        dismissWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.65, execute: work)
    }
}
