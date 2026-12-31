import UIKit
import XCTest

/// 键位数据和排布计算
final class KeyboardLayoutTests: XCTestCase {
    private func letters(_ row: [KeySpec]) -> String {
        String(row.compactMap {
            if case .letter(let c) = $0.action { return c }
            return nil
        })
    }

    func testLetterRows() {
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: false)
        XCTAssertEqual(rows.count, 4)
        XCTAssertEqual(letters(rows[0]), "qwertyuiop")
        XCTAssertEqual(rows[0].map(\.swipeUpAction), "1234567890".map { .symbol(String($0)) })
        XCTAssertEqual(letters(rows[1]), "asdfghjkl")
        XCTAssertEqual(rows[1].map(\.swipeUpAction), [
            .symbol("`"), .symbol("/"), .symbol(":"), .symbol(";"),
            .symbol("("), .symbol(")"), .symbol("~"), .symbol("“"), .symbol("”"),
        ])
        XCTAssertEqual(letters(rows[2]), "zxcvbnm")
        XCTAssertEqual(rows[2].first?.action, .shift)
        XCTAssertEqual(rows[2].last?.action, .backspace)
        XCTAssertEqual(Array(rows[2].dropFirst().dropLast()).map(\.swipeUpAction), [
            .symbol("@"), .literal("."), .symbol("#"), .symbol("\\"),
            .symbol("?"), .symbol("!"), .symbol("..."),
        ])
        XCTAssertEqual(rows[3].map(\.action), [.page(.numbers), .symbol(","), .space, .toggleLanguage, .returnKey])
        XCTAssertEqual(rows[3][1].swipeUpAction, .symbol("."))
    }

    func testGlobeOnlyWhenNeeded() {
        for page in [KeyboardPage.letters, .numbers, .symbols] {
            let without = KeyboardLayout.rows(for: page, chineseMode: true, showsGlobe: false).flatMap { $0 }
            let with = KeyboardLayout.rows(for: page, chineseMode: true, showsGlobe: true).flatMap { $0 }
            XCTAssertFalse(without.contains { $0.action == .globe })
            XCTAssertEqual(with.filter { $0.action == .globe }.count, 1)
        }
    }

    func testNumberAndSymbolPages() {
        let numbers = KeyboardLayout.rows(for: .numbers, chineseMode: true, showsGlobe: false)
        XCTAssertEqual(numbers[0].map(\.action), "1234567890".map { .symbol(String($0)) })
        XCTAssertEqual(numbers[2].first?.action, .page(.symbols))
        XCTAssertTrue(numbers[2].contains { $0.action == .symbol("\\") }, "中文数字页有顿号")
        XCTAssertEqual(numbers[3].first?.action, .page(.letters))
        let english = KeyboardLayout.rows(for: .numbers, chineseMode: false, showsGlobe: false)
        XCTAssertTrue(english[2].contains { $0.action == .symbol("'") })

        let symbols = KeyboardLayout.rows(for: .symbols, chineseMode: true, showsGlobe: false)
        XCTAssertEqual(symbols[2].first?.action, .page(.numbers))
        XCTAssertEqual(symbols.flatMap { $0 }.filter { $0.action == .backspace }.count, 1)
    }

    func testEveryPageHasSpaceAndReturn() {
        for page in [KeyboardPage.letters, .numbers, .symbols] {
            let keys = KeyboardLayout.rows(for: page, chineseMode: true, showsGlobe: true).flatMap { $0 }
            XCTAssertTrue(keys.contains { $0.action == .space })
            XCTAssertTrue(keys.contains { $0.action == .returnKey })
            XCTAssertTrue(keys.contains { $0.action == .backspace })
        }
    }

    func testGeometryFitsAndDoesNotOverlap() {
        for (width, height, metrics) in [(CGFloat(402), CGFloat(216), KeyboardGeometry.Metrics.portrait),
                                         (CGFloat(320), CGFloat(216), .portrait),
                                         (CGFloat(874), CGFloat(160), .landscape)] {
            for page in [KeyboardPage.letters, .numbers, .symbols] {
                for globe in [false, true] {
                    let rows = KeyboardLayout.rows(for: page, chineseMode: true, showsGlobe: globe)
                    let bounds = CGRect(x: 0, y: 0, width: width, height: height)
                    let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: metrics)
                    XCTAssertEqual(frames.count, rows.flatMap { $0 }.count)
                    for f in frames {
                        XCTAssertTrue(bounds.insetBy(dx: -0.5, dy: -0.5).contains(f.frame), "\(page) \(width) \(f)")
                        XCTAssertGreaterThan(f.frame.width, 20)
                        XCTAssertTrue(f.touchFrame.contains(f.frame))
                    }
                    for row in 0..<rows.count {
                        let inRow = frames.filter { $0.row == row }
                        for (a, b) in zip(inRow, inRow.dropFirst()) {
                            XCTAssertLessThanOrEqual(a.frame.maxX, b.frame.minX + 0.01, "键重叠")
                            XCTAssertEqual(a.touchFrame.maxX, b.touchFrame.minX, accuracy: 0.01, "触摸区要连续")
                        }
                    }
                }
            }
        }
    }

    func testSecondLetterRowIsCentered() {
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: false)
        let frames = KeyboardGeometry.layout(rows: rows, in: CGRect(x: 0, y: 0, width: 402, height: 216),
                                             metrics: .portrait)
        let second = frames.filter { $0.row == 1 }
        let left = second.first!.frame.minX
        let right = 402 - second.last!.frame.maxX
        XCTAssertEqual(left, right, accuracy: 0.5)
        // 第三行的 z 和 m 也居中，且上档、退格同宽
        let third = frames.filter { $0.row == 2 }
        XCTAssertEqual(third.first!.frame.width, third.last!.frame.width, accuracy: 0.01)
    }

    func testGridPackingFillsEveryRow() {
        // 每格 50：宽 40 占 1 格，宽 120 占 3 格
        let spans = GridPacking.spans(neededWidths: [40, 120, 40, 40, 120, 40, 400], unit: 50, columns: 6)
        XCTAssertEqual(spans, [1, 3, 1, 1, 3, 3, 6])
        var used = 0
        for span in spans {
            used += span
            if used == 6 { used = 0 }
            XCTAssertLessThanOrEqual(used, 6)
        }
        XCTAssertEqual(used, 0, "最后一行也补满")
        XCTAssertEqual(GridPacking.spans(neededWidths: [], unit: 50, columns: 6), [])
    }

    func testFunctionKeyFlags() {
        XCTAssertTrue(KeySpec(.letter("a")).showsPreview)
        XCTAssertTrue(KeySpec(.symbol(",")).showsPreview)
        XCTAssertTrue(KeySpec(.literal(".")).showsPreview)
        XCTAssertFalse(KeySpec(.literal("\n")).showsPreview)
        XCTAssertFalse(KeySpec(.space).showsPreview)
        XCTAssertTrue(KeySpec(.shift).isFunctionKey)
        XCTAssertFalse(KeySpec(.space).isFunctionKey)
        XCTAssertFalse(KeySpec(.toggleLanguage).isFunctionKey)
    }

    func testSwipeUpGesturesAndSlideDisambiguation() {
        let bounds = CGRect(x: 0, y: 0, width: 402, height: 216)
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: false)
        var metrics = KeyboardGeometry.Metrics.portrait
        metrics.rowGap = max(4, (bounds.height / CGFloat(rows.count) * 0.2).rounded())
        let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: metrics)
        let specs = rows.flatMap { $0 }
        var tracker = KeyboardTouchTracker(specs: specs, frames: frames)

        func center(of target: KeyAction) -> CGPoint {
            let idx = specs.firstIndex { $0.action == target }!
            return CGPoint(x: frames[idx].frame.midX, y: frames[idx].frame.midY)
        }

        // 1. 普通点按 q → .letter("q")；上划 q → 气泡先切到 .symbol("1")，松手提交 .symbol("1")
        let q = center(of: .letter("q"))
        _ = tracker.begin(id: 1, at: q)
        XCTAssertEqual(tracker.end(id: 1).triggered, [.letter("q")])

        _ = tracker.begin(id: 2, at: q)
        let movedQ = tracker.move(id: 2, to: CGPoint(x: q.x, y: q.y - 24))
        XCTAssertEqual(movedQ.preview?.action, .symbol("1"))
        XCTAssertEqual(tracker.end(id: 2).triggered, [.symbol("1")])

        // 2. 从第二行 s 直向上滑进第一行 w 的区域，应触发 s 的上划 "/" 而不误跳到 w
        let s = center(of: .letter("s"))
        let w = center(of: .letter("w"))
        _ = tracker.begin(id: 3, at: s)
        _ = tracker.move(id: 3, to: CGPoint(x: s.x, y: s.y - 10))
        _ = tracker.move(id: 3, to: CGPoint(x: s.x, y: w.y))
        XCTAssertEqual(tracker.end(id: 3).triggered, [.symbol("/")])

        // 3. 上划 b 后未抬手又滑回键帽，取消上划回到字母 b
        let b = center(of: .letter("b"))
        _ = tracker.begin(id: 4, at: b)
        XCTAssertEqual(tracker.move(id: 4, to: CGPoint(x: b.x, y: b.y - 26)).preview?.action, .symbol("?"))
        XCTAssertEqual(tracker.move(id: 4, to: b).preview?.action, .letter("b"))
        XCTAssertEqual(tracker.end(id: 4).triggered, [.letter("b")])

        // 4. 横向从 f 滑到 g，正常换键为 g，不误触上划标点
        let f = center(of: .letter("f"))
        let g = center(of: .letter("g"))
        _ = tracker.begin(id: 5, at: f)
        XCTAssertEqual(tracker.move(id: 5, to: g).preview?.action, .letter("g"))
        XCTAssertEqual(tracker.end(id: 5).triggered, [.letter("g")])

        // 5. 底排逗号键点按输 ","，上划输 "."；x 上划输原样 "."
        let comma = center(of: .symbol(","))
        let x = center(of: .letter("x"))
        _ = tracker.begin(id: 6, at: comma)
        XCTAssertEqual(tracker.end(id: 6).triggered, [.symbol(",")])
        _ = tracker.begin(id: 7, at: comma)
        _ = tracker.move(id: 7, to: CGPoint(x: comma.x, y: comma.y - 26))
        XCTAssertEqual(tracker.end(id: 7).triggered, [.symbol(".")])
        _ = tracker.begin(id: 8, at: x)
        _ = tracker.move(id: 8, to: CGPoint(x: x.x, y: x.y - 26))
        XCTAssertEqual(tracker.end(id: 8).triggered, [.literal(".")])

        // 6. 多指连打：第一指已上划 q ("1") 尚未抬起时第二指按下 w，应先提交 "1" 再提交 "w"
        _ = tracker.begin(id: 9, at: q)
        _ = tracker.move(id: 9, to: CGPoint(x: q.x, y: q.y - 24))
        let secondDown = tracker.begin(id: 10, at: w)
        XCTAssertEqual(secondDown.triggered, [.symbol("1")])
        XCTAssertTrue(tracker.end(id: 9).triggered.isEmpty)
        XCTAssertEqual(tracker.end(id: 10).triggered, [.letter("w")])
    }

    /// 手指按在字母键上时让 AI 先停下：只有抬手会打出字母的触摸才算，改成上划、取消触摸、按别的键都不算
    func testHoldsAIWhileALetterIsComing() {
        final class Bridge: KeyboardViewDelegate {
            let controller: InputController
            init(_ controller: InputController) { self.controller = controller }
            func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) {
                if case .letter(let c) = action { controller.typeLetter(c) }
            }
            func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {}
            func keyboardView(_ keyboardView: KeyboardView, isLetterComing: Bool) { controller.holdAI(isLetterComing) }
        }
        let engine = RecordingEngine()
        let controller = InputController(makeEngine: { engine })
        controller.output = RecordingTextOutput()
        controller.apply(IMESettings())
        controller.typeLetter("n")

        let bounds = CGRect(x: 0, y: 0, width: 402, height: 216)
        let keyboard = KeyboardView(frame: bounds)
        let bridge = Bridge(controller)
        keyboard.delegate = bridge
        keyboard.apply(KeyboardView.Config())
        keyboard.layoutIfNeeded()
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: false)
        var metrics = KeyboardGeometry.Metrics.portrait
        metrics.rowGap = max(4, (bounds.height / CGFloat(rows.count) * 0.2).rounded())
        let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: metrics)
        func center(_ action: KeyAction) -> CGPoint {
            let i = rows.flatMap { $0 }.firstIndex { $0.action == action }!
            return CGPoint(x: frames[i].frame.midX, y: frames[i].frame.midY)
        }
        /// 从上次看过之后引擎收到了哪些按键和暂停
        var seen = engine.calls.count
        func calls() -> [RecordingEngine.Call] {
            defer { seen = engine.calls.count }
            return engine.calls[seen...].filter {
                switch $0 {
                case .handle, .holdAI: return true
                default: return false
                }
            }
        }
        let q = center(.letter("q")), w = center(.letter("w"))

        // 点按：按下就停，字母打出来以后不再停
        keyboard.dispatchTouchBegin(id: 1, at: q)
        XCTAssertEqual(calls(), [.holdAI(true)])
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(calls(), [.handle(.character("q")), .holdAI(false)])

        // 第二指按下时第一指的字母先打出来，之后再停：反过来的话，处理字母会把暂停解除掉
        keyboard.dispatchTouchBegin(id: 2, at: q)
        _ = calls()
        keyboard.dispatchTouchBegin(id: 3, at: w)
        XCTAssertEqual(calls(), [.handle(.character("q")), .holdAI(true)])
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(calls(), [])
        keyboard.dispatchTouchEnd(id: 3)
        XCTAssertEqual(calls(), [.handle(.character("w")), .holdAI(false)])

        // 上划改打数字：接着算；滑回来又变成字母：再停
        keyboard.dispatchTouchBegin(id: 4, at: q)
        _ = calls()
        keyboard.dispatchTouchMove(id: 4, to: CGPoint(x: q.x, y: q.y - 24))
        XCTAssertEqual(calls(), [.holdAI(false)])
        keyboard.dispatchTouchMove(id: 4, to: q)
        XCTAssertEqual(calls(), [.holdAI(true)])

        // 触摸被系统取消，或者键盘把触摸全部作废：接着算
        keyboard.dispatchTouchEnd(id: 4, trigger: false)
        XCTAssertEqual(calls(), [.holdAI(false)])
        keyboard.dispatchTouchBegin(id: 5, at: q)
        keyboard.cancelActiveTouches()
        XCTAssertEqual(calls(), [.holdAI(true), .holdAI(false)])

        // 别的键要用到 AI 的结果（空格、标点上屏首选），不停
        for action in [KeyAction.space, .symbol(","), .backspace, .shift] {
            keyboard.dispatchTouchBegin(id: 6, at: center(action))
            keyboard.dispatchTouchEnd(id: 6)
            XCTAssertEqual(calls(), [], "\(action)")
        }
    }

    func testPostureDetectsIPhoneDuoFoldedVsUnfolded() {
        // 直板机竖屏（iPhone 18 Pro 402pt / Pro Max 440pt）
        XCTAssertFalse(KeyboardPosture.isUnfolded(horizontalIsRegular: false, verticalIsCompact: false, width: 402))
        XCTAssertFalse(KeyboardPosture.isUnfolded(horizontalIsRegular: false, verticalIsCompact: false, width: 440))

        // iPhone Duo 合盖外屏竖屏（1398×2034 @3x = 466×678pt，compact × regular）→ 常规单块键盘
        XCTAssertFalse(KeyboardPosture.isUnfolded(horizontalIsRegular: false, verticalIsCompact: false, width: 466))

        // iPhone Duo 合盖外屏横屏与直板机横屏（verticalSizeClass == .compact）→ 紧凑横屏模式
        XCTAssertFalse(KeyboardPosture.isUnfolded(horizontalIsRegular: false, verticalIsCompact: true, width: 678))
        XCTAssertFalse(KeyboardPosture.isUnfolded(horizontalIsRegular: true, verticalIsCompact: true, width: 956))

        // iPhone Duo 展开内屏：默认书本态 951×669pt 与旋转态 669×951pt（regular × regular）→ 展开态
        XCTAssertTrue(KeyboardPosture.isUnfolded(horizontalIsRegular: true, verticalIsCompact: false, width: 951))
        XCTAssertTrue(KeyboardPosture.isUnfolded(horizontalIsRegular: true, verticalIsCompact: false, width: 669))
        // 即使冷启动布局前 width 暂为 0，只要系统上报 regular × regular 也能在首帧准确识别
        XCTAssertTrue(KeyboardPosture.isUnfolded(horizontalIsRegular: true, verticalIsCompact: false, width: 0))
    }

    func testSplitLetterNumberAndSymbolRows() {
        let split = KeyboardLayout.splitRows(for: .letters, chineseMode: true, showsGlobe: true)
        XCTAssertEqual(split.count, 4)
        XCTAssertEqual(letters(split[0].left), "qwert")
        XCTAssertEqual(letters(split[0].right), "yuiop")
        XCTAssertEqual(letters(split[1].left), "asdfg")
        XCTAssertEqual(letters(split[1].right), "hjkl")
        XCTAssertEqual(split[2].left.first?.action, .shift)
        XCTAssertEqual(letters(split[2].left), "zxcv")
        XCTAssertEqual(letters(split[2].right), "bnm")
        XCTAssertEqual(split[2].right.last?.action, .backspace)

        // 底排左右各有一个空格键，方便左右拇指任意一侧直接上屏
        XCTAssertTrue(split[3].left.contains { $0.action == .space })
        XCTAssertTrue(split[3].right.contains { $0.action == .space })
        XCTAssertTrue(split[3].left.contains { $0.action == .globe })
        XCTAssertTrue(split[3].right.contains { $0.action == .toggleLanguage })
        XCTAssertEqual(split[3].right.last?.action, .returnKey)

        // 26 个字母键及其上划副符号与整排模式逐一完全一致
        let mergedLetters = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: true)
            .flatMap { $0 }
            .filter { if case .letter = $0.action { return true }; return false }
        let splitLetters = split
            .flatMap { $0.left + $0.right }
            .filter { if case .letter = $0.action { return true }; return false }
        XCTAssertEqual(splitLetters.map(\.action), mergedLetters.map(\.action))
        XCTAssertEqual(splitLetters.map(\.swipeUpAction), mergedLetters.map(\.swipeUpAction))

        for page in [KeyboardPage.letters, .numbers, .symbols] {
            let withoutGlobe = KeyboardLayout.splitRows(for: page, chineseMode: true, showsGlobe: false)
                .flatMap { $0.left + $0.right }
            let withGlobe = KeyboardLayout.splitRows(for: page, chineseMode: true, showsGlobe: true)
                .flatMap { $0.left + $0.right }
            XCTAssertFalse(withoutGlobe.contains { $0.action == .globe })
            XCTAssertEqual(withGlobe.filter { $0.action == .globe }.count, 1)
            XCTAssertEqual(withGlobe.filter { $0.action == .space }.count, 2, "\(page) 分离态应提供左右双空格")
            XCTAssertEqual(withGlobe.filter { $0.action == .backspace }.count, 1)
            XCTAssertEqual(withGlobe.filter { $0.action == .returnKey }.count, 1)
        }
    }

    func testSplitGeometryOnIPhoneDuoUnfoldedPostures() {
        // 覆盖 iPhone Duo 书本展开态 (951pt)、旋转展开态 (669pt) 及不对称安全区场景
        let cases: [(CGFloat, CGFloat, CGFloat, CGFloat, CGFloat)] = [
            (951, 208, 0, 0, 200),
            (669, 208, 0, 0, 72),
            (951, 208, 24, 0, 180),
        ]
        for (width, height, leftSafe, rightSafe, expectedMinValley) in cases {
            var metrics = KeyboardGeometry.SplitMetrics()
            metrics.leftSafeInset = leftSafe
            metrics.rightSafeInset = rightSafe
            let bounds = CGRect(x: 0, y: 0, width: width, height: height)

            for page in [KeyboardPage.letters, .numbers, .symbols] {
                for globe in [false, true] {
                    let rows = KeyboardLayout.splitRows(for: page, chineseMode: true, showsGlobe: globe)
                    let result = KeyboardGeometry.layoutSplit(rows: rows, in: bounds, metrics: metrics)
                    let valley = result.rightBankFrame.minX - result.leftBankFrame.maxX
                    XCTAssertGreaterThanOrEqual(valley, expectedMinValley, "中缝宽度不足：\(valley)")
                    XCTAssertEqual(result.frames.count, rows.reduce(0) { $0 + $1.left.count + $1.right.count })

                    for (r, splitRow) in rows.enumerated() {
                        let inRow = result.frames.filter { $0.row == r }
                        let leftFrames = Array(inRow.prefix(splitRow.left.count))
                        let rightFrames = Array(inRow.suffix(splitRow.right.count))

                        for f in leftFrames {
                            XCTAssertGreaterThanOrEqual(f.frame.minX, result.leftBankFrame.minX - 0.5)
                            XCTAssertLessThanOrEqual(f.frame.maxX, result.leftBankFrame.maxX + 0.5)
                            XCTAssertGreaterThan(f.frame.width, 32)
                            XCTAssertTrue(f.touchFrame.contains(f.frame))
                        }
                        for f in rightFrames {
                            XCTAssertGreaterThanOrEqual(f.frame.minX, result.rightBankFrame.minX - 0.5)
                            XCTAssertLessThanOrEqual(f.frame.maxX, result.rightBankFrame.maxX + 0.5)
                            XCTAssertGreaterThan(f.frame.width, 32)
                            XCTAssertTrue(f.touchFrame.contains(f.frame))
                        }
                        for (a, b) in zip(leftFrames, leftFrames.dropFirst()) {
                            XCTAssertLessThanOrEqual(a.frame.maxX, b.frame.minX + 0.01)
                            XCTAssertEqual(a.touchFrame.maxX, b.touchFrame.minX, accuracy: 0.01)
                        }
                        for (a, b) in zip(rightFrames, rightFrames.dropFirst()) {
                            XCTAssertLessThanOrEqual(a.frame.maxX, b.frame.minX + 0.01)
                            XCTAssertEqual(a.touchFrame.maxX, b.touchFrame.minX, accuracy: 0.01)
                        }
                        if let lastLeft = leftFrames.last, let firstRight = rightFrames.first {
                            XCTAssertLessThanOrEqual(lastLeft.touchFrame.maxX, firstRight.touchFrame.minX + 0.01,
                                                     "左右半区触摸框在中缝处不应交叉重叠")
                        }
                    }
                }
            }
        }
    }

    func testSplitTouchTrackerIgnoresCenterValleyAndSupportsDualSpacebars() {
        let bounds = CGRect(x: 0, y: 0, width: 951, height: 208)
        let rows = KeyboardLayout.splitRows(for: .letters, chineseMode: true, showsGlobe: false)
        let result = KeyboardGeometry.layoutSplit(rows: rows, in: bounds, metrics: .init())
        let specs = rows.flatMap { $0.left + $0.right }
        var tracker = KeyboardTouchTracker(specs: specs, frames: result.frames)

        // 1. 手指落在 951pt 展开屏正中央折痕空白区（约 x=475.5）不应误触发两侧的 t 或 y
        let centerPoint = CGPoint(x: bounds.midX, y: bounds.midY)
        let centerDown = tracker.begin(id: "valley", at: centerPoint)
        XCTAssertFalse(centerDown.didTouchDown)
        XCTAssertTrue(centerDown.triggered.isEmpty)

        // 2. 左空格与右空格均可独立触发 .space
        let spaceIndices = specs.indices.filter { specs[$0].action == .space }
        XCTAssertEqual(spaceIndices.count, 2)
        for (k, idx) in spaceIndices.enumerated() {
            let f = result.frames[idx].frame
            _ = tracker.begin(id: "space-\(k)", at: CGPoint(x: f.midX, y: f.midY))
            XCTAssertEqual(tracker.end(id: "space-\(k)").triggered, [.space])
        }

        // 3. 左半区内部从 r 横滑到 t 可正常换键，但继续往中央空白区外拖不会跨区跳到右半区的 y
        let rIdx = specs.firstIndex { $0.action == .letter("r") }!
        let tIdx = specs.firstIndex { $0.action == .letter("t") }!
        let rCenter = CGPoint(x: result.frames[rIdx].frame.midX, y: result.frames[rIdx].frame.midY)
        let tCenter = CGPoint(x: result.frames[tIdx].frame.midX, y: result.frames[tIdx].frame.midY)
        _ = tracker.begin(id: "slide", at: rCenter)
        XCTAssertEqual(tracker.move(id: "slide", to: tCenter).preview?.action, .letter("t"))
        _ = tracker.move(id: "slide", to: CGPoint(x: bounds.midX, y: tCenter.y))
        XCTAssertEqual(tracker.end(id: "slide").triggered, [.letter("t")])
    }

    func testGlobeKeyViewReturnsAnchorInRegularAndSplitLayouts() {
        let view = KeyboardView(frame: CGRect(x: 0, y: 0, width: 390, height: 216))
        var config = KeyboardView.Config()
        config.showsGlobe = true
        view.apply(config)
        view.layoutIfNeeded()

        let regularAnchor = view.globeKeyView()
        XCTAssertNotNil(regularAnchor)
        XCTAssertTrue(regularAnchor is UIControl, "地球键锚点必须是原生可交互 UIControl，确保 handleInputModeList(from:with:) 能从 event.touches(for:) 拿到触摸")
        XCTAssertEqual(regularAnchor?.isUserInteractionEnabled, true)
        XCTAssertEqual(regularAnchor?.accessibilityLabel, "切换输入法")
        XCTAssertLessThan(regularAnchor?.frame.width ?? .greatestFiniteMagnitude, view.bounds.width / 3)

        view.frame = CGRect(x: 0, y: 0, width: 951, height: 208)
        config.split = true
        view.apply(config)
        view.layoutIfNeeded()

        let splitAnchor = view.globeKeyView()
        XCTAssertNotNil(splitAnchor)
        XCTAssertTrue(splitAnchor is UIControl)
        XCTAssertEqual(splitAnchor?.isUserInteractionEnabled, true)
        XCTAssertEqual(splitAnchor?.accessibilityLabel, "切换输入法")
        XCTAssertLessThan(splitAnchor?.frame.width ?? .greatestFiniteMagnitude, view.bounds.width / 3)

        config.showsGlobe = false
        view.apply(config)
        view.layoutIfNeeded()
        XCTAssertNil(view.globeKeyView())
    }

    func testSpacebarTrackpadActivationDragCancelAndSplitDualSpacebars() {
        let bounds = CGRect(x: 0, y: 0, width: 402, height: 216)
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: false)
        let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: .portrait)
        let specs = rows.flatMap { $0 }
        var tracker = KeyboardTouchTracker(specs: specs, frames: frames)

        let spaceIdx = specs.firstIndex { $0.action == .space }!
        let spaceCenter = CGPoint(x: frames[spaceIdx].frame.midX, y: frames[spaceIdx].frame.midY)
        let aIdx = specs.firstIndex { $0.action == .letter("a") }!
        let aCenter = CGPoint(x: frames[aIdx].frame.midX, y: frames[aIdx].frame.midY)

        // 1. 短按空格：开始长按计时，未激活即抬手 → 取消计时并正常插入空格
        let down1 = tracker.begin(id: "tap", at: spaceCenter)
        XCTAssertTrue(down1.startSpaceTrackpad)
        let up1 = tracker.end(id: "tap")
        XCTAssertTrue(up1.cancelSpaceTrackpad)
        XCTAssertFalse(up1.trackpadEnded)
        XCTAssertEqual(up1.triggered, [.space])

        // 2. 长按空格并左右拖动：激活后不再触发空格，按 stepWidth=10pt 累积小数余量平滑吐出光标偏移，且屏蔽其他手指误触
        let down2 = tracker.begin(id: "hold", at: spaceCenter)
        XCTAssertTrue(down2.startSpaceTrackpad)
        // 激活前轻微抖动（6pt < 14pt）不取消长按
        let jitter = tracker.move(id: "hold", to: CGPoint(x: spaceCenter.x + 6, y: spaceCenter.y))
        XCTAssertFalse(jitter.cancelSpaceTrackpad)
        let activated = tracker.activateSpaceTrackpad()
        XCTAssertTrue(activated.trackpadActivated)
        XCTAssertTrue(tracker.isTrackpadActive)
        XCTAssertTrue(tracker.pressedKeyIndices.isEmpty)

        // 激活期间其他手指按下字母键被忽略
        let palm = tracker.begin(id: "palm", at: aCenter)
        XCTAssertFalse(palm.didTouchDown)
        XCTAssertTrue(palm.triggered.isEmpty)

        // 从当前点（spaceCenter.x + 6）向右拖 6pt（未满 10pt）、再向右拖 7pt（累计 13pt -> +1，余 3pt）、再向右拖 18pt（累计 21pt -> +2，余 1pt）
        XCTAssertEqual(tracker.move(id: "hold", to: CGPoint(x: spaceCenter.x + 12, y: spaceCenter.y)).trackpadCursorDelta, 0)
        XCTAssertEqual(tracker.move(id: "hold", to: CGPoint(x: spaceCenter.x + 19, y: spaceCenter.y)).trackpadCursorDelta, 1)
        XCTAssertEqual(tracker.move(id: "hold", to: CGPoint(x: spaceCenter.x + 37, y: spaceCenter.y)).trackpadCursorDelta, 2)
        // 向左反向拖 25pt（1 - 25 = -24pt -> -2，余 -4pt）
        XCTAssertEqual(tracker.move(id: "hold", to: CGPoint(x: spaceCenter.x + 12, y: spaceCenter.y)).trackpadCursorDelta, -2)

        // 抬手退出触控板，绝不补发空格
        let endHold = tracker.end(id: "hold")
        XCTAssertTrue(endHold.trackpadEnded)
        XCTAssertTrue(endHold.triggered.isEmpty)
        XCTAssertFalse(tracker.isTrackpadActive)

        // 3. 长按等待期间手指滑动超过容错半径（横向 > 18pt 或纵向 > 14pt）取消触控板
        _ = tracker.begin(id: "drift", at: spaceCenter)
        let drifted = tracker.move(id: "drift", to: CGPoint(x: spaceCenter.x + 25, y: spaceCenter.y))
        XCTAssertTrue(drifted.cancelSpaceTrackpad)
        XCTAssertFalse(tracker.activateSpaceTrackpad().trackpadActivated)
        _ = tracker.end(id: "drift")

        // 4. 长按等待期间第二指快速敲下字母，取消空格触控板计时防止双手连打误触发
        _ = tracker.begin(id: "fastSpace", at: spaceCenter)
        let secondFinger = tracker.begin(id: "fastA", at: aCenter)
        XCTAssertTrue(secondFinger.cancelSpaceTrackpad)
        XCTAssertFalse(tracker.activateSpaceTrackpad().trackpadActivated)
        _ = tracker.end(id: "fastSpace")
        _ = tracker.end(id: "fastA")

        // 5. 折叠屏分离键盘左右双空格均可激活触控板并跨中缝顺滑拖动
        let splitBounds = CGRect(x: 0, y: 0, width: 951, height: 208)
        let splitRows = KeyboardLayout.splitRows(for: .letters, chineseMode: true, showsGlobe: false)
        let splitLayout = KeyboardGeometry.layoutSplit(rows: splitRows, in: splitBounds, metrics: .init())
        let splitSpecs = splitRows.flatMap { $0.left + $0.right }
        var splitTracker = KeyboardTouchTracker(specs: splitSpecs, frames: splitLayout.frames)
        let splitSpaceIndices = splitSpecs.indices.filter { splitSpecs[$0].action == .space }
        XCTAssertEqual(splitSpaceIndices.count, 2)
        for idx in splitSpaceIndices {
            let p = CGPoint(x: splitLayout.frames[idx].frame.midX, y: splitLayout.frames[idx].frame.midY)
            XCTAssertTrue(splitTracker.begin(id: "split-\(idx)", at: p).startSpaceTrackpad)
            XCTAssertTrue(splitTracker.activateSpaceTrackpad().trackpadActivated)
            XCTAssertEqual(splitTracker.move(id: "split-\(idx)", to: CGPoint(x: p.x - 32, y: p.y)).trackpadCursorDelta, -3)
            XCTAssertTrue(splitTracker.end(id: "split-\(idx)").trackpadEnded)
        }
    }

    func testNineKeyGeometryAndTouchOnPortraitAndIPhoneDuo() {
        // 1) 直板机竖屏九宫格：5 列 × 4 行，右下角回车跨 2 行，无重叠且全部落在 bounds 内
        let portraitBounds = CGRect(x: 0, y: 0, width: 390, height: 216)
        for showsGlobe in [false, true] {
            for isComposing in [false, true] {
                let res = KeyboardGeometry.layoutNineKey(
                    page: .letters,
                    showsGlobe: showsGlobe,
                    isComposing: isComposing,
                    in: portraitBounds
                )
                XCTAssertEqual(res.specs.count, res.frames.count)
                XCTAssertGreaterThan(res.sideRailFrame.width, 40)
                XCTAssertGreaterThan(res.sideRailFrame.height, 120)
                XCTAssertTrue(portraitBounds.contains(res.sideRailFrame))

                // 3×3 九宫格含 1 个分词/@# 键 + 8 个数字字母键 (2–9)
                let t9Keys = res.specs.filter {
                    if case .t9Key = $0.action { return true }
                    return false
                }
                XCTAssertEqual(t9Keys.count, 8)
                XCTAssertEqual(res.specs.filter { $0.action == .t9Separator }.count, 1)
                XCTAssertEqual(res.specs.filter { $0.action == .t9Clear }.count, isComposing ? 1 : 0)
                XCTAssertEqual(res.specs.filter { $0.action == .literal("\n") }.count, isComposing ? 0 : 1)
                XCTAssertEqual(res.specs.filter { $0.action == .globe }.count, showsGlobe ? 1 : 0)

                // 右下角回车键高度应接近 2 倍普通键高
                let returnIdx = res.specs.firstIndex { $0.action == .returnKey }!
                let backIdx = res.specs.firstIndex { $0.action == .backspace }!
                XCTAssertGreaterThan(res.frames[returnIdx].frame.height, res.frames[backIdx].frame.height * 1.8)

                // 所有按键互不重叠且不与左侧竖栏重叠
                for i in 0..<res.frames.count {
                    XCTAssertTrue(portraitBounds.insetBy(dx: -0.5, dy: -0.5).contains(res.frames[i].frame))
                    XCTAssertFalse(res.frames[i].frame.intersects(res.sideRailFrame))
                    for j in (i + 1)..<res.frames.count {
                        XCTAssertFalse(res.frames[i].frame.intersects(res.frames[j].frame))
                    }
                }
            }
        }

        // 2) 九宫格触摸状态机：点击 ABC 触发 .t9Key("2", "ABC")，上划 ABC 触发数字 .literal("2")，多指连打不吞键
        let layoutRes = KeyboardGeometry.layoutNineKey(page: .letters, showsGlobe: false, isComposing: false, in: portraitBounds)
        var tracker = KeyboardTouchTracker(specs: layoutRes.specs, frames: layoutRes.frames)
        let abcIdx = layoutRes.specs.firstIndex { $0.action == .t9Key(digit: "2", letters: "ABC") }!
        let defIdx = layoutRes.specs.firstIndex { $0.action == .t9Key(digit: "3", letters: "DEF") }!
        let abcCenter = CGPoint(x: layoutRes.frames[abcIdx].frame.midX, y: layoutRes.frames[abcIdx].frame.midY)
        let defCenter = CGPoint(x: layoutRes.frames[defIdx].frame.midX, y: layoutRes.frames[defIdx].frame.midY)

        _ = tracker.begin(id: 1, at: abcCenter)
        XCTAssertEqual(tracker.end(id: 1).triggered, [.t9Key(digit: "2", letters: "ABC")])

        _ = tracker.begin(id: 2, at: abcCenter)
        let swiped = tracker.move(id: 2, to: CGPoint(x: abcCenter.x, y: abcCenter.y - 26))
        XCTAssertEqual(swiped.preview?.action, .literal("2"))
        XCTAssertEqual(tracker.end(id: 2).triggered, [.literal("2")])

        // 多指连打：第一指按住 ABC，第二指按下 DEF → 立即先提交 ABC
        _ = tracker.begin(id: 3, at: abcCenter)
        let second = tracker.begin(id: 4, at: defCenter)
        XCTAssertEqual(second.triggered, [.t9Key(digit: "2", letters: "ABC")])
        XCTAssertEqual(tracker.end(id: 4).triggered, [.t9Key(digit: "3", letters: "DEF")])
        _ = tracker.end(id: 3)

        // 3) 九宫格数字小键盘（123）含 0–9 十个数字与小数点
        let numRes = KeyboardGeometry.layoutNineKey(page: .numbers, showsGlobe: true, isComposing: false, in: portraitBounds)
        for d in ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "."] {
            XCTAssertTrue(numRes.specs.contains { $0.action == .literal(d) }, "数字小键盘缺少 \(d)")
        }

        // 4) iPhone Duo 展开态双区九宫格（书本态 951pt / 旋转态 669pt × 右手/左手镜像，均严格避开几何中线）
        for width in [CGFloat(951), CGFloat(669)] {
            let duoBounds = CGRect(x: 0, y: 0, width: width, height: 208)
            let midX = duoBounds.midX
            let rightHand = KeyboardGeometry.layoutUnfoldedNineKey(in: duoBounds, rightHanded: true)
            XCTAssertLessThan(rightHand.candidatePanelFrame.maxX, rightHand.keypadFrame.minX)
            XCTAssertLessThanOrEqual(rightHand.keypadFrame.width, 460)
            XCTAssertGreaterThanOrEqual(rightHand.candidatePanelFrame.width, 240)
            XCTAssertGreaterThan(rightHand.keypadFrame.minX, midX, "右手九宫格在 \(width)pt 下不应越过几何中线")
            XCTAssertLessThan(rightHand.candidatePanelFrame.maxX, midX)

            let leftHand = KeyboardGeometry.layoutUnfoldedNineKey(in: duoBounds, rightHanded: false)
            XCTAssertLessThan(leftHand.keypadFrame.maxX, leftHand.candidatePanelFrame.minX)
            XCTAssertEqual(leftHand.keypadFrame.width, rightHand.keypadFrame.width, accuracy: 0.5)
            XCTAssertLessThan(leftHand.keypadFrame.maxX, midX, "左手九宫格在 \(width)pt 下不应越过几何中线")
            XCTAssertGreaterThan(leftHand.candidatePanelFrame.minX, midX)
        }

        // 5) 上划后滑回取消上划：九宫格无普通键放大气泡，滑回必须明确 hidePreview
        _ = tracker.begin(id: 5, at: abcCenter)
        XCTAssertEqual(tracker.move(id: 5, to: CGPoint(x: abcCenter.x, y: abcCenter.y - 26)).preview?.action, .literal("2"))
        let cancelledSwipe = tracker.move(id: 5, to: abcCenter)
        XCTAssertNil(cancelledSwipe.preview)
        XCTAssertTrue(cancelledSwipe.hidePreview, "九宫格上划滑回时必须隐藏数字气泡")
        XCTAssertEqual(tracker.end(id: 5).triggered, [.t9Key(digit: "2", letters: "ABC")])
    }

    func testQuickSettingsPanelAndUnfoldedNineKeyRootViewLayout() {
        // 1) 快捷设置面板第三行：左侧全拼/双拼/九宫格分段 + 右侧打开 AI 拼音入口，在直板竖屏与 Duo 展开态下均不重叠
        for (size, isUnfolded, layoutMode) in [
            (CGSize(width: 320, height: 216), false, IMESettings.KeyboardLayoutMode.qwerty),
            (CGSize(width: 375, height: 216), false, IMESettings.KeyboardLayoutMode.qwerty),
            (CGSize(width: 390, height: 216), false, IMESettings.KeyboardLayoutMode.qwerty),
            (CGSize(width: 390, height: 216), false, IMESettings.KeyboardLayoutMode.nineKey),
            (CGSize(width: 951, height: 208), true, IMESettings.KeyboardLayoutMode.qwerty),
            (CGSize(width: 951, height: 208), true, IMESettings.KeyboardLayoutMode.nineKey),
            (CGSize(width: 669, height: 208), true, IMESettings.KeyboardLayoutMode.nineKey),
        ] {
            let panel = QuickSettingsPanelView(frame: CGRect(origin: .zero, size: size))
            var state = QuickSettingsPanelView.State()
            state.isUnfolded = isUnfolded
            state.settings.keyboardLayout = layoutMode
            state.settings.nineKeyRightHanded = true
            panel.apply(state)
            panel.layoutIfNeeded()

            // 第三行包含分段容器与「打开 AI 拼音设置」按钮，均处于面板内且左右互不重叠
            let allControls = panel.subviews
            let openBtn = allControls.first { $0.accessibilityLabel == "打开 AI 拼音设置" }
            XCTAssertNotNil(openBtn)
            let segmentContainer = allControls.first { view in
                view.subviews.contains { $0.accessibilityIdentifier == "quickSettings-inputMode-nineKey" }
            }
            XCTAssertNotNil(segmentContainer)
            if let openBtn, let segmentContainer {
                XCTAssertGreaterThan(segmentContainer.frame.width, 150)
                XCTAssertGreaterThan(openBtn.frame.width, 120)
                XCTAssertLessThan(segmentContainer.frame.maxX, openBtn.frame.minX)
                XCTAssertTrue(panel.bounds.insetBy(dx: -0.5, dy: -0.5).contains(segmentContainer.frame))
                XCTAssertTrue(panel.bounds.insetBy(dx: -0.5, dy: -0.5).contains(openBtn.frame))
                openBtn.layoutIfNeeded()
                for label in openBtn.subviews.compactMap({ $0 as? UILabel }) where !label.isHidden {
                    XCTAssertGreaterThanOrEqual(label.frame.width, label.intrinsicContentSize.width * label.minimumScaleFactor,
                                                "\(size.width) 点宽放不下「\(label.text ?? "")」")
                }
            }

            if isUnfolded {
                let expectedTile = layoutMode == .nineKey ? "九宫格位置" : "分离键盘"
                XCTAssertTrue(allControls.contains { !$0.isHidden && $0.accessibilityLabel == expectedTile },
                              "展开态第二行应显示 \(expectedTile)")
            }
            if let typoTile = allControls.first(where: { $0.accessibilityLabel == "拼写纠错" }) as? UIControl {
                XCTAssertEqual(typoTile.accessibilityValue, layoutMode == .nineKey ? "仅全拼" : "已开启")
                // H 回归：九宫格下拼写纠错磁贴不可点击、带 .notEnabled 特征，不会触发回调或翻转全键盘设置
                final class SpyDelegate: QuickSettingsPanelDelegate {
                    var toggled: [QuickSettingsToggle] = []
                    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectAIMode mode: IMESettings.AIMode) {}
                    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectInputMode mode: IMESettings.PinyinInputMode) {}
                    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didToggle item: QuickSettingsToggle) { toggled.append(item) }
                    func quickSettingsPanelDidTapOpenApp(_ panel: QuickSettingsPanelView) {}
                    func quickSettingsPanelDidTouchDownLink(_ panel: QuickSettingsPanelView) {}
                }
                let spy = SpyDelegate()
                panel.delegate = spy
                typoTile.sendActions(for: .touchUpInside)
                if layoutMode == .nineKey {
                    XCTAssertFalse(typoTile.isEnabled, "九宫格下拼写纠错磁贴应禁用交互")
                    XCTAssertTrue(typoTile.accessibilityTraits.contains(.notEnabled))
                    XCTAssertTrue(spy.toggled.isEmpty, "九宫格下点击拼写纠错磁贴不应触发切换回调")
                } else {
                    XCTAssertTrue(typoTile.isEnabled)
                    XCTAssertEqual(spy.toggled, [.typoCorrection])
                }
            } else {
                XCTFail("快捷设置面板缺少拼写纠错磁贴")
            }
        }

        // 2) KeyboardRootView 在 iPhone Duo 展开态九宫格下的双区排布与左右手镜像
        let root = KeyboardRootView(frame: CGRect(x: 0, y: 0, width: 951, height: 258))
        root.unfolded = true
        root.unfoldedNineKey = true
        root.nineKeyRightHanded = true
        root.isComposing = false
        root.layoutIfNeeded()

        let panel = try? XCTUnwrap(root.t9CandidatePanelIfLoaded)
        XCTAssertNotNil(panel)
        if let panel {
            XCTAssertFalse(panel.isHidden)
            XCTAssertLessThan(panel.frame.maxX, root.keyboard.frame.minX)
            XCTAssertEqual(panel.frame.height, root.keyboard.frame.height - 6, accuracy: 0.5)
        }

        // 校验左侧竖栏内置滚动容器允许在按钮上拖拽滚动（防止标点/音节列表被 UIButton 吃掉拖拽手势）
        let rail = T9SideRailView(frame: CGRect(x: 0, y: 0, width: 56, height: 156))
        rail.apply(.punctuation(T9SideRailView.chinesePunctuation), landscape: false)
        rail.layoutIfNeeded()
        if let scroll = rail.subviews.first(where: { $0 is UIScrollView }) as? UIScrollView {
            XCTAssertTrue(scroll.touchesShouldCancel(in: UIButton()), "在标点/音节按钮上纵向滑动应能平滑滚动列表")
        } else {
            XCTFail("T9SideRailView 应包含滚动容器")
        }

        // 切到左手模式（按键区在左、候选面板在右）
        root.nineKeyRightHanded = false
        root.layoutIfNeeded()
        if let panel = root.t9CandidatePanelIfLoaded {
            XCTAssertLessThan(root.keyboard.frame.maxX, panel.frame.minX)
        }

        // 组合态隐藏单行 CandidateBar，顶栏完整让给拼音音节条
        root.isComposing = true
        root.layoutIfNeeded()
        XCTAssertEqual(root.stripIfLoaded?.frame.height, KeyboardRootView.topHeight(landscape: false))
        XCTAssertTrue(root.barIfLoaded?.isHidden ?? true)
    }

    /// P1 · 02 端到端集成回归：空闲起手双指重叠连打经由真实 `KeyboardView` + `InputController` + 同步 `apply(isComposing: true)` 刷新，
    /// 绝不吞掉第二键（覆盖两种松手顺序、连续快速输入 `64426` 与上划输入数字）。
    func testNineKeyIdleStartTwoFingerRolloverThroughRenderLoop() {
        final class Bridge: KeyboardViewDelegate {
            let controller: InputController
            let keyboardView: KeyboardView
            init(controller: InputController, keyboardView: KeyboardView) {
                self.controller = controller
                self.keyboardView = keyboardView
            }
            func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) {
                switch action {
                case .t9Key(let d, _): controller.typeT9Key(d)
                case .literal(let s): controller.typeLiteral(s)
                default: break
                }
            }
            func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {}
        }

        let engine = RecordingEngine()
        let output = RecordingTextOutput()
        let controller = InputController(makeEngine: { engine })
        controller.output = output
        var settings = IMESettings()
        settings.keyboardLayout = .nineKey
        controller.apply(settings)

        let bounds = CGRect(x: 0, y: 0, width: 390, height: 216)
        let keyboardView = KeyboardView(frame: bounds)
        let bridge = Bridge(controller: controller, keyboardView: keyboardView)
        keyboardView.delegate = bridge

        let syncView: () -> Void = {
            var cfg = KeyboardView.Config()
            cfg.page = .letters
            cfg.chineseMode = controller.isChineseMode
            cfg.nineKey = controller.isT9ModeActive
            cfg.isComposing = controller.isComposing
            cfg.t9SideRailMode = .punctuation(T9SideRailView.chinesePunctuation)
            keyboardView.apply(cfg)
            keyboardView.layoutIfNeeded()
        }
        controller.onChange = syncView
        syncView()

        let layout = KeyboardGeometry.layoutNineKey(page: .letters, showsGlobe: false, isComposing: false, in: bounds)
        func center(of digit: Character) -> CGPoint {
            let idx = layout.specs.firstIndex {
                if case .t9Key(let d, _) = $0.action { return d == digit }
                return false
            }!
            return CGPoint(x: layout.frames[idx].frame.midX, y: layout.frames[idx].frame.midY)
        }

        // 1) 空闲起手双指重叠（先松第一指 6，再松第二指 4）
        keyboardView.dispatchTouchBegin(id: "f1", at: center(of: "6"))
        keyboardView.dispatchTouchBegin(id: "f2", at: center(of: "4"))
        XCTAssertTrue(controller.isComposing, "第二指按下应已触发第一指 6 并进入组合态刷新")
        keyboardView.dispatchTouchEnd(id: "f1")
        keyboardView.dispatchTouchEnd(id: "f2")
        XCTAssertEqual(engine.buffer, "64", "首次刷新绝不能取消第二指 4 的在途触摸")

        // 2) 空闲起手双指重叠（反向松手：先松第二指 4，再松第一指 6）
        controller.resetComposition()
        keyboardView.dispatchTouchBegin(id: "g1", at: center(of: "6"))
        keyboardView.dispatchTouchBegin(id: "g2", at: center(of: "4"))
        keyboardView.dispatchTouchEnd(id: "g2")
        keyboardView.dispatchTouchEnd(id: "g1")
        XCTAssertEqual(engine.buffer, "64")

        // 3) 连续快速 5 键重叠连打 64426
        controller.resetComposition()
        let seq: [Character] = ["6", "4", "4", "2", "6"]
        for (i, d) in seq.enumerated() {
            keyboardView.dispatchTouchBegin(id: "s\(i)", at: center(of: d))
            if i > 0 {
                keyboardView.dispatchTouchEnd(id: "s\(i - 1)")
            }
        }
        keyboardView.dispatchTouchEnd(id: "s\(seq.count - 1)")
        XCTAssertEqual(engine.buffer, "64426")

        // 4) 空闲上划数字 2 正常直出 "2"
        controller.resetComposition()
        let p2 = center(of: "2")
        keyboardView.dispatchTouchBegin(id: "up2", at: p2)
        keyboardView.dispatchTouchMove(id: "up2", to: CGPoint(x: p2.x, y: p2.y - 26))
        keyboardView.dispatchTouchEnd(id: "up2")
        XCTAssertEqual(output.hostText, "2")
    }

    /// G 回归：iPhone Duo 展开态九宫格在对称及非对称安全区（如单侧 32pt/44pt 刘海/灵动岛）下，
    /// 不论左手还是右手模式，键区与候选面板均严格不越过屏幕几何中线 `bounds.midX`。
    func testUnfoldedNineKeyRespectsGeometricCenterWithAsymmetricSafeAreas() {
        let widths: [CGFloat] = [669, 951]
        let safePairs: [(CGFloat, CGFloat)] = [(0, 0), (32, 0), (0, 32), (44, 0), (0, 44)]
        for width in widths {
            let bounds = CGRect(x: 0, y: 0, width: width, height: 258)
            for (leftSafe, rightSafe) in safePairs {
                for rightHanded in [true, false] {
                    let frames = KeyboardGeometry.layoutUnfoldedNineKey(
                        in: bounds,
                        rightHanded: rightHanded,
                        leftSafeInset: leftSafe,
                        rightSafeInset: rightSafe
                    )
                    XCTAssertGreaterThan(frames.keypadFrame.width, 0)
                    XCTAssertGreaterThan(frames.candidatePanelFrame.width, 0)
                    if rightHanded {
                        XCTAssertGreaterThanOrEqual(
                            frames.keypadFrame.minX,
                            bounds.midX,
                            "w=\(width) safe=(\(leftSafe),\(rightSafe)) rightHanded 键区越过中线: \(frames.keypadFrame)"
                        )
                        XCTAssertLessThanOrEqual(
                            frames.candidatePanelFrame.maxX,
                            bounds.midX,
                            "w=\(width) safe=(\(leftSafe),\(rightSafe)) rightHanded 候选面板越过中线: \(frames.candidatePanelFrame)"
                        )
                        XCTAssertEqual(frames.keypadFrame.minX - frames.candidatePanelFrame.maxX, 10, accuracy: 0.5)
                        XCTAssertLessThanOrEqual(frames.keypadFrame.maxX, bounds.maxX - rightSafe - 8 + 0.5)
                        XCTAssertGreaterThanOrEqual(frames.candidatePanelFrame.minX, bounds.minX + leftSafe + 8 - 0.5)
                    } else {
                        XCTAssertLessThanOrEqual(
                            frames.keypadFrame.maxX,
                            bounds.midX,
                            "w=\(width) safe=(\(leftSafe),\(rightSafe)) leftHanded 键区越过中线: \(frames.keypadFrame)"
                        )
                        XCTAssertGreaterThanOrEqual(
                            frames.candidatePanelFrame.minX,
                            bounds.midX,
                            "w=\(width) safe=(\(leftSafe),\(rightSafe)) leftHanded 候选面板越过中线: \(frames.candidatePanelFrame)"
                        )
                        XCTAssertEqual(frames.candidatePanelFrame.minX - frames.keypadFrame.maxX, 10, accuracy: 0.5)
                        XCTAssertGreaterThanOrEqual(frames.keypadFrame.minX, bounds.minX + leftSafe + 8 - 0.5)
                        XCTAssertLessThanOrEqual(frames.candidatePanelFrame.maxX, bounds.maxX - rightSafe - 8 + 0.5)
                    }
                }
            }
        }
    }

    func testIdleToolbarPortraitPredictionsAndQuickSettingsIdleTile() {
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))
        toolbar.setStatus("中文 · AI 选词")
        toolbar.layoutIfNeeded()

        var picked: [String] = []
        toolbar.onSelectIdlePrediction = { picked.append($0) }
        toolbar.setIdlePredictions(["攻势", "权利", "记忆"])
        toolbar.layoutIfNeeded()

        let scroll = toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" } as? UIScrollView
        XCTAssertNotNil(scroll)
        XCTAssertEqual(scroll?.isHidden, false)
        let firstBtn = scroll?.subviews.first { $0.accessibilityIdentifier == "idlePrediction-0" } as? UIButton
        XCTAssertEqual(firstBtn?.accessibilityLabel, "攻势")
        firstBtn?.sendActions(for: .touchUpInside)
        XCTAssertEqual(picked, ["攻势"])

        // 展开快捷设置面板时隐藏联想条；关闭后恢复
        toolbar.setPanelOpen(true)
        XCTAssertEqual(scroll?.isHidden, true)
        toolbar.setPanelOpen(false)
        XCTAssertEqual(scroll?.isHidden, false)

        // 清空联想后恢复状态文字
        toolbar.setIdlePredictions([])
        XCTAssertEqual(scroll?.isHidden, true)

        // 快捷设置面板在直板竖屏与展开全键盘下展示「空闲联想」磁贴，在展开九宫格下隐藏（左侧已常驻）
        let portraitPanel = QuickSettingsPanelView(frame: CGRect(x: 0, y: 0, width: 390, height: 216))
        var portraitState = QuickSettingsPanelView.State()
        portraitState.isUnfolded = false
        portraitState.settings.portraitIdleNextWordBar = false
        portraitPanel.apply(portraitState)
        portraitPanel.layoutIfNeeded()
        let idleTile = portraitPanel.subviews.first { $0.accessibilityLabel == "空闲联想" } as? UIControl
        XCTAssertNotNil(idleTile)
        XCTAssertEqual(idleTile?.isHidden, false)
        XCTAssertEqual(idleTile?.accessibilityValue, "已关闭")

        let unfoldedT9Panel = QuickSettingsPanelView(frame: CGRect(x: 0, y: 0, width: 951, height: 208))
        var unfoldedT9State = QuickSettingsPanelView.State()
        unfoldedT9State.isUnfolded = true
        unfoldedT9State.settings.keyboardLayout = .nineKey
        unfoldedT9Panel.apply(unfoldedT9State)
        unfoldedT9Panel.layoutIfNeeded()
        let hiddenIdleTile = unfoldedT9Panel.subviews.first { $0.accessibilityLabel == "空闲联想" }
        XCTAssertEqual(hiddenIdleTile?.isHidden, true)
    }

    /// 更新提示排在下一词联想和状态文字前面；展开快捷设置时让开；提示没了，联想回来
    func testIdleToolbarShowsNoticeBeforePredictions() throws {
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))
        toolbar.setIdlePredictions(["攻势", "权利", "记忆"])
        XCTAssertNil(toolbar.noticeBar, "没有提示时不创建")
        let predictions = try XCTUnwrap(toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" })

        var closed = 0
        var tapped = 0
        toolbar.onCreateNoticeBar = { bar in
            bar.onClose = { closed += 1 }
            bar.onTap = { tapped += 1 }
        }
        toolbar.setNotice(.update(lexicon: [], model: ModelCatalog.all[0]))
        let bar = try XCTUnwrap(toolbar.noticeBar)
        XCTAssertFalse(bar.isHidden)
        XCTAssertTrue(predictions.isHidden)
        toolbar.setIdlePredictions(["的"])
        XCTAssertTrue(predictions.isHidden)

        toolbar.setPanelOpen(true)
        XCTAssertTrue(bar.isHidden)
        toolbar.setPanelOpen(false)
        XCTAssertFalse(bar.isHidden)
        toolbar.setRestoreOriginalVisible(true)
        XCTAssertTrue(bar.isHidden, "「还原原文」只在刚说完时有，先让它")
        toolbar.setRestoreOriginalVisible(false)

        let controls = bar.subviews.compactMap { $0 as? UIControl }
        controls.first { $0.accessibilityIdentifier == "keyboardNotice" }?.sendActions(for: .touchUpInside)
        controls.first { $0.accessibilityIdentifier == "keyboardNoticeClose" }?.sendActions(for: .touchUpInside)
        XCTAssertEqual([tapped, closed], [1, 1])

        toolbar.setNotice(nil)
        XCTAssertTrue(bar.isHidden)
        XCTAssertFalse(predictions.isHidden)
    }

    /// 「恢复语音」夹在联想和麦克风之间，联想照常显示；展开快捷设置时让开
    func testHeldVoicePillSitsBetweenPredictionsAndVoiceButton() throws {
        for width in [375, 390, 393, 402, 420, 430, 440] as [CGFloat] {
            let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: width, height: 50))
            func button(_ label: String) throws -> UIButton {
                try XCTUnwrap(toolbar.subviews.compactMap { $0 as? UIButton }.first { $0.accessibilityLabel == label })
            }
            var taps = 0
            toolbar.onRestoreHeldVoice = { taps += 1 }
            toolbar.setVoiceControl(visible: true, active: false)
            toolbar.setIdlePredictions(["攻势", "权利", "记忆"])
            let pill = try button("恢复未上屏的语音")
            XCTAssertTrue(pill.isHidden)

            toolbar.setHeldVoiceVisible(true)
            toolbar.layoutIfNeeded()
            let predictions = try XCTUnwrap(toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" })
            XCTAssertFalse(pill.isHidden)
            XCTAssertFalse(predictions.isHidden)
            XCTAssertGreaterThan(predictions.frame.width, 60, "\(width)")
            XCTAssertLessThanOrEqual(predictions.frame.maxX, pill.frame.minX, "\(width)")
            XCTAssertLessThanOrEqual(pill.frame.maxX, try button("语音输入").frame.minX, "\(width)")
            XCTAssertGreaterThanOrEqual(pill.frame.width, try XCTUnwrap(pill.titleLabel).intrinsicContentSize.width)
            pill.sendActions(for: .touchUpInside)
            XCTAssertEqual(taps, 1)

            toolbar.setPanelOpen(true)
            XCTAssertTrue(pill.isHidden)
            toolbar.setPanelOpen(false)
            XCTAssertFalse(pill.isHidden)
            toolbar.setHeldVoiceVisible(false)
            XCTAssertTrue(pill.isHidden)
        }
    }

    /// 每条提示在每种宽度的手机上都放得下，不会截断；关不掉的提示没有 ×
    func testNoticeTextFitsOnEveryPhone() throws {
        let lexicon = [LexiconCatalog.current], model = ModelCatalog.all[0]
        let notices: [KeyboardNotice] = [.noLexicon, .basicLexicon, .update(lexicon: lexicon, model: nil),
                                         .update(lexicon: [], model: model), .update(lexicon: lexicon, model: model)]
        for width in [320, 375, 390, 393, 402, 420, 430, 440] as [CGFloat] {
            let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: width, height: 50))
            toolbar.setVoiceControl(visible: true, active: false)
            for notice in notices {
                toolbar.setNotice(notice)
                toolbar.layoutIfNeeded()
                let bar = try XCTUnwrap(toolbar.noticeBar)
                bar.layoutIfNeeded()
                let controls = bar.subviews.compactMap { $0 as? UIControl }
                let message = try XCTUnwrap(controls.first { $0.accessibilityIdentifier == "keyboardNotice" })
                let close = try XCTUnwrap(controls.first { $0.accessibilityIdentifier == "keyboardNoticeClose" })
                let label = try XCTUnwrap(message.subviews.compactMap { $0 as? UILabel }.first)
                // 开了「放大显示」的手机用短的，其余都放得下全文；读屏念的一直是全文
                XCTAssertFalse(bar.isHidden)
                XCTAssertEqual(label.text, width == 320 ? notice.shortText : notice.text)
                XCTAssertEqual(message.accessibilityLabel, notice.text)
                XCTAssertGreaterThanOrEqual(label.frame.width, label.intrinsicContentSize.width * label.minimumScaleFactor,
                                            "\(width) 点宽放不下「\(label.text ?? "")」")
                XCTAssertEqual(close.isHidden, !notice.isDismissible)
                XCTAssertLessThanOrEqual(label.frame.maxX, notice.isDismissible ? close.frame.minX : bar.bounds.maxX)
            }
        }
    }

    /// 旁边多出「撤销删除」「恢复语音」时，提示换成短的；放不下就先收起来，不露半句话。按钮没了，全文回来
    func testNoticeMakesRoomForTheButtonsNextToIt() throws {
        for width in [320, 375, 390, 402, 440] as [CGFloat] {
            let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: width, height: 50))
            toolbar.setVoiceControl(visible: true, active: false)
            for notice in [.basicLexicon, .update(lexicon: [LexiconCatalog.current], model: ModelCatalog.all[0])] as [KeyboardNotice] {
                toolbar.setNotice(notice)
                func check(_ note: String) throws -> String? {
                    toolbar.layoutIfNeeded()
                    let bar = try XCTUnwrap(toolbar.noticeBar)
                    guard !bar.isHidden else { return nil }
                    bar.layoutIfNeeded()
                    let label = try XCTUnwrap(bar.subviews.flatMap(\.subviews).compactMap { $0 as? UILabel }.first)
                    XCTAssertGreaterThanOrEqual(label.frame.width, label.intrinsicContentSize.width * label.minimumScaleFactor, "\(width) \(note)")
                    let next = toolbar.subviews.filter { $0 is UIButton && !$0.isHidden && $0.frame.minX > bar.frame.minX }.map(\.frame.minX).min()
                    XCTAssertLessThan(bar.frame.maxX, try XCTUnwrap(next), "\(width) \(note)")
                    return label.text
                }
                let alone = try check("只有提示")
                XCTAssertNotNil(alone)
                toolbar.setUndoDeletionVisible(true)
                let one = try check("有「撤销删除」")
                XCTAssertEqual(one == nil, width == 320, "\(width)")
                if width == 390 { XCTAssertEqual(one, notice.shortText) }
                toolbar.setHeldVoiceVisible(true)
                _ = try check("再加「恢复语音」")
                toolbar.setHeldVoiceVisible(false)
                toolbar.setUndoDeletionVisible(false)
                XCTAssertEqual(try check("按钮没了"), alone)
            }
        }
    }

    /// 选完词，提示条会马上换到候选栏的位置上：紧跟着的一下不算数
    func testNoticeIgnoresTouchesRightAfterItAppears() throws {
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))
        toolbar.setNotice(.update(lexicon: [], model: ModelCatalog.all[0]))
        toolbar.layoutIfNeeded()
        let bar = try XCTUnwrap(toolbar.noticeBar)
        bar.layoutIfNeeded()
        let point = CGPoint(x: 60, y: bar.bounds.midY)
        XCTAssertTrue(bar.hitTest(point, with: nil) === bar)
        Thread.sleep(forTimeInterval: NoticeBarView.touchLockout + 0.05)
        XCTAssertEqual(bar.hitTest(point, with: nil)?.accessibilityIdentifier, "keyboardNotice")
        // 打了一个词再回来，又重新算
        toolbar.setNotice(nil)
        toolbar.setNotice(.update(lexicon: [], model: ModelCatalog.all[0]))
        XCTAssertTrue(bar.hitTest(point, with: nil) === bar)
    }

    /// 系统默认给滚动区加的边缘模糊会把窄条里的字糊掉：键盘里每一个滚动区都要关掉它
    func testEveryScrollViewInKeyboardHidesSystemEdgeBlur() {
        let root = KeyboardRootView(frame: CGRect(x: 0, y: 0, width: 440, height: 266))
        root.toolbar.setIdlePredictions(["的", "可以"])
        let panels: [UIView] = [root.strip, root.bar, root.grid, root.symbolPanel, root.settingsPanel, root.voicePanel,
                                root.t9CandidatePanel, root.toolbar, T9SideRailView()]
        func scrollViews(in view: UIView) -> [UIScrollView] {
            (view as? UIScrollView).map { [$0] } ?? view.subviews.flatMap(scrollViews(in:))
        }
        var checked = 0
        for panel in panels {
            for scroll in scrollViews(in: panel) {
                checked += 1
                for effect in [scroll.topEdgeEffect, scroll.bottomEdgeEffect, scroll.leftEdgeEffect, scroll.rightEdgeEffect] {
                    XCTAssertTrue(effect.isHidden, "\(type(of: panel)) 里的 \(type(of: scroll)) 没有关掉边缘模糊")
                }
            }
        }
        // 音节栏、候选栏、候选网格、符号网格、符号分类、语音文字、九宫格候选、九宫格侧栏两处、空闲联想
        XCTAssertGreaterThanOrEqual(checked, 10, "有的面板没有建出滚动区，检查没有覆盖到")
    }

    func testIdleToolbarLocksPressedWordAgainstAsyncRerankAndFlushesAfterRelease() {
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))
        var picked: [String] = []
        var touchEvents: [Bool] = []
        toolbar.onSelectIdlePrediction = { picked.append($0) }
        toolbar.onIdlePredictionTouchChanged = { touchEvents.append($0) }

        toolbar.setIdlePredictions(["西安", "看看"])
        toolbar.layoutIfNeeded()
        let scroll = toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" } as? UIScrollView
        let firstBtn = scroll?.subviews.first { $0.accessibilityIdentifier == "idlePrediction-0" } as? UIButton
        XCTAssertEqual(firstBtn?.title(for: .normal), "西安")

        // 按下第 0 项期间异步重排到来：按钮标题必须保持「西安」
        firstBtn?.sendActions(for: .touchDown)
        toolbar.setIdlePredictions(["看看", "西安"])
        XCTAssertEqual(firstBtn?.title(for: .normal), "西安")

        // 松手提交按下的「西安」，随后补刷新列表，触摸回调成对触发 [true, false]
        firstBtn?.sendActions(for: .touchUpInside)
        XCTAssertEqual(picked, ["西安"])
        XCTAssertEqual(firstBtn?.title(for: .normal), "看看")
        XCTAssertEqual(touchEvents, [true, false])

        // 取消路径：按下期间新列表到达后 .touchCancel，不触发提交但补刷新列表
        picked.removeAll()
        touchEvents.removeAll()
        firstBtn?.sendActions(for: .touchDown)
        toolbar.setIdlePredictions(["北京", "上海"])
        XCTAssertEqual(firstBtn?.title(for: .normal), "看看")
        firstBtn?.sendActions(for: .touchCancel)
        XCTAssertEqual(picked, [])
        XCTAssertEqual(firstBtn?.title(for: .normal), "北京")
        XCTAssertEqual(touchEvents, [true, false])
    }

    func testT9CandidatePanelLocksIdleWordDuringPressAndFlushesDeferredUpdate() {
        final class SpyDelegate: T9CandidatePanelDelegate {
            var pickedIdle: [String] = []
            var pickedCandidates: [Int] = []
            var idleTouches: [Bool] = []
            func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectCandidateAt index: Int) {
                pickedCandidates.append(index)
            }
            func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectIdleWord word: String) {
                pickedIdle.append(word)
            }
            func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectSyllable syllable: IMET9Syllable) {}
            func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingCandidate: Bool) {}
            func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingIdleWord: Bool) {
                idleTouches.append(isTouchingIdleWord)
            }
            func t9CandidatePanelNeedsMoreCandidates(_ panel: T9CandidatePanelView) {}
            func t9CandidatePanelDidTouchDown(_ panel: T9CandidatePanelView) {}
        }

        let panel = T9CandidatePanelView(frame: CGRect(x: 0, y: 0, width: 320, height: 180))
        let spy = SpyDelegate()
        panel.delegate = spy
        panel.apply(.idle(words: ["西安", "看看"]), landscape: false)
        panel.layoutIfNeeded()

        let dummyCV = UICollectionView(frame: .zero, collectionViewLayout: UICollectionViewFlowLayout())
        let ip0 = IndexPath(item: 0, section: 0)
        panel.collectionView(dummyCV, didHighlightItemAt: ip0)
        panel.apply(.idle(words: ["看看", "西安"]), landscape: false)
        panel.collectionView(dummyCV, didUnhighlightItemAt: ip0)
        panel.collectionView(dummyCV, didSelectItemAt: ip0)

        XCTAssertEqual(spy.pickedIdle, ["西安"])
        XCTAssertEqual(spy.pickedCandidates, [])

        // 等待 didUnhighlightItemAt 里的主队列异步清理与补刷完成
        let flushed = expectation(description: "deferred idle flush")
        DispatchQueue.main.async { flushed.fulfill() }
        wait(for: [flushed], timeout: 1.0)
        XCTAssertEqual(spy.idleTouches, [true, false])
    }

    /// 交叠双指触摸联想栏按钮：无论第二指按下、先松、取消还是滑出，都不得覆写第一指锁定的词条或提前解锁
    func testIdleToolbarOverlappingTouchesPreserveFirstPressedButtonAndExclusiveTouch() {
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))
        var picked: [String] = []
        var touchEvents: [Bool] = []
        toolbar.onSelectIdlePrediction = { picked.append($0) }
        toolbar.onIdlePredictionTouchChanged = { touchEvents.append($0) }

        toolbar.setIdlePredictions(["西安", "看看"])
        toolbar.layoutIfNeeded()
        let scroll = toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" } as? UIScrollView
        let btn0 = scroll?.subviews.first { $0.accessibilityIdentifier == "idlePrediction-0" } as? UIButton
        let btn1 = scroll?.subviews.first { $0.accessibilityIdentifier == "idlePrediction-1" } as? UIButton
        XCTAssertEqual(btn0?.isExclusiveTouch, true)
        XCTAssertEqual(btn1?.isExclusiveTouch, true)

        // 场景 1：按住第 0 格，交叠按下第 1 格，后台刷新到来，先松第 0 格，再取消第 1 格 → 必须提交「西安」
        btn0?.sendActions(for: .touchDown)
        btn1?.sendActions(for: .touchDown)
        toolbar.setIdlePredictions(["看看", "西安"])
        XCTAssertEqual(btn0?.title(for: .normal), "西安")
        btn0?.sendActions(for: .touchUpInside)
        btn1?.sendActions(for: .touchCancel)
        XCTAssertEqual(picked, ["西安"])
        XCTAssertEqual(touchEvents, [true, false])
        XCTAssertEqual(btn0?.title(for: .normal), "看看")

        // 场景 2：交换松手次序（先抬起/取消第二指，再抬起第一指）→ 第二指不得误提交或提前解锁
        picked.removeAll()
        touchEvents.removeAll()
        toolbar.setIdlePredictions(["西安", "看看"])
        btn0?.sendActions(for: .touchDown)
        btn1?.sendActions(for: .touchDown)
        toolbar.setIdlePredictions(["南京", "北京"])
        btn1?.sendActions(for: .touchUpInside)
        XCTAssertEqual(picked, [])
        XCTAssertEqual(touchEvents, [true], "第二指抬起不得提前解锁第一指")
        XCTAssertEqual(btn0?.title(for: .normal), "西安")
        btn1?.sendActions(for: .touchUpOutside)
        XCTAssertEqual(touchEvents, [true], "第二指滑出也不得提前解锁第一指")
        btn0?.sendActions(for: .touchUpInside)
        XCTAssertEqual(picked, ["西安"])
        XCTAssertEqual(touchEvents, [true, false])
        XCTAssertEqual(btn0?.title(for: .normal), "南京")
    }

    /// 取消触摸时，若解锁回调同步驱动控制器把最新模型结果刷到工具栏，绝不能再用释放前暂存的旧列表覆盖界面
    func testIdleToolbarCancelDoesNotOverwriteFreshControllerRefreshWithStaleDeferredList() {
        let engine = RecordingEngine()
        let output = RecordingTextOutput()
        output.hostText = "我去"
        let controller = InputController(makeEngine: { engine })
        controller.output = output
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))

        controller.onChange = {
            toolbar.setIdlePredictions(controller.idlePredictions)
        }
        toolbar.onSelectIdlePrediction = { word in
            controller.commitIdlePrediction(word)
        }
        toolbar.onIdlePredictionTouchChanged = { touching in
            if touching {
                controller.beginIdlePredictionTouch()
            } else {
                controller.endIdlePredictionTouch()
            }
        }

        controller.beginField(FieldTraits())
        controller.ensureEngine()
        engine.predictedNextWords = ["西安", "看看"]
        controller.refreshIdlePredictions(limit: 4)
        toolbar.setIdlePredictions(controller.idlePredictions)
        toolbar.layoutIfNeeded()

        let scroll = toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" } as? UIScrollView
        let btn0 = scroll?.subviews.first { $0.accessibilityIdentifier == "idlePrediction-0" } as? UIButton
        XCTAssertEqual(btn0?.title(for: .normal), "西安")

        // 按住「西安」期间，工具栏暂存了旧列表「南京、北京」，随后控制器收到更新后的异步结果「看看、西安」
        btn0?.sendActions(for: .touchDown)
        toolbar.setIdlePredictions(["南京", "北京"])
        output.hostText = "我想去"
        controller.hostTextDidChange()
        engine.predictedNextWords = ["看看", "西安"]
        engine.onAsyncUpdate?()
        XCTAssertEqual(btn0?.title(for: .normal), "西安", "按住期间不换标题")

        // 取消触摸：控制器同步补刷「看看、西安」，工具栏必须保持「看看」，不能被旧的「南京」覆写
        btn0?.sendActions(for: .touchCancel)
        XCTAssertEqual(output.hostText, "我想去", "取消触摸不得误插字")
        XCTAssertEqual(controller.idlePredictions.first, "看看")
        XCTAssertEqual(btn0?.title(for: .normal), "看看")

        // 再次点击首项，实际提交结果与界面及控制器一致
        btn0?.sendActions(for: .touchDown)
        btn0?.sendActions(for: .touchUpInside)
        XCTAssertEqual(output.hostText, "我想去看看")
    }

    func testT9TouchEdgeHintProducesNeighborAndCenterProducesNil() {
        let bounds = CGRect(x: 0, y: 0, width: 390, height: 216)
        let layout = KeyboardGeometry.layoutNineKey(
            page: .letters,
            showsGlobe: false,
            isComposing: true,
            in: bounds
        )
        var tracker = KeyboardTouchTracker(specs: layout.specs, frames: layout.frames)
        let idx5 = layout.specs.firstIndex {
            if case .t9Key(let d, _) = $0.action { return d == "5" }
            return false
        }!
        let f5 = layout.frames[idx5].frame

        // 1) 正中与偏中区域（edgeRatio = 0.70）点击 5 键：不应触发邻键偏移提示
        let center = CGPoint(x: f5.midX, y: f5.midY)
        _ = tracker.begin(id: "c", at: center)
        let centerOut = tracker.end(id: "c")
        XCTAssertEqual(centerOut.triggered.count, 1)
        XCTAssertNil(centerOut.triggeredT9Hints[0], "键帽正中点击不应触发邻键提示")

        let innerOffset = CGPoint(x: f5.midX + f5.width * 0.35, y: f5.midY)
        _ = tracker.begin(id: "m", at: innerOffset)
        let innerOut = tracker.end(id: "m")
        XCTAssertEqual(innerOut.triggered.count, 1)
        XCTAssertNil(innerOut.triggeredT9Hints[0], "非贴边区域（edgeRatio=0.70）不应误触发邻键提示")

        // 2) 落在 5 键右侧外缘（贴近 6 键）：应产生指向 6 键的邻键提示与合理罚分
        let rightEdge = CGPoint(x: f5.maxX - 2, y: f5.midY)
        _ = tracker.begin(id: "e", at: rightEdge)
        let edgeOut = tracker.end(id: "e")
        XCTAssertEqual(edgeOut.triggered.count, 1)
        let hint = edgeOut.triggeredT9Hints[0]
        XCTAssertEqual(hint?.altDigit, "6", "5 键右侧外缘落点应指向邻键 6")
        if let pen = hint?.penalty {
            XCTAssertGreaterThanOrEqual(pen, 1.2)
            XCTAssertLessThanOrEqual(pen, 2.0)
        }
    }
}
