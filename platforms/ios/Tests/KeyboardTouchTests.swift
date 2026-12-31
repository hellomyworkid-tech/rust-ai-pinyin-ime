import UIKit
import XCTest

/// 触摸和界面变化交错的情形：换页后马上按下、面板盖住按键区、空格与字母连打
final class KeyboardTouchTests: XCTestCase {
    /// 像控制器那样：键触发后当场换键位（页面、中英），不替它排布；其余只做记录
    private final class Host: KeyboardViewDelegate {
        var config: KeyboardView.Config
        var actions: [KeyAction] = []
        var onTrigger: ((KeyAction) -> Void)?
        var trackpadChanges: [Bool] = []
        var cursorMoves = 0
        var punctuation: [String] = []

        init(_ config: KeyboardView.Config) { self.config = config }

        func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) {
            actions.append(action)
            defer { onTrigger?(action) }
            switch action {
            case .page(let page): config.page = page
            case .t9Separator: config.page = .symbols
            case .toggleLanguage:
                config.chineseMode.toggle()
                config.nineKey = usesNineKey && config.chineseMode
            default: return
            }
            keyboardView.apply(config)
        }
        var usesNineKey = false
        /// 按住删除键连删的次数、滑动的步数、松开前后的手势、抬起的次数
        var repeats: [Int] = []
        var slides: [Int] = []
        var armed: [DeleteGesture] = []
        var performed: [DeleteGesture] = []
        var deleteEnds = 0
        var canPerform = true
        func keyboardView(_ keyboardView: KeyboardView, didRepeatBackspace tick: Int) { repeats.append(tick) }
        func keyboardView(_ keyboardView: KeyboardView, didSlideBackspaceBy count: Int) { slides.append(count) }
        func keyboardView(_ keyboardView: KeyboardView, willPerform gesture: DeleteGesture) -> Bool {
            armed.append(gesture)
            return canPerform
        }
        func keyboardView(_ keyboardView: KeyboardView, didPerform gesture: DeleteGesture) { performed.append(gesture) }
        func keyboardViewDidEndBackspace(_ keyboardView: KeyboardView) { deleteEnds += 1 }
        func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {}
        func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool) { trackpadChanges.append(active) }
        func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int) { cursorMoves += 1 }
        func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String) { punctuation.append(symbol) }
    }

    private func config(_ page: KeyboardPage = .letters, chinese: Bool = true, nineKey: Bool = false,
                        split: Bool = false) -> KeyboardView.Config {
        var config = KeyboardView.Config()
        config.page = page
        config.chineseMode = chinese
        config.nineKey = nineKey
        config.split = split
        config.returnTitle = "发送"
        return config
    }

    private func laidOut(_ config: KeyboardView.Config, size: CGSize) -> KeyboardView {
        let keyboard = KeyboardView(frame: CGRect(origin: .zero, size: size))
        keyboard.apply(config)
        keyboard.layoutIfNeeded()
        return keyboard
    }

    private func keys(in keyboard: KeyboardView) -> [KeyView] {
        keyboard.subviews.compactMap { $0 as? KeyView }.filter { !$0.isHidden }
    }

    private func center(_ label: String, in keyboard: KeyboardView) throws -> CGPoint {
        let key = try XCTUnwrap(keys(in: keyboard).first { $0.accessibilityLabel == label }, "没有「\(label)」键")
        return CGPoint(x: key.frame.midX, y: key.frame.midY)
    }

    private func wait(_ seconds: TimeInterval) {
        RunLoop.main.run(until: Date(timeIntervalSinceNow: seconds))
    }

    // MARK: - 换页后马上按下

    /// 换页键抬起后、下一次排布之前按下另一个键：新页面的每个键都要按得准，和排布好以后按的一样
    func testTouchRightAfterKeysChangeHitsTheNewPage() throws {
        let phone = CGSize(width: 390, height: 216), unfolded = CGSize(width: 951, height: 208)
        let cases: [(from: KeyboardView.Config, key: String, to: KeyboardView.Config, size: CGSize, nineKey: Bool)] = [
            (config(.numbers), "字母", config(), phone, false),
            (config(), "数字", config(.numbers), phone, false),
            (config(.numbers), "符号", config(.symbols), phone, false),
            (config(nineKey: true), "中文，点按切换到英文", config(chinese: false), phone, true),
            (config(chinese: false), "英文，点按切换到中文", config(nineKey: true), phone, true),
            (config(nineKey: true), "数字", config(.numbers, nineKey: true), phone, true),
            (config(.numbers, split: true), "字母", config(split: true), unfolded, false),
            (config(split: true), "数字", config(.numbers, split: true), unfolded, false),
        ]
        for c in cases {
            let settled = laidOut(c.to, size: c.size)
            let points = keys(in: settled).map { CGPoint(x: $0.frame.midX, y: $0.frame.midY) }
            XCTAssertGreaterThan(points.count, 10)
            for point in points {
                let expected = Host(c.to)
                expected.usesNineKey = c.nineKey
                let reference = laidOut(c.to, size: c.size)
                reference.delegate = expected
                reference.dispatchTouchBegin(id: 1, at: point)
                reference.dispatchTouchEnd(id: 1)

                let host = Host(c.from)
                host.usesNineKey = c.nineKey
                let keyboard = laidOut(c.from, size: c.size)
                keyboard.delegate = host
                keyboard.dispatchTouchBegin(id: 1, at: try center(c.key, in: keyboard))
                keyboard.dispatchTouchEnd(id: 1)
                XCTAssertEqual(host.config, c.to)
                host.actions = []
                keyboard.dispatchTouchBegin(id: 2, at: point)
                keyboard.dispatchTouchEnd(id: 2)
                XCTAssertEqual(host.actions, expected.actions, "按「\(c.key)」之后按 \(point)")
                XCTAssertEqual(host.actions.count, 1)
            }
        }
    }

    /// 真机上记录到的几处：打错成 s 和 a 的，以及闪退的
    func testMeasuredPageSwitchRaces() throws {
        let size = CGSize(width: 390, height: 216)
        func press(from: KeyboardView.Config, key: String, to: KeyboardView.Config, target: String, nineKey: Bool) throws -> [KeyAction] {
            let root = UIView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
            let keyboard = laidOut(from, size: size)
            let preview = KeyPreviewView()
            root.addSubview(keyboard)
            root.addSubview(preview)
            keyboard.preview = preview
            let host = Host(from)
            host.usesNineKey = nineKey
            keyboard.delegate = host
            let point = try center(target, in: laidOut(to, size: size))
            keyboard.dispatchTouchBegin(id: 1, at: try center(key, in: keyboard))
            keyboard.dispatchTouchEnd(id: 1)
            keyboard.dispatchTouchBegin(id: 2, at: point)
            keyboard.dispatchTouchEnd(id: 2)
            XCTAssertTrue(preview.isHidden)
            return Array(host.actions.dropFirst())
        }
        XCTAssertEqual(try press(from: config(.numbers), key: "字母", to: config(), target: "a", nineKey: false), [.letter("a")])
        XCTAssertEqual(try press(from: config(), key: "数字", to: config(.numbers), target: "发送", nineKey: false), [.returnKey])
        XCTAssertEqual(try press(from: config(nineKey: true), key: "中文，点按切换到英文",
                                 to: config(chinese: false), target: "l", nineKey: true), [.letter("l")])
        XCTAssertEqual(try press(from: config(chinese: false), key: "英文，点按切换到中文",
                                 to: config(nineKey: true), target: "WXYZ，数字 9", nineKey: true),
                       [.t9Key(digit: "9", letters: "WXYZ")])
    }

    /// 换页时另一指正按着的键作废：之后怎么移动、抬起都不出字
    func testTouchHeldAcrossPageSwitchIsDropped() throws {
        let host = Host(config())
        let keyboard = laidOut(host.config, size: CGSize(width: 390, height: 216))
        keyboard.delegate = host
        let page = try center("数字", in: keyboard), send = try center("发送", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: send)
        keyboard.dispatchTouchBegin(id: 2, at: page)
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(host.actions, [.page(.numbers)])
        keyboard.dispatchTouchMove(id: 1, to: page)
        keyboard.dispatchTouchMove(id: 1, to: send)
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.actions, [.page(.numbers)])
    }

    /// 换页键、中英键还没抬起就按了下一个键：先换页，这一下按新的键位算。以前会丢掉这个字
    func testKeyPressedWhileHoldingAPageKeyLandsOnTheNewPage() throws {
        let size = CGSize(width: 390, height: 216)
        let cases: [(from: KeyboardView.Config, held: String, to: KeyboardView.Config, target: String, nineKey: Bool,
                     expected: [KeyAction])] = [
            (config(), "数字", config(.numbers), "1", false, [.page(.numbers), .symbol("1")]),
            (config(.numbers), "字母", config(), "q", false, [.page(.letters), .letter("q")]),
            (config(), "中文，点按切换到英文", config(chinese: false), "q", false, [.toggleLanguage, .letter("q")]),
            (config(chinese: false), "英文，点按切换到中文", config(nineKey: true), "ABC，数字 2", true,
             [.toggleLanguage, .t9Key(digit: "2", letters: "ABC")]),
        ]
        for c in cases {
            for liftHeldFirst in [true, false] {
                let host = Host(c.from)
                host.usesNineKey = c.nineKey
                let keyboard = laidOut(c.from, size: size)
                keyboard.delegate = host
                let target = try center(c.target, in: laidOut(c.to, size: size))
                keyboard.dispatchTouchBegin(id: 1, at: try center(c.held, in: keyboard))
                XCTAssertEqual(host.actions, [], "单独按着还不换页，滑开可以反悔")
                keyboard.dispatchTouchBegin(id: 2, at: target)
                XCTAssertEqual(host.actions, [c.expected[0]])
                for id in liftHeldFirst ? [1, 2] : [2, 1] { keyboard.dispatchTouchEnd(id: id) }
                XCTAssertEqual(host.actions, c.expected, "按着「\(c.held)」按「\(c.target)」")
                XCTAssertFalse(keys(in: keyboard).contains { $0.isPressed })
            }
        }
    }

    /// 先换到的是符号面板：按键区马上被盖住，后按的那一下不算
    func testKeyPressedWhileHoldingTheSymbolKeyIsCovered() throws {
        let host = Host(config(.numbers))
        let root = makeRoot(host, composing: false)
        host.onTrigger = { if $0 == .page(.symbols) { root.isSymbolPanelVisible = true } }
        root.keyboard.dispatchTouchBegin(id: 1, at: try center("符号", in: root.keyboard))
        root.keyboard.dispatchTouchBegin(id: 2, at: try center("5", in: root.keyboard))
        root.keyboard.dispatchTouchEnd(id: 2)
        root.keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.actions, [.page(.symbols)])
    }

    // MARK: - 滑开就不触发

    /// 回车、空格、中英、换页这些键按错了可以滑开反悔；手指在键附近晃一下照样算
    func testSlidingAwayFromAFunctionKeyCancelsIt() throws {
        let size = CGSize(width: 390, height: 216)
        var composing = config(nineKey: true)
        composing.isComposing = true
        let cases: [(KeyboardView.Config, String, KeyAction)] = [
            (config(), "发送", .returnKey), (config(), "空格", .space), (config(), "数字", .page(.numbers)),
            (config(), "中文，点按切换到英文", .toggleLanguage),
            (config(nineKey: true), "发送", .returnKey), (config(nineKey: true), "换行", .literal("\n")),
            (composing, "重输", .t9Clear), (config(nineKey: true), "空格", .space),
        ]
        for (form, label, action) in cases {
            let host = Host(form)
            host.usesNineKey = form.nineKey
            let keyboard = laidOut(form, size: size)
            keyboard.delegate = host
            let key = try XCTUnwrap(keys(in: keyboard).first { $0.accessibilityLabel == label })
            let start = CGPoint(x: key.frame.midX, y: key.frame.midY)
            let away = CGPoint(x: start.x, y: key.frame.minY > 100 ? key.frame.minY - 70 : key.frame.maxY + 70)

            keyboard.dispatchTouchBegin(id: 1, at: start)
            XCTAssertTrue(key.isPressed)
            keyboard.dispatchTouchMove(id: 1, to: away)
            XCTAssertFalse(key.isPressed, "「\(label)」滑开以后不再亮着")
            keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.actions, [], "「\(label)」滑开以后抬起不触发")

            // 滑开又滑回来，照常触发
            keyboard.dispatchTouchBegin(id: 2, at: start)
            keyboard.dispatchTouchMove(id: 2, to: away)
            keyboard.dispatchTouchMove(id: 2, to: CGPoint(x: start.x, y: start.y + 3))
            XCTAssertTrue(key.isPressed)
            keyboard.dispatchTouchEnd(id: 2)
            XCTAssertEqual(host.actions, [action], label)

            // 滑出去不远：手指抬起时常见的晃动
            host.actions = []
            let settled = laidOut(form, size: size)
            settled.delegate = host
            settled.dispatchTouchBegin(id: 3, at: start)
            settled.dispatchTouchMove(id: 3, to: CGPoint(x: start.x + 12, y: key.frame.minY - 20))
            settled.dispatchTouchEnd(id: 3)
            XCTAssertEqual(host.actions, [action], label)
        }
    }

    /// 滑开的键，另一指按下时也不提前触发；字母和九宫格键不受影响
    func testSlidAwayKeysAreNotCommittedByTheNextPress() throws {
        let size = CGSize(width: 390, height: 216)
        for label in ["空格", "数字"] {
            let host = Host(config())
            let keyboard = laidOut(host.config, size: size)
            keyboard.delegate = host
            let start = try center(label, in: keyboard)
            keyboard.dispatchTouchBegin(id: 1, at: start)
            keyboard.dispatchTouchMove(id: 1, to: CGPoint(x: start.x, y: start.y - 120))
            keyboard.dispatchTouchBegin(id: 2, at: try center("b", in: keyboard))
            XCTAssertEqual(host.actions, [], label)
            keyboard.dispatchTouchEnd(id: 2)
            keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.actions, [.letter("b")], label)
        }
        let nineKey = Host(config(nineKey: true))
        let keyboard = laidOut(nineKey.config, size: size)
        keyboard.delegate = nineKey
        let mno = try center("MNO，数字 6", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: mno)
        keyboard.dispatchTouchMove(id: 1, to: CGPoint(x: mno.x + 90, y: mno.y))
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(nineKey.actions.count, 1, "九宫格的字母键滑到哪儿抬起都要出字")
    }

    /// 在空格上没按住就横着滑：想移光标，不打空格（输入中打空格会把首选上屏）
    func testQuickSlideAlongSpaceTypesNothing() throws {
        let host = Host(config())
        let keyboard = laidOut(host.config, size: CGSize(width: 390, height: 216))
        keyboard.delegate = host
        let space = try center("空格", in: keyboard)
        for (distance, expected) in [(CGFloat(50), 0), (-50, 0), (30, 1), (-30, 1)] {
            host.actions = []
            keyboard.dispatchTouchBegin(id: 1, at: space)
            keyboard.dispatchTouchMove(id: 1, to: CGPoint(x: space.x + distance, y: space.y))
            keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.actions, Array(repeating: .space, count: expected), "横滑 \(distance)")
        }
        // 长按进了光标模式的照旧
        keyboard.dispatchTouchBegin(id: 2, at: space)
        wait(KeyboardView.spaceTrackpadDelay + 0.1)
        keyboard.dispatchTouchMove(id: 2, to: CGPoint(x: space.x + 50, y: space.y))
        XCTAssertTrue(keyboard.isTrackpadActive)
        XCTAssertGreaterThan(host.cursorMoves, 0)
        keyboard.dispatchTouchEnd(id: 2)
    }

    /// 第二指按下让第一指的键先生效、界面当场换页：第二指已经作废，它的气泡不能再弹出来（没有人会去收）
    func testPreviewOfDroppedTouchIsNotShown() throws {
        let root = UIView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
        let host = Host(config())
        let keyboard = laidOut(host.config, size: CGSize(width: 390, height: 216))
        let preview = KeyPreviewView()
        root.addSubview(keyboard)
        root.addSubview(preview)
        keyboard.preview = preview
        keyboard.delegate = host
        // 逗号让输入结束，控制器把界面换到数字页（这里直接换）
        host.onTrigger = { [unowned host, unowned keyboard] action in
            guard action == .symbol(",") else { return }
            host.config.page = .numbers
            keyboard.apply(host.config)
        }
        keyboard.dispatchTouchBegin(id: 1, at: try center("，", in: keyboard))
        XCTAssertFalse(preview.isHidden)
        keyboard.dispatchTouchBegin(id: 2, at: try center("b", in: keyboard))
        XCTAssertEqual(host.actions, [.symbol(",")])
        XCTAssertTrue(preview.isHidden)
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(host.actions, [.symbol(",")])
    }

    /// 九宫格的「换行」是功能键：按下不弹气泡（以前弹出一个空白的），别的手指按下时也不提前触发
    func testNineKeyNewlineActsLikeReturn() throws {
        let root = UIView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
        let host = Host(config(nineKey: true))
        let keyboard = laidOut(host.config, size: CGSize(width: 390, height: 216))
        let preview = KeyPreviewView()
        root.addSubview(keyboard)
        root.addSubview(preview)
        keyboard.preview = preview
        keyboard.delegate = host
        keyboard.dispatchTouchBegin(id: 1, at: try center("换行", in: keyboard))
        XCTAssertTrue(preview.isHidden)
        keyboard.dispatchTouchBegin(id: 2, at: try center("ABC，数字 2", in: keyboard))
        XCTAssertEqual(host.actions, [])
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.actions, [.literal("\n")])
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(host.actions, [.literal("\n"), .t9Key(digit: "2", letters: "ABC")])
    }

    /// 键位表和排布对不上时，对不上的序号当没有这个键，不越界
    func testTrackerIgnoresStaleIndices() {
        let bounds = CGRect(x: 0, y: 0, width: 390, height: 216)
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: false)
        let specs = rows.flatMap { $0 }
        let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: .portrait)
        func center(_ i: Int) -> CGPoint { CGPoint(x: frames[i].frame.midX, y: frames[i].frame.midY) }

        // 排布比键多：按到多出来的框、滑到多出来的框都不算
        var short = KeyboardTouchTracker(specs: Array(specs.prefix(5)), frames: frames)
        XCTAssertEqual(short.begin(id: 1, at: center(20)), KeyboardTouchTracker.Outcome())
        _ = short.begin(id: 2, at: center(4))
        XCTAssertNil(short.move(id: 2, to: center(5)).preview)
        XCTAssertEqual(short.end(id: 2).triggered, [specs[4].action])

        // 键还在、排布没了
        var unframed = KeyboardTouchTracker(specs: specs, frames: frames)
        _ = unframed.begin(id: 1, at: center(10))
        unframed.updateKeys(specs: specs, frames: [])
        _ = unframed.move(id: 1, to: center(11))
        XCTAssertEqual(unframed.end(id: 1).triggered, [specs[10].action])

        // 按着的键没了
        for id in 0..<3 {
            var shrunk = KeyboardTouchTracker(specs: specs, frames: frames)
            _ = shrunk.begin(id: id, at: center(specs.count - 1))
            shrunk.updateKeys(specs: Array(specs.prefix(5)), frames: Array(frames.prefix(5)))
            XCTAssertTrue(shrunk.pressedKeyIndices.isEmpty)
            XCTAssertFalse(shrunk.isLetterComing)
            XCTAssertEqual(shrunk.move(id: id, to: center(0)), KeyboardTouchTracker.Outcome())
            XCTAssertEqual(shrunk.end(id: id), KeyboardTouchTracker.Outcome())
        }
    }

    // MARK: - 面板盖住按键区

    private struct Panel {
        let name: String
        var composing = false
        let set: (KeyboardRootView, Bool) -> Void
    }

    private let panels = [
        Panel(name: "快捷设置") { $0.isSettingsExpanded = $1 },
        Panel(name: "候选网格", composing: true) { $0.isGridExpanded = $1 },
        Panel(name: "语音") { $0.isVoiceActive = $1 },
        Panel(name: "符号") { $0.isSymbolPanelVisible = $1 },
    ]

    private func makeRoot(_ host: Host, composing: Bool) -> KeyboardRootView {
        let root = KeyboardRootView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
        root.isComposing = composing
        root.keyboard.apply(host.config)
        root.keyboard.delegate = host
        root.layoutIfNeeded()
        return root
    }

    func testBackspaceStopsRepeatingUnderEveryPanel() throws {
        for panel in panels {
            let host = Host(config())
            let root = makeRoot(host, composing: panel.composing)
            let backspace = try center("删除", in: root.keyboard)
            root.keyboard.dispatchTouchBegin(id: 1, at: backspace)
            wait(BackspaceRepeater.delay + 4 * BackspaceRepeater.interval)
            XCTAssertEqual(host.actions, [.backspace])
            XCTAssertGreaterThan(host.repeats.count, 1, "按住应当连删")
            XCTAssertEqual(host.repeats, Array(0..<host.repeats.count))

            panel.set(root, true)
            let deleted = host.repeats.count
            XCTAssertEqual(host.deleteEnds, 1, "\(panel.name)盖住就算抬起")
            XCTAssertFalse(keys(in: root.keyboard).contains { $0.isPressed }, panel.name)
            wait(4 * BackspaceRepeater.interval)
            XCTAssertEqual(host.repeats.count, deleted, "\(panel.name)盖住以后还在删")
            root.keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.repeats.count, deleted, panel.name)
            XCTAssertEqual(host.deleteEnds, 1, panel.name)

            // 盖上之前就排着队的按下，盖住以后才派发
            root.keyboard.dispatchTouchBegin(id: 2, at: backspace)
            root.keyboard.dispatchTouchEnd(id: 2)
            XCTAssertEqual(host.actions, [.backspace], panel.name)
            XCTAssertEqual(host.deleteEnds, 1, panel.name)

            // 收起面板后照常连删，抬手即停
            panel.set(root, false)
            root.layoutIfNeeded()
            root.keyboard.dispatchTouchBegin(id: 3, at: backspace)
            wait(BackspaceRepeater.delay + 4 * BackspaceRepeater.interval)
            XCTAssertEqual(host.actions, [.backspace, .backspace], panel.name)
            XCTAssertGreaterThan(host.repeats.count, deleted + 1, panel.name)
            root.keyboard.dispatchTouchEnd(id: 3)
            XCTAssertEqual(host.deleteEnds, 2, panel.name)
            let total = host.repeats.count
            wait(3 * BackspaceRepeater.interval)
            XCTAssertEqual(host.repeats.count, total)
        }
    }

    func testSpaceAndLettersAreDroppedUnderEveryPanel() throws {
        for panel in panels {
            let host = Host(config())
            let root = makeRoot(host, composing: panel.composing)
            let space = try center("空格", in: root.keyboard), a = try center("a", in: root.keyboard)

            // 长按倒计时中途盖住：不进光标模式，抬手也不出空格
            root.keyboard.dispatchTouchBegin(id: 1, at: space)
            panel.set(root, true)
            wait(KeyboardView.spaceTrackpadDelay + 0.1)
            XCTAssertFalse(root.keyboard.isTrackpadActive, panel.name)
            root.keyboard.dispatchTouchEnd(id: 1)
            panel.set(root, false)
            root.layoutIfNeeded()

            // 已经在光标模式：退出，之后滑动不再移光标
            root.keyboard.dispatchTouchBegin(id: 2, at: space)
            wait(KeyboardView.spaceTrackpadDelay + 0.1)
            XCTAssertTrue(root.keyboard.isTrackpadActive)
            panel.set(root, true)
            XCTAssertEqual(host.trackpadChanges, [true, false], panel.name)
            root.keyboard.dispatchTouchMove(id: 2, to: CGPoint(x: space.x + 60, y: space.y))
            root.keyboard.dispatchTouchEnd(id: 2)
            XCTAssertEqual(host.cursorMoves, 0, panel.name)
            panel.set(root, false)
            root.layoutIfNeeded()

            // 字母：气泡和高亮收掉，抬手不出字
            root.keyboard.dispatchTouchBegin(id: 3, at: a)
            XCTAssertFalse(root.preview.isHidden)
            XCTAssertEqual(keys(in: root.keyboard).filter(\.isPressed).count, 1)
            panel.set(root, true)
            XCTAssertTrue(root.preview.isHidden, panel.name)
            XCTAssertFalse(keys(in: root.keyboard).contains { $0.isPressed }, panel.name)
            root.keyboard.dispatchTouchEnd(id: 3)
            XCTAssertEqual(host.actions, [], panel.name)
        }
    }

    /// 九宫格左侧竖栏也属于按键区：按着标点时盖住，抬手不出标点
    func testNineKeyRailIsInertWhileCovered() throws {
        var nineKey = config(nineKey: true)
        nineKey.t9SideRailMode = .punctuation(["，"])
        let host = Host(nineKey)
        let root = makeRoot(host, composing: false)
        let rail = try XCTUnwrap(root.keyboard.subviews.compactMap { $0 as? T9SideRailView }.first)
        root.isSettingsExpanded = true
        rail.onSelectPunctuation?("，")
        XCTAssertEqual(host.punctuation, [])
        root.isSettingsExpanded = false
        rail.onSelectPunctuation?("，")
        XCTAssertEqual(host.punctuation, ["，"])
    }

    /// 竖栏外面到屏幕左边、到按键区顶还有几个点宽的缝：按在那里算按在竖栏最近的一项上，别处不受影响
    func testNineKeyRailTakesPressesInTheGapAroundIt() throws {
        var nineKey = config(nineKey: true)
        nineKey.t9SideRailMode = .punctuation(["，", "。", "？", "！"])
        let keyboard = laidOut(nineKey, size: CGSize(width: 390, height: 216))
        let rail = try XCTUnwrap(keyboard.subviews.compactMap { $0 as? T9SideRailView }.first)
        rail.layoutIfNeeded()
        XCTAssertGreaterThan(rail.frame.minX, 0)
        XCTAssertGreaterThan(rail.frame.minY, 0)
        func hit(_ x: CGFloat, _ y: CGFloat) -> String? {
            var view = keyboard.hitTest(CGPoint(x: x, y: y), with: nil)
            while let current = view, !(current is UIControl) { view = current.superview }
            return view?.accessibilityLabel
        }
        let inside = hit(rail.frame.midX, rail.frame.minY + 10)
        XCTAssertNotNil(inside)
        XCTAssertEqual(hit(0.5, rail.frame.minY + 10), inside)
        XCTAssertEqual(hit(rail.frame.midX, 0.5), inside)
        XCTAssertEqual(hit(0.5, 0.5), inside)
        // 右边、下面归别的键
        XCTAssertNil(hit(rail.frame.maxX + 1, rail.frame.minY + 10))
        XCTAssertNil(hit(rail.frame.midX, rail.frame.maxY + 1))
    }

    // MARK: - 旁白

    /// 上档键要念得出现在是哪种状态，字母键念出来的大小写和要打的一样
    func testVoiceOverTellsTheShiftState() throws {
        for (shift, value, letter) in [(ShiftState.Mode.off, "小写", "a"), (.once, "下一个字母大写", "A"), (.locked, "大写锁定", "A")] {
            var form = config(chinese: false)
            form.shift = shift
            let keyboard = laidOut(form, size: CGSize(width: 390, height: 216))
            let key = try XCTUnwrap(keys(in: keyboard).first { $0.accessibilityLabel == "上档" })
            XCTAssertEqual(key.accessibilityValue, value)
            XCTAssertNoThrow(try center(letter, in: keyboard))
            form.page = .numbers
            keyboard.apply(form)
            XCTAssertFalse(keys(in: keyboard).contains { $0.accessibilityValue != nil }, "换页以后别的键不带着这句")
        }
    }

    // MARK: - 空格与字母连打

    /// 把键盘和真正的按键规则接起来，像控制器那样每次变化都重画
    private final class Typing: KeyboardViewDelegate {
        let controller: InputController
        let output = RecordingTextOutput()
        let keyboard = KeyboardView(frame: CGRect(x: 0, y: 0, width: 390, height: 216))

        init(engine: IMEEngine, layout: IMESettings.KeyboardLayoutMode = .qwerty) {
            controller = InputController(makeEngine: { engine })
            controller.output = output
            var settings = IMESettings()
            settings.keyboardLayout = layout
            controller.apply(settings)
            controller.ensureEngine()
            keyboard.delegate = self
            controller.onChange = { [weak self] in self?.render() }
            render()
            keyboard.layoutIfNeeded()
        }

        func render() {
            var config = KeyboardView.Config()
            config.chineseMode = controller.isChineseMode
            config.nineKey = controller.isT9ModeActive
            config.isComposing = controller.isComposing
            keyboard.apply(config)
        }

        func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) {
            switch action {
            case .letter(let c): controller.typeLetter(c)
            case .t9Key(let d, _): controller.typeT9Key(d)
            case .space: controller.space()
            case .toggleLanguage: controller.toggleLanguage()
            default: XCTFail("没想到会触发 \(action)")
            }
        }
        func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {}
        func keyboardView(_ keyboardView: KeyboardView, isLetterComing: Bool) { controller.holdAI(isLetterComing) }
    }

    private func tap(_ label: String, _ typing: Typing) throws {
        let point = try center(label, in: typing.keyboard)
        typing.keyboard.dispatchTouchBegin(id: label, at: point)
        typing.keyboard.dispatchTouchEnd(id: label)
    }

    /// 按住空格时点一下另一个键
    private func tapWhileHoldingSpace(_ label: String, _ typing: Typing) throws {
        let space = try center("空格", in: typing.keyboard), point = try center(label, in: typing.keyboard)
        typing.keyboard.dispatchTouchBegin(id: "space", at: space)
        typing.keyboard.dispatchTouchBegin(id: "other", at: point)
        typing.keyboard.dispatchTouchEnd(id: "other")
        typing.keyboard.dispatchTouchEnd(id: "space")
    }

    func testSpaceHeldBeforeALetterComesFirst() throws {
        // 英文
        let english = Typing(engine: RecordingEngine())
        try tap("中文，点按切换到英文", english)
        try tapWhileHoldingSpace("b", english)
        XCTAssertEqual(english.output.hostText, " b")
        // 等过长按的时间，不会再冒出光标模式
        wait(KeyboardView.spaceTrackpadDelay + 0.1)
        XCTAssertFalse(english.keyboard.isTrackpadActive)

        // 中文：空格选中「你」，h 开始新的输入
        let chinese = Typing(engine: MockEngine())
        try tap("n", chinese)
        try tap("i", chinese)
        try tapWhileHoldingSpace("h", chinese)
        XCTAssertEqual(chinese.output.hostText, "你")
        XCTAssertEqual(chinese.controller.view.preeditText, "h")

        // 九宫格：空格让组合结束、键面当场换掉，另一指的数字键不能丢
        let engine = RecordingEngine()
        let nineKey = Typing(engine: engine, layout: .nineKey)
        try tap("MNO，数字 6", nineKey)
        try tap("GHI，数字 4", nineKey)
        try tapWhileHoldingSpace("GHI，数字 4", nineKey)
        XCTAssertEqual(nineKey.output.hostText, "<64>")
        XCTAssertEqual(engine.buffer, "4")
    }

    /// 空格提前上屏以后才暂停 AI：反过来的话，处理空格会把暂停解除掉
    func testAIIsHeldAfterRolledOverSpace() throws {
        let engine = RecordingEngine()
        let typing = Typing(engine: engine)
        try tap("n", typing)
        let seen = engine.calls.count
        let space = try center("空格", in: typing.keyboard), h = try center("h", in: typing.keyboard)
        typing.keyboard.dispatchTouchBegin(id: 1, at: space)
        typing.keyboard.dispatchTouchBegin(id: 2, at: h)
        let calls = engine.calls[seen...].filter { $0 == .handle(.space) || $0 == .holdAI(true) || $0 == .holdAI(false) }
        XCTAssertEqual(calls, [.handle(.space), .holdAI(true)])
    }

    /// 同一批到的按下系统不分先后：时间一样时字母在前、空格在后
    func testPressesOfOneEventPutSpaceLast() throws {
        XCTAssertEqual(KeyboardTouchTracker.beginOrder(times: [1, 1], isSpace: [true, false]), [1, 0])
        XCTAssertEqual(KeyboardTouchTracker.beginOrder(times: [1, 1], isSpace: [false, true]), [0, 1])
        XCTAssertEqual(KeyboardTouchTracker.beginOrder(times: [5, 5, 5], isSpace: [true, false, false]), [1, 2, 0])
        // 时间分得出先后时照时间
        XCTAssertEqual(KeyboardTouchTracker.beginOrder(times: [1, 2], isSpace: [true, false]), [0, 1])
        XCTAssertEqual(KeyboardTouchTracker.beginOrder(times: [2, 1], isSpace: [false, true]), [1, 0])
        XCTAssertEqual(KeyboardTouchTracker.beginOrder(times: [], isSpace: []), [])

        let bounds = CGRect(x: 0, y: 0, width: 390, height: 216)
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: true)
        let specs = rows.flatMap { $0 }
        let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: .portrait)
        let tracker = KeyboardTouchTracker(specs: specs, frames: frames)
        for (index, spec) in specs.enumerated() {
            let point = CGPoint(x: frames[index].frame.midX, y: frames[index].frame.midY)
            XCTAssertEqual(tracker.isSpaceKey(at: point), spec.action == .space, "\(spec.action)")
        }
    }

    /// 前一个空格还没抬手就按下第二个（分栏键盘的两个空格）：前一个上屏，这一个照样能长按进光标模式
    func testSecondSpacePressStillEntersCursorMode() throws {
        let typing = Typing(engine: RecordingEngine())
        try tap("中文，点按切换到英文", typing)
        let space = try center("空格", in: typing.keyboard)
        typing.keyboard.dispatchTouchBegin(id: 1, at: space)
        typing.keyboard.dispatchTouchBegin(id: 2, at: space)
        XCTAssertEqual(typing.output.hostText, " ")
        wait(KeyboardView.spaceTrackpadDelay + 0.1)
        XCTAssertTrue(typing.keyboard.isTrackpadActive)
        typing.keyboard.dispatchTouchEnd(id: 1)
        typing.keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(typing.output.hostText, " ", "进了光标模式的那个空格抬手时不打字")
        XCTAssertFalse(typing.keyboard.isTrackpadActive)
    }

    func testOnlySpaceJoinsRollover() throws {
        let bounds = CGRect(x: 0, y: 0, width: 390, height: 216)
        let rows = KeyboardLayout.rows(for: .letters, chineseMode: true, showsGlobe: true)
        let specs = rows.flatMap { $0 }
        let frames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: .portrait)
        func center(_ action: KeyAction) throws -> CGPoint {
            let i = try XCTUnwrap(specs.firstIndex { $0.action == action })
            return CGPoint(x: frames[i].frame.midX, y: frames[i].frame.midY)
        }
        let b = try center(.letter("b"))

        // 空格 → b → 空格 → a，手指全部重叠：照按下的先后
        var tracker = KeyboardTouchTracker(specs: specs, frames: frames)
        let space = try center(.space)
        XCTAssertEqual(tracker.begin(id: 1, at: space).triggered, [])
        let second = tracker.begin(id: 2, at: b)
        XCTAssertEqual(second.triggered, [.space])
        XCTAssertTrue(second.cancelSpaceTrackpad)
        XCTAssertFalse(tracker.activateSpaceTrackpad().trackpadActivated)
        XCTAssertEqual(tracker.end(id: 1).triggered, [], "已经上屏的空格抬手时不再触发")
        XCTAssertEqual(tracker.begin(id: 3, at: space).triggered, [.letter("b")])
        XCTAssertEqual(tracker.begin(id: 4, at: try center(.letter("a"))).triggered, [.space])
        XCTAssertEqual(tracker.end(id: 2).triggered, [])
        XCTAssertEqual(tracker.end(id: 4).triggered, [.letter("a")])
        XCTAssertEqual(tracker.end(id: 3).triggered, [])

        // 回车、中英、换页、地球键照旧等抬手；上档按下时已经生效
        for action in [KeyAction.returnKey, .toggleLanguage, .page(.numbers), .globe, .shift] {
            var other = KeyboardTouchTracker(specs: specs, frames: frames)
            _ = other.begin(id: 1, at: try center(action))
            XCTAssertEqual(other.begin(id: 2, at: b).triggered, [], "\(action)")
            XCTAssertEqual(other.end(id: 2).triggered, [.letter("b")])
        }
    }
}
