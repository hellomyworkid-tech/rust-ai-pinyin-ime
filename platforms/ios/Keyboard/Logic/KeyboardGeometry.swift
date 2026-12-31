import CoreGraphics

/// 折叠屏姿态判定（不依赖 UIKit，便于单元测试覆盖各机型与姿态）
enum KeyboardPosture {
    /// 判断当前是否处于折叠屏展开内屏（如 iPhone Duo）：
    /// - iPhone Duo 展开内屏：默认书本态 `951×669pt`、旋转 90° 后 `669×951pt`，横纵 SizeClass 均为 `.regular`；
    /// - iPhone Duo 合盖外屏竖屏：`466×678pt`（`compact × regular`），保持常规单块键盘；
    /// - 直板机与合盖外屏横屏：`verticalSizeClass == .compact`，走紧凑横屏布局；
    /// - 兜底：若宿主应用未升级新 SDK 上报 `regular` 横向 SizeClass，但在非紧凑竖高下宽度已达 `≥ 580pt`，同样视作展开内屏。
    static func isUnfolded(horizontalIsRegular: Bool, verticalIsCompact: Bool, width: CGFloat) -> Bool {
        if verticalIsCompact {
            return false
        }
        if horizontalIsRegular {
            return true
        }
        return width >= 580
    }
}

/// 按键排布：给定键位和可用区域，算出每个键的可见框和触摸框。
/// 触摸框把键之间的缝也分给相邻的键，手指落在缝里也有反应。
enum KeyboardGeometry {
    struct Metrics: Equatable {
        /// 左右边距（横屏时再加上安全区）
        var sideInset: CGFloat
        /// 键与键的水平间距
        var gap: CGFloat
        /// 上下两行键之间的间距
        var rowGap: CGFloat

        // 行距的默认值。KeyboardView 实际按行高的两成取（竖屏行高 54 时 11、横屏 40 时 8），
        // 键高约占行高的八成，和系统键盘相近（54 里键高 42）
        static let portrait = Metrics(sideInset: 3, gap: 6, rowGap: 11)
        static let landscape = Metrics(sideInset: 3, gap: 6, rowGap: 8)
    }

    struct SplitMetrics: Equatable {
        /// 左右半区离屏幕边缘（扣除安全区后）的外边距
        var outerInset: CGFloat = 8
        /// 半区内部左右内边距（半区底板边缘到键帽的距离）
        var bankPadding: CGFloat = 6
        /// 键与键的水平间距
        var gap: CGFloat = 6
        /// 上下两行键之间的间距
        var rowGap: CGFloat = 10
        /// 单侧半区最大宽度（避免在 951pt 书本展开态下把键拉得过宽导致拇指够不到内侧键）
        var maxBankWidth: CGFloat = 336
        /// 左右半区之间的最小空白中缝宽度（避开折叠中轴折痕）
        var minCenterGap: CGFloat = 72
        /// 内侧边缘键向中缝延伸的容错触摸宽度
        var innerTouchSlop: CGFloat = 14
        /// 非对称左右安全区（iPhone Duo 铰链与屏下角落镜头可能导致左右安全区不对称）
        var leftSafeInset: CGFloat = 0
        var rightSafeInset: CGFloat = 0
    }

    struct KeyFrame: Equatable {
        let row: Int
        let index: Int
        let frame: CGRect
        let touchFrame: CGRect
    }

    struct SplitLayoutResult: Equatable {
        let leftBankFrame: CGRect
        let rightBankFrame: CGRect
        let frames: [KeyFrame]
    }

    struct NineKeyMetrics: Equatable {
        var sideInset: CGFloat = 4
        var gap: CGFloat = 6
        var rowGap: CGFloat = 8
        /// 是否显示左侧竖条（标点或音节筛选）；直板与展开屏均开启
        var showsSideRail: Bool = true
    }

    struct NineKeyLayoutResult: Equatable {
        /// 左侧竖条（占 Col 0 的第 0–2 行）
        let sideRailFrame: CGRect
        let specs: [KeySpec]
        let frames: [KeyFrame]
    }

    struct UnfoldedNineKeyFrames: Equatable {
        /// 常驻多行候选与联想面板区域
        let candidatePanelFrame: CGRect
        /// 标准 5 列 × 4 行九宫格按键区域
        let keypadFrame: CGRect
    }

    /// 折叠屏展开态（iPhone Duo `669–951pt`）九宫格非对称双区排布：
    /// 一侧保留手感与直板机一致的标准九宫格（宽度封顶 460pt，不跨折痕变形），另一侧整块铺开多行候选/联想面板。
    static func layoutUnfoldedNineKey(
        in bounds: CGRect,
        rightHanded: Bool,
        leftSafeInset: CGFloat = 0,
        rightSafeInset: CGFloat = 0
    ) -> UnfoldedNineKeyFrames {
        guard bounds.width > 0, bounds.height > 0 else {
            return UnfoldedNineKeyFrames(candidatePanelFrame: .zero, keypadFrame: .zero)
        }
        let outerInset: CGFloat = 8
        let centerGap: CGFloat = 10
        let leftX = bounds.minX + leftSafeInset + outerInset
        let rightMaxX = bounds.maxX - rightSafeInset - outerInset
        let usableWidth = max(1, rightMaxX - leftX)
        // 严格尊重屏幕几何中线 `bounds.midX`（折痕位置），兼容左右非对称安全区（如单侧刘海 / 灵动岛 32pt）：
        // 键区宽度受本侧到 `midX ± centerGap/2` 的真实可用宽度封顶（最高 460pt），保证不论对称还是非对称安全区、
        // 左手还是右手模式，键区与候选面板均不越过屏幕几何中线。
        let midX = bounds.midX
        let halfGap = centerGap / 2
        let sideAvailable: CGFloat = rightHanded
            ? floor(rightMaxX - (midX + halfGap))
            : floor((midX - halfGap) - leftX)
        let keypadWidth: CGFloat
        if sideAvailable >= 240 {
            keypadWidth = min(460, sideAvailable)
        } else if sideAvailable > 0 {
            keypadWidth = sideAvailable
        } else {
            let halfUsable = floor((usableWidth - centerGap) / 2)
            keypadWidth = min(460, max(1, halfUsable))
        }
        let panelWidth = max(1, usableWidth - centerGap - keypadWidth)

        let topPad: CGFloat = 3
        let bottomPad: CGFloat = 3
        let panelHeight = max(0, bounds.height - topPad - bottomPad)

        if rightHanded {
            let panelFrame = CGRect(x: leftX, y: bounds.minY + topPad, width: panelWidth, height: panelHeight)
            let keypadFrame = CGRect(x: panelFrame.maxX + centerGap, y: bounds.minY, width: keypadWidth, height: bounds.height)
            return UnfoldedNineKeyFrames(candidatePanelFrame: panelFrame, keypadFrame: keypadFrame)
        } else {
            let keypadFrame = CGRect(x: leftX, y: bounds.minY, width: keypadWidth, height: bounds.height)
            let panelFrame = CGRect(x: keypadFrame.maxX + centerGap, y: bounds.minY + topPad, width: panelWidth, height: panelHeight)
            return UnfoldedNineKeyFrames(candidatePanelFrame: panelFrame, keypadFrame: keypadFrame)
        }
    }

    /// 标准 5 列 × 4 行九宫格按键区排布（支持九宫格拼音页与九宫格数字小键盘页，右下角回车/确认键跨第 2–3 行）。
    static func layoutNineKey(
        page: KeyboardPage,
        showsGlobe: Bool,
        isComposing: Bool,
        in bounds: CGRect,
        metrics: NineKeyMetrics = NineKeyMetrics()
    ) -> NineKeyLayoutResult {
        guard bounds.width > 0, bounds.height > 0 else {
            return NineKeyLayoutResult(sideRailFrame: .zero, specs: [], frames: [])
        }
        let innerWidth = max(1, bounds.width - 2 * metrics.sideInset)
        let gap = metrics.gap
        let pitch = bounds.height / 4.0
        let keyHeight = max(1, pitch - metrics.rowGap)
        let halfRowGap = metrics.rowGap / 2.0

        // 5 列宽度比例：左侧竖栏 1.05u | 中间 3×3 各 1.55u | 右侧功能列 1.25u（共 6.95u）
        let usableCols = max(1, innerWidth - 4 * gap)
        let unit = usableCols / 6.95
        let railW = floor(1.05 * unit)
        let rightW = floor(1.25 * unit)
        let midTotal = max(3, usableCols - railW - rightW)
        let midW = floor(midTotal / 3.0)
        let midLastW = midTotal - 2 * midW

        let x0 = bounds.minX + metrics.sideInset
        let x1 = x0 + railW + gap
        let x2 = x1 + midW + gap
        let x3 = x2 + midW + gap
        let x4 = x3 + midLastW + gap
        let colXs = [x1, x2, x3]
        let colWs = [midW, midW, midLastW]

        let rowTop: (Int) -> CGFloat = { bounds.minY + CGFloat($0) * pitch }
        let keyY: (Int) -> CGFloat = { rowTop($0) + halfRowGap }

        // 左侧竖栏占第 0–2 行（与 3×3 九宫格上下严格齐平）
        let sideRailFrame = CGRect(
            x: x0,
            y: keyY(0),
            width: railW,
            height: max(1, 3 * pitch - metrics.rowGap)
        )

        var specs: [KeySpec] = []
        var frames: [KeyFrame] = []

        func appendKey(_ spec: KeySpec, row: Int, index: Int, frame: CGRect, touchFrame: CGRect) {
            specs.append(spec)
            frames.append(KeyFrame(row: row, index: index, frame: frame, touchFrame: touchFrame))
        }

        // 中间 3×3 主键区（第 0–2 行）
        let gridSpecs: [[KeySpec]]
        if page == .numbers {
            gridSpecs = [
                [KeySpec(.literal("1")), KeySpec(.literal("2")), KeySpec(.literal("3"))],
                [KeySpec(.literal("4")), KeySpec(.literal("5")), KeySpec(.literal("6"))],
                [KeySpec(.literal("7")), KeySpec(.literal("8")), KeySpec(.literal("9"))],
            ]
        } else {
            gridSpecs = [
                [
                    KeySpec(.t9Separator, swipeUp: isComposing ? nil : .literal("1")),
                    KeySpec(.t9Key(digit: "2", letters: "ABC"), swipeUp: .literal("2")),
                    KeySpec(.t9Key(digit: "3", letters: "DEF"), swipeUp: .literal("3")),
                ],
                [
                    KeySpec(.t9Key(digit: "4", letters: "GHI"), swipeUp: .literal("4")),
                    KeySpec(.t9Key(digit: "5", letters: "JKL"), swipeUp: .literal("5")),
                    KeySpec(.t9Key(digit: "6", letters: "MNO"), swipeUp: .literal("6")),
                ],
                [
                    KeySpec(.t9Key(digit: "7", letters: "PQRS"), swipeUp: .literal("7")),
                    KeySpec(.t9Key(digit: "8", letters: "TUV"), swipeUp: .literal("8")),
                    KeySpec(.t9Key(digit: "9", letters: "WXYZ"), swipeUp: .literal("9")),
                ],
            ]
        }

        for r in 0..<3 {
            for c in 0..<3 {
                let frame = CGRect(x: colXs[c], y: keyY(r), width: colWs[c], height: keyHeight)
                let tLeft = colXs[c] - gap / 2
                let tRight = colXs[c] + colWs[c] + gap / 2
                let touch = CGRect(x: tLeft, y: rowTop(r), width: tRight - tLeft, height: pitch)
                appendKey(gridSpecs[r][c], row: r, index: c, frame: frame, touchFrame: touch)
            }
        }

        // 右侧列（Col 4）：第 0 行 ⌫，第 1 行 重输/换行（数字页为空格），第 2–3 行跨两行 确认/搜索
        let rightTouchLeft = x4 - gap / 2
        let rightTouchW = bounds.maxX - rightTouchLeft
        appendKey(
            KeySpec(.backspace),
            row: 0,
            index: 3,
            frame: CGRect(x: x4, y: keyY(0), width: rightW, height: keyHeight),
            touchFrame: CGRect(x: rightTouchLeft, y: rowTop(0), width: rightTouchW, height: pitch)
        )

        let row1RightSpec: KeySpec
        if page == .numbers {
            row1RightSpec = KeySpec(.space)
        } else if isComposing {
            row1RightSpec = KeySpec(.t9Clear)
        } else {
            row1RightSpec = KeySpec(.literal("\n"))
        }
        appendKey(
            row1RightSpec,
            row: 1,
            index: 3,
            frame: CGRect(x: x4, y: keyY(1), width: rightW, height: keyHeight),
            touchFrame: CGRect(x: rightTouchLeft, y: rowTop(1), width: rightTouchW, height: pitch)
        )

        let tallReturnFrame = CGRect(x: x4, y: keyY(2), width: rightW, height: max(1, 2 * pitch - metrics.rowGap))
        let tallReturnTouch = CGRect(x: rightTouchLeft, y: rowTop(2), width: rightTouchW, height: 2 * pitch)
        appendKey(KeySpec(.returnKey), row: 2, index: 3, frame: tallReturnFrame, touchFrame: tallReturnTouch)

        // 底行（Row 3，铺满 Col 0..3）：
        // 拼音页：符号 | [🌐] | 123 | 空格(flexible) | 中/En
        // 数字页：符号 | [🌐] | 拼音 | 0(flexible)    | .
        let bottomSpanWidth = max(1, (x4 - gap) - x0)
        let bottomSpecs: [(KeySpec, CGFloat?)] // nil = flexible
        if page == .numbers {
            if showsGlobe {
                bottomSpecs = [
                    (KeySpec(.page(.symbols)), railW),
                    (KeySpec(.globe), floor(0.78 * unit)),
                    (KeySpec(.page(.letters)), floor(0.95 * unit)),
                    (KeySpec(.literal("0")), nil),
                    (KeySpec(.literal(".")), floor(0.92 * unit)),
                ]
            } else {
                bottomSpecs = [
                    (KeySpec(.page(.symbols)), railW),
                    (KeySpec(.page(.letters)), floor(1.05 * unit)),
                    (KeySpec(.literal("0")), nil),
                    (KeySpec(.literal(".")), floor(1.05 * unit)),
                ]
            }
        } else {
            if showsGlobe {
                bottomSpecs = [
                    (KeySpec(.page(.symbols)), railW),
                    (KeySpec(.globe), floor(0.78 * unit)),
                    (KeySpec(.page(.numbers)), floor(0.88 * unit)),
                    (KeySpec(.space), nil),
                    (KeySpec(.toggleLanguage), floor(0.95 * unit)),
                ]
            } else {
                bottomSpecs = [
                    (KeySpec(.page(.symbols)), railW),
                    (KeySpec(.page(.numbers)), floor(0.98 * unit)),
                    (KeySpec(.space), nil),
                    (KeySpec(.toggleLanguage), floor(1.05 * unit)),
                ]
            }
        }

        let bottomGaps = CGFloat(max(0, bottomSpecs.count - 1)) * gap
        let fixedSum = bottomSpecs.compactMap(\.1).reduce(0, +)
        let flexW = max(24, bottomSpanWidth - bottomGaps - fixedSum)
        var bx = x0
        for (i, entry) in bottomSpecs.enumerated() {
            let w = entry.1 ?? flexW
            let frame = CGRect(x: bx, y: keyY(3), width: w, height: keyHeight)
            let tLeft = i == 0 ? bounds.minX : bx - gap / 2
            let tRight = bx + w + gap / 2
            let touch = CGRect(x: tLeft, y: rowTop(3), width: max(0, tRight - tLeft), height: pitch)
            appendKey(entry.0, row: 3, index: i, frame: frame, touchFrame: touch)
            bx += w + gap
        }

        return NineKeyLayoutResult(sideRailFrame: sideRailFrame, specs: specs, frames: frames)
    }

    /// 一个字母键宽：第一行十个键刚好排满
    static func unitWidth(totalWidth: CGFloat, metrics: Metrics) -> CGFloat {
        max(1, (totalWidth - 2 * metrics.sideInset - 9 * metrics.gap) / 10)
    }

    /// 分离键盘单侧半区的一个字母键宽：每侧第一行五个键刚好排满
    static func splitUnitWidth(bankWidth: CGFloat, metrics: SplitMetrics) -> CGFloat {
        max(1, (bankWidth - 2 * metrics.bankPadding - 4 * metrics.gap) / 5)
    }

    static func layout(rows: [[KeySpec]], in bounds: CGRect, metrics: Metrics) -> [KeyFrame] {
        guard !rows.isEmpty, bounds.width > 0, bounds.height > 0 else { return [] }
        let unit = unitWidth(totalWidth: bounds.width, metrics: metrics)
        let pitch = bounds.height / CGFloat(rows.count)
        let keyHeight = max(1, pitch - metrics.rowGap)
        var result: [KeyFrame] = []

        for (r, row) in rows.enumerated() {
            let rowTop = bounds.minY + CGFloat(r) * pitch
            let widths = keyWidths(row, totalWidth: bounds.width, sideInset: metrics.sideInset, gap: metrics.gap, unit: unit)
            let used = widths.reduce(0, +) + CGFloat(max(0, row.count - 1)) * metrics.gap
            // 没有弹性键的行（如第二行字母）居中
            var x = bounds.minX + max(metrics.sideInset, (bounds.width - used) / 2)
            if row.contains(where: { $0.width == .flexible }) { x = bounds.minX + metrics.sideInset }

            for (i, width) in widths.enumerated() {
                let frame = CGRect(x: x, y: rowTop + metrics.rowGap / 2, width: width, height: keyHeight)
                // 触摸框：左右各分一半缝；行首行尾的键一直延伸到边上
                let left = i == 0 ? bounds.minX : x - metrics.gap / 2
                let right = i == widths.count - 1 ? bounds.maxX : x + width + metrics.gap / 2
                let touch = CGRect(x: left, y: rowTop, width: right - left, height: pitch)
                result.append(KeyFrame(row: r, index: i, frame: frame, touchFrame: touch))
                x += width + metrics.gap
            }
        }
        return result
    }

    /// 折叠屏展开态两侧分离排布：左半区贴紧左侧安全区、右半区贴紧右侧安全区，中间留出中缝供拇指舒展。
    static func layoutSplit(rows: [SplitRowSpec], in bounds: CGRect, metrics: SplitMetrics) -> SplitLayoutResult {
        guard !rows.isEmpty, bounds.width > 0, bounds.height > 0 else {
            return SplitLayoutResult(leftBankFrame: .zero, rightBankFrame: .zero, frames: [])
        }
        let leftOriginX = bounds.minX + metrics.leftSafeInset + metrics.outerInset
        let rightMaxX = bounds.maxX - metrics.rightSafeInset - metrics.outerInset
        let usableWidth = max(1, rightMaxX - leftOriginX)
        let minValley = min(usableWidth * 0.45, max(metrics.minCenterGap, (usableWidth * 0.12).rounded()))
        let bankWidth = max(60, min(metrics.maxBankWidth, floor((usableWidth - minValley) / 2)))

        let plateTop = bounds.minY + 2
        let plateHeight = max(0, bounds.height - 4)
        let leftBank = CGRect(x: leftOriginX, y: plateTop, width: bankWidth, height: plateHeight)
        let rightBank = CGRect(x: max(leftBank.maxX, rightMaxX - bankWidth), y: plateTop, width: bankWidth, height: plateHeight)
        let valleyMidX = (leftBank.maxX + rightBank.minX) / 2

        let unit = splitUnitWidth(bankWidth: bankWidth, metrics: metrics)
        let pitch = bounds.height / CGFloat(rows.count)
        let keyHeight = max(1, pitch - metrics.rowGap)
        var result: [KeyFrame] = []

        for (r, splitRow) in rows.enumerated() {
            let rowTop = bounds.minY + CGFloat(r) * pitch

            // 左半区（index: 0 ..< left.count）
            let leftWidths = keyWidths(
                splitRow.left,
                totalWidth: leftBank.width,
                sideInset: metrics.bankPadding,
                gap: metrics.gap,
                unit: unit,
                minFlexibleUnitRatio: 0.9
            )
            let leftUsed = leftWidths.reduce(0, +) + CGFloat(max(0, splitRow.left.count - 1)) * metrics.gap
            var lx = leftBank.minX + max(metrics.bankPadding, (leftBank.width - leftUsed) / 2)
            if splitRow.left.contains(where: { $0.width == .flexible }) {
                lx = leftBank.minX + metrics.bankPadding
            }
            for (i, width) in leftWidths.enumerated() {
                let frame = CGRect(x: lx, y: rowTop + metrics.rowGap / 2, width: width, height: keyHeight)
                let touchLeft = i == 0 ? bounds.minX : lx - metrics.gap / 2
                let touchRight = i == leftWidths.count - 1
                    ? min(valleyMidX, leftBank.maxX + metrics.innerTouchSlop)
                    : lx + width + metrics.gap / 2
                let touch = CGRect(x: touchLeft, y: rowTop, width: max(0, touchRight - touchLeft), height: pitch)
                result.append(KeyFrame(row: r, index: i, frame: frame, touchFrame: touch))
                lx += width + metrics.gap
            }

            // 右半区（index: left.count ..< left.count + right.count）
            let rightWidths = keyWidths(
                splitRow.right,
                totalWidth: rightBank.width,
                sideInset: metrics.bankPadding,
                gap: metrics.gap,
                unit: unit,
                minFlexibleUnitRatio: 0.9
            )
            let rightUsed = rightWidths.reduce(0, +) + CGFloat(max(0, splitRow.right.count - 1)) * metrics.gap
            var rx = rightBank.minX + max(metrics.bankPadding, (rightBank.width - rightUsed) / 2)
            if splitRow.right.contains(where: { $0.width == .flexible }) {
                rx = rightBank.minX + metrics.bankPadding
            }
            let baseIndex = splitRow.left.count
            for (i, width) in rightWidths.enumerated() {
                let frame = CGRect(x: rx, y: rowTop + metrics.rowGap / 2, width: width, height: keyHeight)
                let touchLeft = i == 0
                    ? max(valleyMidX, rightBank.minX - metrics.innerTouchSlop)
                    : rx - metrics.gap / 2
                let touchRight = i == rightWidths.count - 1 ? bounds.maxX : rx + width + metrics.gap / 2
                let touch = CGRect(x: touchLeft, y: rowTop, width: max(0, touchRight - touchLeft), height: pitch)
                result.append(KeyFrame(row: r, index: baseIndex + i, frame: frame, touchFrame: touch))
                rx += width + metrics.gap
            }
        }

        return SplitLayoutResult(leftBankFrame: leftBank, rightBankFrame: rightBank, frames: result)
    }

    private static func keyWidths(_ row: [KeySpec],
                                  totalWidth: CGFloat,
                                  sideInset: CGFloat,
                                  gap: CGFloat,
                                  unit: CGFloat,
                                  minFlexibleUnitRatio: CGFloat = 1.0) -> [CGFloat] {
        let gaps = CGFloat(max(0, row.count - 1)) * gap
        var fixed: CGFloat = 0
        var flexibleCount = 0
        for spec in row {
            switch spec.width {
            case .unit(let u): fixed += u * unit
            case .flexible: flexibleCount += 1
            }
        }
        let remaining = totalWidth - 2 * sideInset - gaps - fixed
        let flexible = flexibleCount > 0 ? max(unit * minFlexibleUnitRatio, remaining / CGFloat(flexibleCount)) : 0
        return row.map { spec in
            switch spec.width {
            case .unit(let u): return u * unit
            case .flexible: return flexible
            }
        }
    }
}

/// 按着删除键上滑或下滑、松开后做的事
enum DeleteGesture: Equatable {
    /// 上滑：清空
    case clear
    /// 下滑：撤销最近一次删除
    case undo
}

/// 按键区的纯触摸状态机：支持多指连打提前提交、上划选数字/标点、滑回取消上划、横向滑向邻键换键、长按空格触控板移动光标、
/// 按着删除键滑动。不依赖 UIKit，方便直接对坐标序列做单元测试。
struct KeyboardTouchTracker {
    /// 落在所有 touchFrame 之外（如分离键盘中间的空白折痕区）时的最大吸附距离（pt）：
    /// 保留键帽边缘微偏容错，同时避免手指误碰宽幅中缝空白区时触发远处的按键
    static let maxFallbackSnapDistance: CGFloat = 28
    /// 长按空格尚未激活触控板前允许的微移阈值（pt）：横向宽容拇指肚自然滚动（18pt），纵向严控跨行误滑（14pt）
    static let trackpadCancelDistanceX: CGFloat = 18
    static let trackpadCancelDistanceY: CGFloat = 14
    /// 在空格键上没有先按住、直接横着滑过这么远：是想移光标，不是要打空格
    static let spaceSlideDistance: CGFloat = 44
    /// 触控板模式下横向每滑动多少 pt 移动一格光标（空闲态逐字，组合态由 KeyboardView 放宽为按音节步进）
    static let defaultTrackpadStepWidth: CGFloat = 10

    /// 按着删除键横着滑过这么远，开始逐字删、逐字放回；已经在连删时手指多少会动，要滑得更远才算
    static let deleteSlideDistance: CGFloat = 18
    static let deleteSlideDistanceWhileRepeating: CGFloat = 30
    /// 之后每滑这么远一个字；离开按下的地方远了以后滑得快些
    static let deleteSlideStep: CGFloat = 10
    static let deleteSlideFastStep: CGFloat = 6
    static let deleteSlideFastDistance: CGFloat = 110
    /// 上滑、下滑过这么远，松开就清空、撤销；滑回到这么近就不做了
    static let deleteArmDistance: CGFloat = 32
    static let deleteArmDistanceWhileRepeating: CGFloat = 48
    static let deleteDisarmDistance: CGFloat = 20

    struct Preview: Equatable {
        let keyIndex: Int
        let action: KeyAction
    }

    struct T9TouchHint: Equatable {
        let altDigit: Character
        let penalty: Float
    }

    struct Outcome: Equatable {
        var didTouchDown = false
        var triggered: [KeyAction] = []
        /// 与 `triggered` 下标对应的九宫格边缘落点邻键提示（手指落在键帽外缘 35% 区域时记录最邻近的 T9 数字键及罚分）
        var triggeredT9Hints: [Int: T9TouchHint] = [:]
        var preview: Preview? = nil
        var hidePreview = false
        var forwardGlobe = false
        var startBackspaceRepeat = false
        var stopBackspaceRepeat = false
        /// 按着删除键滑出来的步数：正的再删几个字，负的放回几个
        var deleteSteps = 0
        /// 上滑、下滑刚过了线，松开就做
        var armedDelete: DeleteGesture?
        /// 又滑回来了，松开也不做
        var disarmedDelete = false
        /// 松开了，现在做
        var firedDelete: DeleteGesture?
        /// 删除键抬起，或者触摸被取消了
        var deleteEnded = false
        var startSpaceTrackpad = false
        var cancelSpaceTrackpad = false
        var trackpadActivated = false
        var trackpadEnded = false
        var trackpadCursorDelta = 0
    }

    private struct TrackedTouch {
        var keyIndex: Int
        var anchorPoint: CGPoint
        var lastPoint: CGPoint
        var isSwipedUp: Bool
        var consumed: Bool
        /// 按下以后滑到过别的键
        var hasSlid = false
        /// 第几个按下的。`tracked` 是无序的表，连打时要按这个先后提交
        let order: Int
    }

    /// 按着删除键的那根手指。删除在按下时就做了，之后的滑动是手势
    private struct DeleteTouch {
        enum Phase: Equatable {
            /// 还没滑出方向
            case pressed
            /// 手指离按下的地方合几步（右边为正）、还不够一步的零头
            case sliding(position: CGFloat, remainder: CGFloat)
            case armed(DeleteGesture)
        }

        let id: AnyHashable
        let origin: CGPoint
        var phase = Phase.pressed
        var isRepeating = false
        /// 横着最远滑到过多远
        var reach: CGFloat = 0
    }

    /// 键位表和排布只能一起换（见 `updateKeys`），免得一个是新页面的、另一个还是旧页面的
    private(set) var specs: [KeySpec]
    private(set) var frames: [KeyboardGeometry.KeyFrame]
    /// 触控板每步横向滑动阈值（pt）
    var trackpadStepWidth: CGFloat = KeyboardTouchTracker.defaultTrackpadStepWidth
    private var tracked: [AnyHashable: TrackedTouch] = [:]
    private var nextTouchOrder = 0
    private var pendingSpaceTrackpadID: AnyHashable?
    private var activeTrackpadTouchID: AnyHashable?
    private var trackpadLastX: CGFloat = 0
    private var trackpadRemainderX: CGFloat = 0
    /// 删除键能不能滑动
    var deleteGestures = true
    private var deleteTouch: DeleteTouch?

    init(specs: [KeySpec] = [], frames: [KeyboardGeometry.KeyFrame] = []) {
        self.specs = specs
        self.frames = frames
    }

    var isTrackpadActive: Bool { activeTrackpadTouchID != nil }

    var isHoldingDelete: Bool { deleteTouch != nil }

    /// 正按着删除键滑动，这时别的手指碰到的键不算。横着只带出去一点的不在内：那多半是点删除键时手指蹭了一下，
    /// 另一只手接着打的字要算数
    private var isGesturingDelete: Bool {
        guard let touch = deleteTouch else { return false }
        switch touch.phase {
        case .pressed: return false
        case .sliding: return touch.reach >= Self.deleteSlideDistanceWhileRepeating
        case .armed: return true
        }
    }

    var pressedKeyIndices: Set<Int> {
        if isTrackpadActive { return [] }
        return Set(tracked.values.filter { state in
            guard let action = keySpec(at: state.keyIndex)?.action else { return false }
            return (!state.consumed && !isAway(state)) || action == .backspace || action == .shift || action == .globe
        }.map(\.keyIndex))
    }

    /// 按序号取键。序号可能是换键位之前留下的，对不上就当没有这个键，不能越界
    private func keySpec(at index: Int) -> KeySpec? {
        specs.indices.contains(index) ? specs[index] : nil
    }

    /// 有手指正按在字母键（或九宫格数字键）上，抬起来就会打出一个字母。上划改打符号时不算
    var isLetterComing: Bool {
        tracked.values.contains { state in
            guard !state.consumed else { return false }
            switch effectiveAction(for: state) {
            case .letter, .t9Key: return true
            default: return false
            }
        }
    }

    /// 一个普通键的高度
    private var keyHeight: CGFloat { frames.first?.frame.height ?? 42 }

    var swipeUpActivateDistance: CGFloat {
        max(14, (keyHeight * 0.38).rounded())
    }

    /// 手指已经滑开，这时抬起不触发：离开这个键能按到的范围超过一个键高，或者在空格上横着滑过去了
    private func isAway(_ state: TrackedTouch) -> Bool {
        guard let spec = keySpec(at: state.keyIndex), spec.canSlideAway,
              frames.indices.contains(state.keyIndex) else { return false }
        if spec.action == .space, abs(state.lastPoint.x - state.anchorPoint.x) >= Self.spaceSlideDistance { return true }
        return distance(state.lastPoint, frames[state.keyIndex].touchFrame) > keyHeight * keyHeight
    }

    var swipeUpCancelDistance: CGFloat {
        max(8, (swipeUpActivateDistance * 0.55).rounded())
    }

    /// 这一点按下去是不是空格键
    func isSpaceKey(at point: CGPoint) -> Bool {
        guard let index = keyIndex(at: point) else { return false }
        return keySpec(at: index)?.action == .space
    }

    /// 同一批到达的几个按下该按什么顺序处理（返回下标）：早的在前；时间分不出先后时空格在后——
    /// 「字母、空格」几乎同时落下是常事，反过来的少见，而排在前面的键会先上屏
    static func beginOrder(times: [Double], isSpace: [Bool]) -> [Int] {
        times.indices.sorted { a, b in
            if times[a] != times[b] { return times[a] < times[b] }
            if isSpace[a] != isSpace[b] { return isSpace[b] }
            return a < b
        }
    }

    func keyIndex(at point: CGPoint) -> Int? {
        if let hit = frames.firstIndex(where: { $0.touchFrame.contains(point) }) { return hit }
        guard let nearest = frames.indices.min(by: { distance(point, frames[$0].frame) < distance(point, frames[$1].frame) }) else {
            return nil
        }
        let maxDistSquared = Self.maxFallbackSnapDistance * Self.maxFallbackSnapDistance
        return distance(point, frames[nearest].frame) <= maxDistSquared ? nearest : nil
    }

    private func distance(_ p: CGPoint, _ r: CGRect) -> CGFloat {
        let dx = max(r.minX - p.x, 0, p.x - r.maxX)
        let dy = max(r.minY - p.y, 0, p.y - r.maxY)
        return dx * dx + dy * dy
    }

    private func effectiveAction(for state: TrackedTouch) -> KeyAction? {
        guard let spec = keySpec(at: state.keyIndex) else { return nil }
        if state.isSwipedUp, let swipeUp = spec.swipeUpAction {
            return swipeUp
        }
        return spec.action
    }

    /// 当手指落在九宫格数字键帽真正贴边区域（`edgeRatio >= 0.82`，约外沿 33% 面积）时，算出最近邻键与对应罚分；
    /// 避免落点偏中时频繁发射邻键提示引发误纠。
    private func t9NeighborHint(for state: TrackedTouch) -> T9TouchHint? {
        guard !state.isSwipedUp, state.keyIndex < specs.count, state.keyIndex < frames.count else {
            return nil
        }
        guard case .t9Key(let primaryDigit, _) = specs[state.keyIndex].action else {
            return nil
        }
        let rect = frames[state.keyIndex].frame
        guard rect.width > 0, rect.height > 0 else { return nil }
        let p = state.lastPoint
        let nx = (p.x - rect.midX) / (rect.width * 0.5)
        let ny = (p.y - rect.midY) / (rect.height * 0.5)
        let edgeRatio = max(abs(nx), abs(ny))
        guard edgeRatio >= 0.82 else { return nil }

        var bestDigit: Character?
        var bestDistSq = CGFloat.greatestFiniteMagnitude
        for idx in 0..<min(specs.count, frames.count) where idx != state.keyIndex {
            guard case .t9Key(let otherDigit, _) = specs[idx].action, otherDigit != primaryDigit else {
                continue
            }
            let otherFrame = frames[idx].frame
            let dx = p.x - otherFrame.midX
            let dy = p.y - otherFrame.midY
            let distSq = dx * dx + dy * dy
            if distSq < bestDistSq {
                bestDistSq = distSq
                bestDigit = otherDigit
            }
        }
        guard let altDigit = bestDigit else { return nil }
        // 越靠近键缝（edgeRatio -> 1.0+），邻键纠偏罚分越低（1.30）；刚过 0.82 边缘时约 1.95
        let clampedEdge = Float(min(1.0, max(0.82, edgeRatio)))
        let norm = (clampedEdge - 0.82) / 0.18
        let penalty = 1.95 - norm * 0.65
        return T9TouchHint(altDigit: altDigit, penalty: penalty)
    }

    private func recordTriggered(_ state: TrackedTouch, into out: inout Outcome) {
        guard let action = effectiveAction(for: state) else { return }
        let idx = out.triggered.count
        out.triggered.append(action)
        if case .t9Key = action, let hint = t9NeighborHint(for: state) {
            out.triggeredT9Hints[idx] = hint
        }
    }

    private func preview(for index: Int, swipedUp: Bool) -> Preview? {
        guard let spec = keySpec(at: index) else { return nil }
        if swipedUp, let swipeUp = spec.swipeUpAction {
            return Preview(keyIndex: index, action: swipeUp)
        }
        guard spec.showsPreview else { return nil }
        return Preview(keyIndex: index, action: spec.action)
    }

    /// 气泡对应的那根手指还按着。键触发时界面可能已经换页、把触摸作废，那时气泡不能再出来
    func isHolding(_ preview: Preview) -> Bool {
        tracked.values.contains {
            !$0.consumed && $0.keyIndex == preview.keyIndex && effectiveAction(for: $0) == preview.action
        }
    }

    /// 又有手指要按下：还按着的换页键、中英键先生效。它们会换掉整页键位，新的这一下要按换好以后的键位算；
    /// 等到抬手才换的话，这一下按的是旧页面上的键，换页时还会被作废
    mutating func commitHeldModeKey() -> Outcome {
        var out = Outcome()
        guard !isTrackpadActive, !isGesturingDelete else { return out }
        let held = tracked
            .filter { !$0.value.consumed && keySpec(at: $0.value.keyIndex)?.changesKeys == true && !isAway($0.value) }
            .min { $0.value.order < $1.value.order }
        guard let (id, state) = held else { return out }
        tracked[id]?.consumed = true
        recordTriggered(state, into: &out)
        return out
    }

    mutating func begin(id: AnyHashable, at point: CGPoint) -> Outcome {
        var out = Outcome()
        // 光标触控板激活期间、按着删除键滑动时忽略其他手指的误触，防止误打字
        guard !isTrackpadActive, !isGesturingDelete else { return out }
        guard let index = keyIndex(at: point), let spec = keySpec(at: index) else { return out }

        // 第二指按下时立即取消空格长按倒计时，避免双手快速连打误入触控板
        if pendingSpaceTrackpadID != nil {
            pendingSpaceTrackpadID = nil
            out.cancelSpaceTrackpad = true
        }
        // 还按着删除键就去按别的键：按着的到此为止，不然会接着删刚打的，或者删前面的文字
        if deleteTouch != nil {
            deleteTouch = nil
            out.deleteEnded = true
        }

        // 多指连打：新手指按下时，先让还按着的字符键和空格按当前姿态（普通或已上划）、照按下的先后生效
        let held = tracked
            .filter { !$0.value.consumed && keySpec(at: $0.value.keyIndex)?.isTypableKey == true && !isAway($0.value) }
            .sorted { $0.value.order < $1.value.order }
        for (otherID, state) in held {
            tracked[otherID]?.consumed = true
            recordTriggered(state, into: &out)
        }

        tracked[id] = TrackedTouch(keyIndex: index, anchorPoint: point, lastPoint: point,
                                   isSwipedUp: false, consumed: false, order: nextTouchOrder)
        nextTouchOrder += 1
        out.didTouchDown = true
        switch spec.action {
        case .globe:
            out.forwardGlobe = true
            out.hidePreview = true
        case .shift:
            tracked[id]?.consumed = true
            out.triggered.append(.shift)
            out.hidePreview = true
        case .backspace:
            tracked[id]?.consumed = true
            deleteTouch = DeleteTouch(id: id, origin: point)
            out.triggered.append(.backspace)
            out.startBackspaceRepeat = true
            out.hidePreview = true
        case .space:
            pendingSpaceTrackpadID = id
            out.startSpaceTrackpad = true
            out.hidePreview = true
        default:
            if let p = preview(for: index, swipedUp: false) {
                out.preview = p
            } else {
                out.hidePreview = true
            }
        }
        return out
    }

    /// 长按空格达到阈值后激活触控板模式；若手指已抬起、移出容错半径或被其他按键打断则返回空结果
    mutating func activateSpaceTrackpad() -> Outcome {
        var out = Outcome()
        guard let id = pendingSpaceTrackpadID,
              var state = tracked[id],
              !state.consumed,
              keySpec(at: state.keyIndex)?.action == .space else {
            pendingSpaceTrackpadID = nil
            return out
        }
        pendingSpaceTrackpadID = nil
        state.consumed = true
        tracked[id] = state
        activeTrackpadTouchID = id
        trackpadLastX = state.lastPoint.x
        trackpadRemainderX = 0
        out.trackpadActivated = true
        out.hidePreview = true
        return out
    }

    mutating func move(id: AnyHashable, to point: CGPoint) -> Outcome {
        var out = Outcome()
        if id == activeTrackpadTouchID {
            let dx = point.x - trackpadLastX
            trackpadLastX = point.x
            trackpadRemainderX += dx
            let step = max(1, trackpadStepWidth)
            let steps = Int((trackpadRemainderX / step).rounded(.towardZero))
            if steps != 0 {
                trackpadRemainderX -= CGFloat(steps) * step
                out.trackpadCursorDelta = steps
            }
            if tracked[id] != nil {
                tracked[id]?.lastPoint = point
            }
            return out
        }
        guard !isTrackpadActive else { return out }
        if id == deleteTouch?.id { return moveDelete(to: point) }
        guard var state = tracked[id], !state.consumed, let spec = keySpec(at: state.keyIndex) else { return out }
        state.lastPoint = point
        tracked[id] = state
        if spec.action == .globe {
            out.forwardGlobe = true
            return out
        }
        if id == pendingSpaceTrackpadID {
            let dx = abs(point.x - state.anchorPoint.x)
            let dy = abs(point.y - state.anchorPoint.y)
            if dx > Self.trackpadCancelDistanceX || dy > Self.trackpadCancelDistanceY {
                pendingSpaceTrackpadID = nil
                out.cancelSpaceTrackpad = true
            }
            return out
        }

        let dx = point.x - state.anchorPoint.x
        let dy = point.y - state.anchorPoint.y

        if spec.swipeUpAction != nil {
            if state.isSwipedUp {
                // 已处于上划状态：除非重新滑回键帽，否则锁定当前键的上划符号（即使滑入上一行或候选栏也不换键）
                if -dy < swipeUpCancelDistance {
                    state.isSwipedUp = false
                    tracked[id] = state
                    if let p = preview(for: state.keyIndex, swipedUp: false) {
                        out.preview = p
                    } else {
                        out.hidePreview = true
                    }
                } else {
                    return out
                }
            } else {
                if -dy >= swipeUpActivateDistance && -dy >= abs(dx) {
                    state.isSwipedUp = true
                    tracked[id] = state
                    out.preview = preview(for: state.keyIndex, swipedUp: true)
                    return out
                }
                // 朝上方直滑途中，不切到上一行的键
                if dy < -4 && -dy >= abs(dx) {
                    return out
                }
            }
        } else if case .letter = spec.action, !state.hasSlid, dy < 0, -dy < swipeUpActivateDistance, -dy >= abs(dx) {
            // 关掉上划的字母键：按在键帽上沿时指腹往上滚一点不算换键，滑够距离才换到上一行；换过键以后就跟着手指走
            return out
        }

        // 横向或向下滑到别的字符键时换键（带 3pt 边界防抖，避免按在键缝附近轻微晃动时误跳邻键）
        guard spec.showsPreview,
              frames.indices.contains(state.keyIndex),
              !frames[state.keyIndex].touchFrame.insetBy(dx: -3, dy: 0).contains(point),
              let index = keyIndex(at: point), index != state.keyIndex,
              keySpec(at: index)?.showsPreview == true else { return out }
        state.keyIndex = index
        state.anchorPoint = point
        state.isSwipedUp = false
        state.hasSlid = true
        tracked[id] = state
        out.preview = preview(for: index, swipedUp: false)
        return out
    }

    /// 按住删除键的连删开始了
    mutating func deleteDidRepeat() {
        deleteTouch?.isRepeating = true
    }

    /// 离按下的地方 dx 远，合几步。只看手指在哪里，滑得快、一下跳过一大段也不会少算
    private static func deleteSlidePosition(_ dx: CGFloat) -> CGFloat {
        let near = min(abs(dx), deleteSlideFastDistance)
        let steps = near / deleteSlideStep + (abs(dx) - near) / deleteSlideFastStep
        return dx < 0 ? -steps : steps
    }

    private mutating func moveDelete(to point: CGPoint) -> Outcome {
        var out = Outcome()
        guard deleteGestures, var touch = deleteTouch else { return out }
        let dx = point.x - touch.origin.x, dy = point.y - touch.origin.y
        touch.reach = max(touch.reach, abs(dx))
        switch touch.phase {
        case .pressed:
            let slide = touch.isRepeating ? Self.deleteSlideDistanceWhileRepeating : Self.deleteSlideDistance
            let arm = max(touch.isRepeating ? Self.deleteArmDistanceWhileRepeating : Self.deleteArmDistance, keyHeight * 0.75)
            if abs(dx) >= slide, abs(dx) > abs(dy) {
                // 过线就算一步，之后从这里数起。往左删的再滑回按下的地方正好是两步：过线那一步，和按下时删的那一个
                let line = Self.deleteSlidePosition(dx < 0 ? -slide : slide)
                touch.phase = .sliding(position: line, remainder: dx < 0 && !touch.isRepeating ? 2.1 + line : 0)
                deleteTouch = touch
                out = moveDelete(to: point)
                out.deleteSteps += dx < 0 ? 1 : -1
                out.stopBackspaceRepeat = true
                return out
            }
            guard abs(dy) >= arm, abs(dy) > abs(dx) else { return out }
            let gesture: DeleteGesture = dy < 0 ? .clear : .undo
            touch.phase = .armed(gesture)
            out.armedDelete = gesture
            out.stopBackspaceRepeat = true
        case .sliding(let last, let remainder):
            let position = Self.deleteSlidePosition(dx), moved = position - last + remainder
            let steps = moved.rounded(.towardZero)
            out.deleteSteps = -Int(steps)
            touch.phase = .sliding(position: position, remainder: moved - steps)
        case .armed(let gesture):
            guard (gesture == .clear ? -dy : dy) < Self.deleteDisarmDistance else { return out }
            touch.phase = .pressed
            out.disarmedDelete = true
        }
        deleteTouch = touch
        return out
    }

    mutating func end(id: AnyHashable, trigger: Bool = true) -> Outcome {
        var out = Outcome()
        if let touch = deleteTouch, touch.id == id {
            if trigger, case .armed(let gesture) = touch.phase { out.firedDelete = gesture }
            out.deleteEnded = true
            deleteTouch = nil
        }
        if id == pendingSpaceTrackpadID {
            pendingSpaceTrackpadID = nil
            out.cancelSpaceTrackpad = true
        }
        if id == activeTrackpadTouchID {
            activeTrackpadTouchID = nil
            trackpadRemainderX = 0
            out.trackpadEnded = true
        }
        guard let state = tracked.removeValue(forKey: id) else { return out }
        let action = keySpec(at: state.keyIndex)?.action
        // 两根手指都按过删除键：先按的那根抬起，不停掉后一根的连删
        if action == .backspace, deleteTouch == nil { out.stopBackspaceRepeat = true }
        if action == .globe {
            out.forwardGlobe = true
        } else if trigger, !state.consumed, !isAway(state) {
            recordTriggered(state, into: &out)
        }
        if !tracked.values.contains(where: { !$0.consumed && ($0.isSwipedUp || keySpec(at: $0.keyIndex)?.showsPreview == true) }) {
            out.hidePreview = true
        }
        return out
    }

    mutating func cancelAll() {
        tracked.removeAll()
        pendingSpaceTrackpadID = nil
        activeTrackpadTouchID = nil
        trackpadRemainderX = 0
        deleteTouch = nil
    }

    /// 换键位表和排布，两样总是同一个页面的。保留位置与主动作未变的在途触摸
    /// （例如九宫格空闲↔组合态切换仅改变「@#/分词」与「换行/重输」两键），确保空闲起手双指重叠连打绝不吞掉第二键。
    mutating func updateKeys(specs newSpecs: [KeySpec], frames newFrames: [KeyboardGeometry.KeyFrame]) {
        let oldSpecs = specs
        specs = newSpecs
        frames = newFrames
        guard oldSpecs.count == newSpecs.count else {
            cancelAll()
            return
        }
        for (id, state) in Array(tracked) {
            let idx = state.keyIndex
            if !newSpecs.indices.contains(idx) || oldSpecs[idx].action != newSpecs[idx].action {
                tracked.removeValue(forKey: id)
                if pendingSpaceTrackpadID == id { pendingSpaceTrackpadID = nil }
                if activeTrackpadTouchID == id { activeTrackpadTouchID = nil }
                if deleteTouch?.id == id { deleteTouch = nil }
            }
        }
    }
}
