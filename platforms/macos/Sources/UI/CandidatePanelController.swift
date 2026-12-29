import AppKit
import SwiftUI

/// 悬浮候选窗的不可变值渲染快照（同步驱动 NSHostingView 尺寸测量，杜绝 @ObservedObject 异步延迟导致的候选词缩略 `...`）。
struct CandidatePanelModel: Equatable {
    var view: MacIMEView = .idle
    var appearance: MacSettings.Appearance = MacSettings.Appearance()
    var downloadBanner: String?
}

@MainActor
final class CandidatePanelCallbacks {
    var onSelectCandidate: ((Int) -> Void)?
    var onTapSyllable: ((Int) -> Void)?
    var onCommitFullSentence: (() -> Void)?
    var onPageUp: (() -> Void)?
    var onPageDown: (() -> Void)?
}

/// 非激活毛玻璃悬浮候选窗（不抢占宿主应用焦点、支持横竖排、支持音节内精确光标、永不缩略候选词、支持多屏防裁切）。
@MainActor
final class CandidatePanelController {
    private final class FloatingPanel: NSPanel {
        override var canBecomeKey: Bool { false }
        override var canBecomeMain: Bool { false }
    }

    private let panel: FloatingPanel
    private let effectView: NSVisualEffectView
    private let hostingView: NSHostingView<CandidatePanelContentView>
    let callbacks = CandidatePanelCallbacks()
    private var lastCaretRect: NSRect = .zero

    var currentPanelFrame: NSRect { panel.frame }
    var currentHostingFittingSize: NSSize { hostingView.fittingSize }

    init() {
        let initialView = CandidatePanelContentView(model: CandidatePanelModel(), callbacks: callbacks)
        let hosting = NSHostingView(rootView: initialView)
        hosting.sizingOptions = [.intrinsicContentSize]
        hosting.translatesAutoresizingMaskIntoConstraints = false

        let effect = NSVisualEffectView()
        effect.material = .popover
        effect.blendingMode = .behindWindow
        effect.state = .active
        effect.wantsLayer = true
        effect.layer?.cornerRadius = 11
        effect.layer?.cornerCurve = .continuous
        effect.layer?.masksToBounds = true
        effect.layer?.borderWidth = 0.5
        effect.layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.35).cgColor
        effect.addSubview(hosting)

        NSLayoutConstraint.activate([
            hosting.leadingAnchor.constraint(equalTo: effect.leadingAnchor),
            hosting.trailingAnchor.constraint(equalTo: effect.trailingAnchor),
            hosting.topAnchor.constraint(equalTo: effect.topAnchor),
            hosting.bottomAnchor.constraint(equalTo: effect.bottomAnchor),
        ])

        let panel = FloatingPanel(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 68),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = false
        panel.isFloatingPanel = true
        panel.level = NSWindow.Level(Int(CGWindowLevelForKey(.popUpMenuWindow)) + 1)
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .stationary]
        panel.contentView = effect

        self.panel = panel
        self.effectView = effect
        self.hostingView = hosting
    }

    func update(
        view: MacIMEView,
        appearance: MacSettings.Appearance,
        downloadBanner: String?,
        caretRect: NSRect?
    ) {
        if let caretRect, caretRect != .zero {
            lastCaretRect = caretRect
        }
        guard view.visible, (!view.visibleCandidates.isEmpty || !view.preeditText.isEmpty) else {
            hide()
            return
        }

        applyTheme(appearance.theme)

        let screen = targetScreen(for: lastCaretRect)
        let visibleFrame = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let maxPanelWidth = max(480, visibleFrame.width - 24)
        let maxPanelHeight = max(240, visibleFrame.height - 40)

        var effectiveAppearance = appearance
        let model = CandidatePanelModel(
            view: view,
            appearance: effectiveAppearance,
            downloadBanner: downloadBanner
        )
        var measured = measureContent(model: model)

        // 若横排在超长整句下超过当前屏幕可用宽度，自动临时折为竖排展示，绝不把候选词截断成 "..."
        if effectiveAppearance.orientation == .horizontal && measured.width > maxPanelWidth {
            effectiveAppearance.orientation = .vertical
            let verticalModel = CandidatePanelModel(
                view: view,
                appearance: effectiveAppearance,
                downloadBanner: downloadBanner
            )
            measured = measureContent(model: verticalModel)
        }

        let width = ceil(max(140, min(measured.width, maxPanelWidth)))
        let height = ceil(max(40, min(measured.height, maxPanelHeight)))
        let targetOrigin = computeOrigin(
            panelSize: NSSize(width: width, height: height),
            caretRect: lastCaretRect,
            visibleFrame: visibleFrame
        )
        panel.setFrame(NSRect(origin: targetOrigin, size: NSSize(width: width, height: height)), display: true)
        if !panel.isVisible {
            panel.orderFrontRegardless()
        }
    }

    func hide() {
        if panel.isVisible {
            panel.orderOut(nil)
        }
    }

    private func measureContent(model: CandidatePanelModel) -> NSSize {
        // 直接替换值类型 rootView 并刷新固有尺寸，保证异步 AI 加上 ✦ 星标或候选变长时同步拿到新宽度
        hostingView.rootView = CandidatePanelContentView(model: model, callbacks: callbacks)
        hostingView.invalidateIntrinsicContentSize()
        hostingView.layoutSubtreeIfNeeded()
        let intrinsic = hostingView.intrinsicContentSize
        let fitting = hostingView.fittingSize
        let w = max(intrinsic.width.isFinite && intrinsic.width > 0 ? intrinsic.width : 0, fitting.width)
        let h = max(intrinsic.height.isFinite && intrinsic.height > 0 ? intrinsic.height : 0, fitting.height)
        return NSSize(width: w, height: h)
    }

    private func applyTheme(_ mode: MacSettings.ThemeMode) {
        switch mode {
        case .system:
            panel.appearance = nil
        case .light:
            panel.appearance = NSAppearance(named: .aqua)
        case .dark:
            panel.appearance = NSAppearance(named: .darkAqua)
        }
        effectView.layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.35).cgColor
    }

    private func targetScreen(for caretRect: NSRect) -> NSScreen? {
        let point = (caretRect == .zero) ? NSEvent.mouseLocation : caretRect.origin
        return NSScreen.screens.first(where: { $0.frame.contains(point) })
            ?? NSScreen.main
            ?? NSScreen.screens.first
    }

    private func computeOrigin(panelSize: NSSize, caretRect: NSRect, visibleFrame: NSRect) -> NSPoint {
        let anchor: NSRect
        if caretRect.width == 0 && caretRect.height == 0 && caretRect.origin == .zero {
            let mouse = NSEvent.mouseLocation
            anchor = NSRect(x: mouse.x, y: mouse.y - 20, width: 1, height: 18)
        } else {
            anchor = caretRect
        }

        let gap: CGFloat = 6
        let margin: CGFloat = 8

        var x = anchor.minX
        if x + panelSize.width > visibleFrame.maxX - margin {
            x = visibleFrame.maxX - panelSize.width - margin
        }
        if x < visibleFrame.minX + margin {
            x = visibleFrame.minX + margin
        }

        var y = anchor.minY - panelSize.height - gap
        if y < visibleFrame.minY + margin {
            let aboveY = anchor.maxY + gap
            if aboveY + panelSize.height <= visibleFrame.maxY - margin {
                y = aboveY
            } else {
                y = visibleFrame.minY + margin
            }
        }
        return NSPoint(x: round(x), y: round(y))
    }
}

private struct CandidatePanelContentView: View {
    let model: CandidatePanelModel
    let callbacks: CandidatePanelCallbacks

    private var view: MacIMEView { model.view }
    private var appearance: MacSettings.Appearance { model.appearance }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if shouldShowTopBar {
                topBar
            }
            if appearance.orientation == .horizontal {
                horizontalCandidatesRow
            } else {
                verticalCandidatesList
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .fixedSize(horizontal: true, vertical: true)
    }

    private var shouldShowTopBar: Bool {
        appearance.showPinyinInPanel
            || view.fullSentenceSelected
            || view.fullSentenceParts.contains(where: \.isPinned)
            || view.activeSyllableIndex != nil
            || view.cursorBytePos < (view.syllableSpans.last?.end ?? 0)
            || model.downloadBanner != nil
    }

    private var topBar: some View {
        HStack(spacing: 8) {
            if view.fullSentenceSelected || view.fullSentenceParts.contains(where: \.isPinned) {
                Button(action: { callbacks.onCommitFullSentence?() }) {
                    HStack(spacing: 0) {
                        ForEach(Array(view.fullSentenceParts.enumerated()), id: \.offset) { _, part in
                            Text(part.text)
                                .font(.system(size: max(12, appearance.fontSize - 1), weight: part.isPinned ? .semibold : .regular))
                                .foregroundStyle(
                                    view.fullSentenceSelected
                                        ? Color.white
                                        : (part.isPinned ? Color.accentColor : Color.primary)
                                )
                                .fixedSize(horizontal: true, vertical: false)
                        }
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(
                        RoundedRectangle(cornerRadius: 5, style: .continuous)
                            .fill(view.fullSentenceSelected ? Color.accentColor : Color.primary.opacity(0.06))
                    )
                }
                .buttonStyle(.plain)
            }

            syllableStrip

            Spacer(minLength: 8)

            if let banner = model.downloadBanner {
                Text(banner)
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(Color.primary.opacity(0.06)))
            }

            if view.totalPages > 1 {
                pagerControls
            }
        }
    }

    @ViewBuilder
    private var syllableStrip: some View {
        let pieces = PinyinCursorLayout.buildSyllablePieces(for: view)
        if !pieces.isEmpty {
            HStack(spacing: 0) {
                ForEach(pieces, id: \.index) { piece in
                    HStack(spacing: 0) {
                        if piece.index > 0 {
                            Text("'")
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(.tertiary)
                                .padding(.horizontal, 1)
                        }
                        syllableTokenView(piece)
                            .onTapGesture {
                                callbacks.onTapSyllable?(piece.index)
                            }
                    }
                }
            }
            .fixedSize(horizontal: true, vertical: false)
        } else if !view.preeditText.isEmpty {
            Text(view.preeditText)
                .font(.system(size: 12.5, design: .rounded))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: true, vertical: false)
        }
    }

    private func syllableTokenView(_ piece: PinyinCursorLayout.SyllableRenderPiece) -> some View {
        let font = Font.system(size: 12.5, weight: piece.isActiveSyllable ? .semibold : .regular, design: .rounded)
        let textColor = piece.isActiveSyllable ? Color.accentColor : Color.secondary

        return HStack(spacing: 0) {
            if piece.caretCharOffset != nil {
                if !piece.prefixBeforeCaret.isEmpty {
                    Text(piece.prefixBeforeCaret)
                        .font(font)
                        .foregroundStyle(textColor)
                        .fixedSize(horizontal: true, vertical: false)
                }
                Rectangle()
                    .fill(Color.accentColor)
                    .frame(width: 1.6, height: 13)
                    .padding(.horizontal, 0.5)
                if !piece.suffixAfterCaret.isEmpty {
                    Text(piece.suffixAfterCaret)
                        .font(font)
                        .foregroundStyle(textColor)
                        .fixedSize(horizontal: true, vertical: false)
                }
            } else {
                Text(piece.codeKey)
                    .font(font)
                    .foregroundStyle(textColor)
                    .fixedSize(horizontal: true, vertical: false)
            }
        }
        .padding(.horizontal, piece.isActiveSyllable ? 3 : 1)
        .padding(.vertical, 0.5)
        .background(
            RoundedRectangle(cornerRadius: 3.5, style: .continuous)
                .fill(piece.isActiveSyllable ? Color.accentColor.opacity(0.14) : Color.clear)
        )
    }

    private var horizontalCandidatesRow: some View {
        HStack(spacing: 4) {
            ForEach(Array(view.visibleCandidates.enumerated()), id: \.offset) { idx, cand in
                CandidateItemButton(
                    indexInPage: idx,
                    candidate: cand,
                    isSelected: !view.fullSentenceSelected && idx == view.selectedCandidateIndex,
                    fontSize: appearance.fontSize,
                    isVertical: false
                ) {
                    let global = view.pageIndex * view.pageSize + idx
                    callbacks.onSelectCandidate?(global)
                }
            }
            if !shouldShowTopBar && view.totalPages > 1 {
                pagerControls
                    .padding(.leading, 4)
            }
        }
        .fixedSize(horizontal: true, vertical: false)
    }

    private var verticalCandidatesList: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(view.visibleCandidates.enumerated()), id: \.offset) { idx, cand in
                CandidateItemButton(
                    indexInPage: idx,
                    candidate: cand,
                    isSelected: !view.fullSentenceSelected && idx == view.selectedCandidateIndex,
                    fontSize: appearance.fontSize,
                    isVertical: true
                ) {
                    let global = view.pageIndex * view.pageSize + idx
                    callbacks.onSelectCandidate?(global)
                }
            }
        }
        .frame(minWidth: 180)
    }

    private var pagerControls: some View {
        HStack(spacing: 3) {
            Button(action: { callbacks.onPageUp?() }) {
                Image(systemName: "chevron.left")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(view.pageIndex > 0 ? .secondary : .quaternary)
            }
            .buttonStyle(.plain)
            .disabled(view.pageIndex == 0)

            Text("\(view.pageIndex + 1)/\(view.totalPages)")
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: true, vertical: false)

            Button(action: { callbacks.onPageDown?() }) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(view.pageIndex + 1 < view.totalPages ? .secondary : .quaternary)
            }
            .buttonStyle(.plain)
            .disabled(view.pageIndex + 1 >= view.totalPages)
        }
        .fixedSize(horizontal: true, vertical: false)
    }
}

private struct CandidateItemButton: View {
    let indexInPage: Int
    let candidate: MacIMECandidate
    let isSelected: Bool
    let fontSize: Double
    let isVertical: Bool
    let action: () -> Void

    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text("\(indexInPage + 1)")
                    .font(.system(size: max(11, fontSize - 3), weight: .medium, design: .rounded))
                    .foregroundStyle(isSelected ? Color.white.opacity(0.88) : Color.secondary)
                    .fixedSize(horizontal: true, vertical: false)

                Text(candidate.text)
                    .font(.system(size: fontSize, weight: isSelected ? .medium : .regular))
                    .foregroundStyle(isSelected ? Color.white : Color.primary)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .layoutPriority(2)

                if let hint = candidate.pronunciationHint, !hint.isEmpty {
                    Text(hint)
                        .font(.system(size: max(10, fontSize - 4)))
                        .foregroundStyle(isSelected ? Color.white.opacity(0.75) : Color.secondary)
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                }

                if candidate.isCompletion {
                    Text("联想")
                        .font(.system(size: 9.5, weight: .medium))
                        .foregroundStyle(isSelected ? Color.white.opacity(0.9) : Color.accentColor)
                        .fixedSize(horizontal: true, vertical: false)
                        .padding(.horizontal, 4)
                        .padding(.vertical, 1)
                        .background(
                            Capsule().fill(isSelected ? Color.white.opacity(0.22) : Color.accentColor.opacity(0.12))
                        )
                } else if candidate.isAIHighlight {
                    Image(systemName: "sparkle")
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(isSelected ? Color.white : Color.accentColor)
                }

                if isVertical {
                    Spacer(minLength: 8)
                }
            }
            .padding(.horizontal, 7)
            .padding(.vertical, isVertical ? 4 : 3.5)
            .frame(maxWidth: isVertical ? .infinity : nil, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(backgroundColor)
            )
        }
        .buttonStyle(.plain)
        .fixedSize(horizontal: !isVertical, vertical: true)
        .onHover { hovering in
            isHovered = hovering
        }
    }

    private var backgroundColor: Color {
        if isSelected {
            return Color.accentColor
        }
        if isHovered {
            return Color.primary.opacity(0.08)
        }
        return Color.clear
    }
}
