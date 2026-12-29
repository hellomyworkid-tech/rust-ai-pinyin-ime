import CoreGraphics
import Foundation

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

/// 按键区的纯触摸状态机：支持多指连打提前提交、上划选数字/标点、滑回取消上划、横向滑向邻键换键、长按或左右滑动空格触控板移动光标。
/// 不依赖 UIKit，方便直接对坐标序列做单元测试。
struct KeyboardTouchTracker {
    /// 落在所有 touchFrame 之外（如分离键盘中间的空白折痕区）时的最大吸附距离（pt）：
    /// 保留键帽边缘微偏容错，同时避免手指误碰宽幅中缝空白区时触发远处的按键
    static let maxFallbackSnapDistance: CGFloat = 28
    /// 长按空格尚未激活触控板前允许的微移阈值（pt）：纵向严控跨行误滑（14pt）；
    /// 横向滑够 `trackpadSwipeActivateDistance` 直接进入触控板，不再走长按等待。
    static let trackpadCancelDistanceY: CGFloat = 14
    /// 空格上横向滑动多少 pt 直接进入「左右滑动移动光标」触控板模式（无需长按）
    static let trackpadSwipeActivateDistance: CGFloat = 12
    /// 触控板模式下横向每滑动多少 pt 移动一格光标（空闲态逐字，组合态由 KeyboardView 放宽为按音节步进）
    static let defaultTrackpadStepWidth: CGFloat = 10

    /// 删除键按住后横向滑多少 pt 进入「滑动删除」（不到这个位移仍算普通长按连删）
    static let deleteSlideActivateDistance: CGFloat = 12
    /// 滑动删除的基准灵敏度：每滑这么多 pt 删一个字。
    /// 取 10pt 是因为删除键贴在右边缘，往右滑只有四十来 pt 的余量，太粗的话根本还不回几个字
    static let deleteSlideStepWidth: CGFloat = 10
    /// 删除键竖向滑多少（相对键高）触发上滑清空 / 下滑撤销
    static let deleteVerticalActivateRatio: CGFloat = 0.45
    /// 滑动速度对删除量的放大上限：同样一段位移，划得越快删得越多
    static let deleteSlideMaxBoost: CGFloat = 2.5
    /// 低于这个速度（pt/s）不加速，到这个速度吃满放大倍数
    static let deleteSlideBoostStartSpeed: CGFloat = 500
    static let deleteSlideBoostFullSpeed: CGFloat = 2200
    /// 一次触摸事件里最多还原几个字。还原不加速，再加这道上限，避免手指一抖吐出好几个字
    static let deleteSlideMaxRestorePerEvent = 2

    struct Preview: Equatable {
        let keyIndex: Int
        let action: KeyAction
    }

    struct Outcome: Equatable {
        var didTouchDown = false
        var triggered: [KeyAction] = []
        var preview: Preview? = nil
        var hidePreview = false
        var forwardGlobe = false
        var startBackspaceRepeat = false
        var stopBackspaceRepeat = false
        /// 删除键横向滑动：正数还原（右滑）、负数删除（左滑），单位是字符
        var deleteSteps = 0
        /// 刚进入横向滑动删除（用于触感提示、停掉长按连删）
        var deleteSlideBegan = false
        /// 删除键上滑：清空拼音组合与输入框内容
        var clearAll = false
        /// 删除键下滑：撤销刚才删除 / 清空的内容
        var undoAll = false
        /// 删除手势结束（抬手），调用方据此结束撤销批次
        var deleteSessionEnded = false
        var startSpaceTrackpad = false
        var cancelSpaceTrackpad = false
        var trackpadActivated = false
        var trackpadEnded = false
        var trackpadCursorDelta = 0
        /// 空格弧滑：本帧确认左右手方向，调用方据此弹菜单
        var arcFanActivatedSide: SpaceArcFanSide? = nil
        /// 空格弧滑进行中的触点（命中与高亮用）
        var arcFanPoint: CGPoint? = nil
        /// 空格弧滑起手点（横屏据此定圆心）
        var arcFanStart: CGPoint? = nil
        /// 空格弧滑当前方向（每帧带，调用方据此重画）
        var arcFanActiveSide: SpaceArcFanSide? = nil
        /// 空格弧滑抬手：调用方据此执行命中格动作并收起菜单
        var arcFanEndedSide: SpaceArcFanSide? = nil
    }

    /// 删除键按住后滑动的方向锁定：竖向一旦触发就锁住，直到抬手
    private enum BackspaceSwipe: Equatable {
        case none
        case up
        case down
    }

    private struct TrackedTouch {
        var keyIndex: Int
        var anchorPoint: CGPoint
        var lastPoint: CGPoint
        var isSwipedUp: Bool
        /// 字母键下滑（只有配了 swipeDownAction 的键才会进入，默认键向下滑仍是换键）
        var isSwipedDown = false
        var consumed: Bool
        /// 删除键专用：是否已进入横向滑动删除
        var deleteSliding = false
        /// 删除键专用：竖向滑动的锁定状态
        var deleteSwipe: BackspaceSwipe = .none
        /// 滑动删除上一次采样的横坐标与时刻（算速度用）
        var deleteLastX: CGFloat = 0
        var deleteLastTime: TimeInterval?
        /// 还没攒够一个字符的位移余量
        var deleteRemainder: CGFloat = 0
        /// 空格弧滑判向状态（连续同号帧确认）
        var arcFanResolver = SpaceArcFanResolver()
        /// 扇形菜单已弹出的方向
        var arcFanSide: SpaceArcFanSide? = nil
    }

    var specs: [KeySpec] = []
    var frames: [KeyboardGeometry.KeyFrame] = []
    /// 触控板每步横向滑动阈值（pt）
    var trackpadStepWidth: CGFloat = KeyboardTouchTracker.defaultTrackpadStepWidth
    /// 空格弧滑是否启用（关闭后空格上滑交还原有手势）
    var arcFanEnabled = false
    /// 按键放大气泡总开关；关闭时不产出任何 preview
    var keyPreviewEnabled = true
    /// 弧滑起手判向所需位移（pt），由视图按键盘高度传入
    var arcFanActivationDistance: CGFloat = 44
    private var tracked: [AnyHashable: TrackedTouch] = [:]
    private var pendingSpaceTrackpadID: AnyHashable?
    private var activeTrackpadTouchID: AnyHashable?
    private var trackpadLastX: CGFloat = 0
    private var trackpadRemainderX: CGFloat = 0

    var isTrackpadActive: Bool { activeTrackpadTouchID != nil }

    var pressedKeyIndices: Set<Int> {
        if isTrackpadActive { return [] }
        return Set(tracked.values.filter { !$0.consumed || specs[$0.keyIndex].action == .backspace || specs[$0.keyIndex].action == .shift || specs[$0.keyIndex].action == .globe }.map(\.keyIndex))
    }

    var swipeUpActivateDistance: CGFloat {
        let keyHeight = frames.first?.frame.height ?? 42
        return max(14, (keyHeight * 0.38).rounded())
    }

    var swipeUpCancelDistance: CGFloat {
        max(8, (swipeUpActivateDistance * 0.55).rounded())
    }

    /// 删除键上滑清空 / 下滑撤销的纵向阈值
    var deleteVerticalActivateDistance: CGFloat {
        let keyHeight = frames.first?.frame.height ?? 42
        return max(16, (keyHeight * Self.deleteVerticalActivateRatio).rounded())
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

    private func effectiveAction(for state: TrackedTouch) -> KeyAction {
        let spec = specs[state.keyIndex]
        if state.isSwipedUp, let swipeUp = spec.swipeUpAction {
            return swipeUp
        }
        if state.isSwipedDown, let swipeDown = spec.swipeDownAction {
            return swipeDown
        }
        return spec.action
    }

    private func preview(for index: Int, swipedUp: Bool, swipedDown: Bool = false) -> Preview? {
        guard keyPreviewEnabled, index < specs.count else { return nil }
        let spec = specs[index]
        if swipedUp, let swipeUp = spec.swipeUpAction {
            return Preview(keyIndex: index, action: swipeUp)
        }
        if swipedDown, let swipeDown = spec.swipeDownAction {
            return Preview(keyIndex: index, action: swipeDown)
        }
        guard spec.showsPreview else { return nil }
        return Preview(keyIndex: index, action: spec.action)
    }

    mutating func begin(id: AnyHashable, at point: CGPoint) -> Outcome {
        var out = Outcome()
        // 光标触控板激活期间忽略其他手指的误触，防止拖动光标时误打字
        guard !isTrackpadActive else { return out }
        guard let index = keyIndex(at: point), index < specs.count else { return out }
        let spec = specs[index]

        // 第二指按下时立即取消空格长按倒计时，避免双手快速连打误入触控板
        if pendingSpaceTrackpadID != nil {
            pendingSpaceTrackpadID = nil
            out.cancelSpaceTrackpad = true
        }

        // 多指连打：新手指按下时，先让还按着的字符键按当前姿态（普通或已上划）生效
        for (otherID, state) in tracked where !state.consumed && specs[state.keyIndex].isTypableKey {
            tracked[otherID]?.consumed = true
            out.triggered.append(effectiveAction(for: state))
        }

        tracked[id] = TrackedTouch(keyIndex: index, anchorPoint: point, lastPoint: point, isSwipedUp: false, consumed: false)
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
              state.keyIndex < specs.count,
              specs[state.keyIndex].action == .space else {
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

    mutating func move(id: AnyHashable, to point: CGPoint, at time: TimeInterval? = nil) -> Outcome {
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
        guard var state = tracked[id] else { return out }
        // 删除键在按下时就被标记为 consumed（连删已经启动），这里必须排在 consumed 判断之前
        if specs[state.keyIndex].action == .backspace {
            state.lastPoint = point
            tracked[id] = state
            return moveBackspace(id: id, to: point, at: time)
        }
        // 扇形菜单已弹出：这次触摸已被消费（不再输入空格 / 不进触控板），
        // 但每一帧触点还要报给视图做命中与高亮，所以排在 consumed 判断之前。
        if let fanSide = state.arcFanSide {
            state.lastPoint = point
            tracked[id] = state
            out.arcFanActiveSide = fanSide
            out.arcFanPoint = point
            out.arcFanStart = state.anchorPoint
            return out
        }
        guard !state.consumed else { return out }
        state.lastPoint = point
        tracked[id] = state
        let spec = specs[state.keyIndex]
        if spec.action == .globe {
            out.forwardGlobe = true
            return out
        }
        if id == pendingSpaceTrackpadID {
            let rawDx = point.x - state.anchorPoint.x
            let rawDy = point.y - state.anchorPoint.y
            // 空格左右快速滑动：不等待长按，横向位移够且以横向为主就直接进入触控板模式，
            // 并把这第一段位移立刻换算成光标步数（用户「一滑就动」而不是白滑一截）。
            if abs(rawDx) >= Self.trackpadSwipeActivateDistance, abs(rawDx) > abs(rawDy) {
                pendingSpaceTrackpadID = nil
                state.consumed = true
                tracked[id] = state
                activeTrackpadTouchID = id
                trackpadLastX = point.x
                let step = max(1, trackpadStepWidth)
                let steps = Int((rawDx / step).rounded(.towardZero))
                trackpadRemainderX = rawDx - CGFloat(steps) * step
                out.cancelSpaceTrackpad = true
                out.trackpadActivated = true
                out.trackpadCursorDelta = steps
                out.hidePreview = true
                return out
            }
            // 空格弧滑：按住空格往上带弧度划弹扇形菜单。
            // 判向交给 resolver：滑够 0.2h、弦横向偏离连续三帧同号才认。
            // 方向没定之前不弹菜单，也不能被下面「上滑过大就取消」拦掉。
            // 只要有向上分量就喂给 resolver（含纯上滑，让它自己判横向偏移）
            if arcFanEnabled, -rawDy > 0 {
                if let side = state.arcFanResolver.resolve(
                    start: state.anchorPoint, current: point,
                    activationDistance: arcFanActivationDistance) {
                    // 方向确认：归扇形菜单，不再进触控板 / 不再输入空格
                    state.arcFanSide = side
                    state.consumed = true
                    tracked[id] = state
                    pendingSpaceTrackpadID = nil
                    out.cancelSpaceTrackpad = true
                    out.hidePreview = true
                    out.arcFanActivatedSide = side
                    out.arcFanActiveSide = side
                    out.arcFanPoint = point
                    out.arcFanStart = state.anchorPoint
                    return out
                }
                if state.arcFanResolver.isPending || abs(rawDy) > Self.trackpadCancelDistanceY {
                    // 还在攒方向，或者已明显上划但位移还没够判向阈值：
                    // 真机上两帧之间只移动几个点，手指从取消阈值（14pt）滑到判向阈值（0.2h）
                    // 这段必然经过「还没 pending、但 dy 已超过取消阈值」的区域。
                    // 这里必须保留 pendingSpaceTrackpadID、不标 consumed，只停长按计时器，
                    // 否则下一帧就掉出这个分支、后面永远进不了判向 —— 扇形弹不出来的根因。
                    tracked[id] = state
                    out.cancelSpaceTrackpad = true
                    return out
                }
            }
            // 扇形已弹出：每帧上报当前方向/触点，供视图高亮命中格
            if let fanSide = state.arcFanSide {
                out.arcFanActiveSide = fanSide
                out.arcFanPoint = point
                out.arcFanStart = state.anchorPoint
                return out
            }
            let dy = abs(rawDy)
            if dy > Self.trackpadCancelDistanceY {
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
                    state.isSwipedDown = false
                    tracked[id] = state
                    out.preview = preview(for: state.keyIndex, swipedUp: true)
                    return out
                }
                // 朝上方直滑途中，不切到上一行的键
                if dy < -4 && -dy >= abs(dx) {
                    return out
                }
            }
        }

        // 字母键下滑：只有显式配了 swipeDownAction 的键才拦截，默认键向下滑仍是换键。
        // 与上滑互斥：锁定后即使滑进下一行也不换键，滑回键帽才解锁。
        if spec.swipeDownAction != nil {
            if state.isSwipedDown {
                if dy < swipeUpCancelDistance {
                    state.isSwipedDown = false
                    tracked[id] = state
                    if let p = preview(for: state.keyIndex, swipedUp: false, swipedDown: false) {
                        out.preview = p
                    } else {
                        out.hidePreview = true
                    }
                } else {
                    return out
                }
            } else {
                if dy >= swipeUpActivateDistance && dy >= abs(dx) {
                    state.isSwipedDown = true
                    state.isSwipedUp = false
                    tracked[id] = state
                    out.preview = preview(for: state.keyIndex, swipedUp: false, swipedDown: true)
                    return out
                }
            }
        }

        // 横向或向下滑到别的字符键时换键（带 3pt 边界防抖，避免按在键缝附近轻微晃动时误跳邻键）
        guard spec.showsPreview,
              !frames[state.keyIndex].touchFrame.insetBy(dx: -3, dy: 0).contains(point),
              let index = keyIndex(at: point), index != state.keyIndex,
              specs[index].showsPreview else { return out }
        state.keyIndex = index
        state.anchorPoint = point
        state.isSwipedUp = false
        state.isSwipedDown = false
        tracked[id] = state
        out.preview = preview(for: index, swipedUp: false, swipedDown: false)
        return out
    }

    /// 删除键按住后的滑动：上滑清空、下滑撤销、横向按位移与速度删除 / 还原。
    /// 竖向一旦触发就锁住（不会既清空又删除）；横向进入滑动删除后停掉长按连删，免得两种删除叠加。
    private mutating func moveBackspace(id: AnyHashable, to point: CGPoint, at time: TimeInterval?) -> Outcome {
        var out = Outcome()
        guard var state = tracked[id] else { return out }
        let dx = point.x - state.anchorPoint.x
        let dy = point.y - state.anchorPoint.y

        // 已经在横向滑动删除 / 还原时，从这里开始只认横向。
        // 右滑到头往回带一下（dx 变小，dy 相对占优）不该被当成「下滑撤销整批」把手势锁死。
        if !state.deleteSliding {
            if state.deleteSwipe != .none {
                // 已经触发清空 / 撤销：这一下不再产生别的动作，直到抬手
                return out
            }
            let threshold = deleteVerticalActivateDistance
            // 竖向要明显比横向陡（约 56°）才算数：斜着滑、或者按住后手往下沉，都不该触发清空 / 撤销
            if -dy >= threshold, -dy > abs(dx) * 1.5 {
                state.deleteSwipe = .up
                tracked[id] = state
                out.clearAll = true
                out.stopBackspaceRepeat = true
                out.hidePreview = true
                return out
            }
            if dy >= threshold, dy > abs(dx) * 1.5 {
                state.deleteSwipe = .down
                tracked[id] = state
                out.undoAll = true
                out.stopBackspaceRepeat = true
                out.hidePreview = true
                return out
            }
        }

        if !state.deleteSliding {
            guard abs(dx) >= Self.deleteSlideActivateDistance, abs(dx) > abs(dy) else { return out }
            state.deleteSliding = true
            // 从按下的位置起算，进入滑动模式前那一段位移也算删除量，用户不会觉得「先白滑了一截」
            state.deleteLastX = state.anchorPoint.x
            state.deleteLastTime = time
            state.deleteRemainder = 0
            out.deleteSlideBegan = true
            out.stopBackspaceRepeat = true
            out.hidePreview = true
        }

        let segment = point.x - state.deleteLastX
        var seconds: CGFloat = 0
        if let time, let last = state.deleteLastTime, time > last {
            seconds = CGFloat(time - last)
        }
        state.deleteLastX = point.x
        state.deleteLastTime = time

        // 速度放大：同一段位移，划得越快删得越多（慢滑 1 倍，快滑最多 2.5 倍）。
        // **只放大「删」，不放大「还原」**：右滑还原是精确对位的操作，用户划一下就想回一个字。
        var boost: CGFloat = 1
        if segment < 0, seconds > 0 {
            let speed = abs(segment) / seconds
            let span = Self.deleteSlideBoostFullSpeed - Self.deleteSlideBoostStartSpeed
            let ratio = min(max((speed - Self.deleteSlideBoostStartSpeed) / span, 0), 1)
            boost = 1 + (Self.deleteSlideMaxBoost - 1) * ratio
        }
        state.deleteRemainder += segment * boost
        let steps = Int((state.deleteRemainder / Self.deleteSlideStepWidth).rounded(.towardZero))
        if steps != 0 {
            state.deleteRemainder -= CGFloat(steps) * Self.deleteSlideStepWidth
            // 一次事件里累计的还原量再兜一道：手指抖动 / 帧率抖动下也别一口气吐好几个字
            out.deleteSteps = steps > 0 ? min(steps, Self.deleteSlideMaxRestorePerEvent) : steps
        }
        tracked[id] = state
        return out
    }

    mutating func end(id: AnyHashable, trigger: Bool = true) -> Outcome {
        var out = Outcome()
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
        let spec = specs[state.keyIndex]
        if spec.action == .backspace {
            out.stopBackspaceRepeat = true
            out.deleteSessionEnded = true
        }
        if let fanSide = state.arcFanSide {
            // 弧滑抬手：执行命中格动作（由视图算）并收起菜单；这次不输入空格
            out.arcFanEndedSide = fanSide
            out.arcFanPoint = state.lastPoint
            out.arcFanStart = state.anchorPoint
            out.hidePreview = true
        } else if spec.action == .globe {
            out.forwardGlobe = true
        } else if trigger, !state.consumed, !state.arcFanResolver.isPending {
            // 判向进行到一半就抬手：别把这次触摸当空格上屏
            out.triggered.append(effectiveAction(for: state))
        }
        if !tracked.values.contains(where: { (specs[$0.keyIndex].showsPreview || $0.isSwipedUp || $0.isSwipedDown) && !$0.consumed }) {
            out.hidePreview = true
        }
        return out
    }

    mutating func cancelAll() {
        tracked.removeAll()
        pendingSpaceTrackpadID = nil
        activeTrackpadTouchID = nil
        trackpadRemainderX = 0
    }

    /// 原位更新规格表（例如九宫格空闲↔组合态切换仅改变「@#/分词」与「换行/重输」两键），
    /// 保留位置与主动作未变的在途触摸，确保空闲起手双指重叠连打绝不吞掉第二键。
    mutating func updateSpecsPreservingUnchangedTouches(_ newSpecs: [KeySpec]) {
        let oldSpecs = specs
        specs = newSpecs
        guard oldSpecs.count == newSpecs.count else {
            cancelAll()
            return
        }
        for (id, state) in Array(tracked) {
            let idx = state.keyIndex
            if idx >= newSpecs.count || oldSpecs[idx].action != newSpecs[idx].action {
                tracked.removeValue(forKey: id)
                if pendingSpaceTrackpadID == id { pendingSpaceTrackpadID = nil }
                if activeTrackpadTouchID == id { activeTrackpadTouchID = nil }
            }
        }
    }
}
