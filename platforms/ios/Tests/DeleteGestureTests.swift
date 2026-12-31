import UIKit
import XCTest

/// 按着删除键滑动：从真实的按键视图派发触摸，看交给控制器的是什么
final class DeleteGestureTests: XCTestCase {
    private enum Event: Equatable {
        case trigger(KeyAction)
        case repeated(Int)
        case slide(Int)
        case armed(DeleteGesture)
        case performed(DeleteGesture)
        case ended
    }

    private final class Host: KeyboardViewDelegate {
        var events: [Event] = []
        var canPerform = true
        func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) { events.append(.trigger(action)) }
        func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {}
        func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool) {}
        func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int) {}
        func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String) {}
        func keyboardView(_ keyboardView: KeyboardView, didRepeatBackspace tick: Int) { events.append(.repeated(tick)) }
        func keyboardView(_ keyboardView: KeyboardView, didSlideBackspaceBy count: Int) { events.append(.slide(count)) }
        func keyboardView(_ keyboardView: KeyboardView, willPerform gesture: DeleteGesture) -> Bool {
            events.append(.armed(gesture))
            return canPerform
        }
        func keyboardView(_ keyboardView: KeyboardView, didPerform gesture: DeleteGesture) { events.append(.performed(gesture)) }
        func keyboardViewDidEndBackspace(_ keyboardView: KeyboardView) { events.append(.ended) }

        var steps: Int {
            events.reduce(0) {
                if case .slide(let count) = $1 { return $0 + count }
                return $0
            }
        }
    }

    private let host = Host()
    private let preview = KeyPreviewView()
    private var config = KeyboardView.Config()

    private func makeKeyboard(size: CGSize = CGSize(width: 390, height: 216)) -> KeyboardView {
        config.returnTitle = "发送"
        let root = UIView(frame: CGRect(x: 0, y: 0, width: size.width, height: size.height + 50))
        let keyboard = KeyboardView(frame: CGRect(x: 0, y: 50, width: size.width, height: size.height))
        root.addSubview(keyboard)
        root.addSubview(preview)
        keyboard.preview = preview
        keyboard.delegate = host
        keyboard.apply(config)
        keyboard.layoutIfNeeded()
        host.events = []
        roots.append(root)
        return keyboard
    }
    private var roots: [UIView] = []

    private func key(_ label: String, in keyboard: KeyboardView) throws -> KeyView {
        try XCTUnwrap(keyboard.subviews.compactMap { $0 as? KeyView }.first { !$0.isHidden && $0.accessibilityLabel == label }, label)
    }

    private func center(_ label: String, in keyboard: KeyboardView) throws -> CGPoint {
        let frame = try key(label, in: keyboard).frame
        return CGPoint(x: frame.midX, y: frame.midY)
    }

    private func offset(_ point: CGPoint, _ dx: CGFloat, _ dy: CGFloat) -> CGPoint {
        CGPoint(x: point.x + dx, y: point.y + dy)
    }

    private func wait(_ seconds: TimeInterval) {
        RunLoop.main.run(until: Date(timeIntervalSinceNow: seconds))
    }

    // MARK: - 左右滑

    func testSlidingCountsStepsBothWays() throws {
        for (nineKey, chinese) in [(false, true), (true, true), (false, false)] {
            config.nineKey = nineKey
            config.chineseMode = chinese
            let keyboard = makeKeyboard()
            let start = try center("删除", in: keyboard)
            keyboard.dispatchTouchBegin(id: 1, at: start)
            keyboard.dispatchTouchMove(id: 1, to: offset(start, -12, 3))
            XCTAssertEqual(host.events, [.trigger(.backspace)], "手指晃一点不算滑")
            keyboard.dispatchTouchMove(id: 1, to: offset(start, -18, 3))
            XCTAssertEqual(host.steps, 1)
            for x in stride(from: -20, through: -78, by: -2) { keyboard.dispatchTouchMove(id: 1, to: offset(start, CGFloat(x), 5)) }
            XCTAssertEqual(host.steps, 6, "过线一个，之后每 10 pt 一个")
            // 滑回来，手指这时偏上偏下都不要紧
            for x in stride(from: -78, through: -8, by: 2) { keyboard.dispatchTouchMove(id: 1, to: offset(start, CGFloat(x), -60)) }
            XCTAssertEqual(host.steps, 0, "滑着删掉的都放回来了")
            keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -60))
            XCTAssertEqual(host.steps, -1, "滑回按下的地方，按下时删的那一个也放回来")
            keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.events.last, .ended)
            XCTAssertFalse(host.events.contains { if case .armed = $0 { return true }; return false }, "已经在滑了，不会变成清空")
            wait(BackspaceRepeater.delay + 2 * BackspaceRepeater.interval)
            XCTAssertEqual(host.events.last, .ended)
        }
    }

    func testOneFastFlickCountsTheSameAsSmallSteps() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, -100, 0))
        XCTAssertEqual(host.steps, 8)
        // 离得远了，每 6 pt 一个
        keyboard.dispatchTouchMove(id: 1, to: offset(start, -160, 0))
        XCTAssertEqual(host.steps, 18)
        keyboard.dispatchTouchMove(id: 1, to: start)
        XCTAssertEqual(host.steps, -1)
        keyboard.dispatchTouchEnd(id: 1)
    }

    /// 按住已经在连删时手指总会动一点：要滑得更远才算，滑起来以后连删停下
    func testSlidingWhileRepeatingNeedsALongerWay() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        wait(BackspaceRepeater.delay + 2.5 * BackspaceRepeater.interval)
        XCTAssertTrue(host.events.contains(.repeated(0)))
        keyboard.dispatchTouchMove(id: 1, to: offset(start, -25, 0))
        XCTAssertEqual(host.steps, 0)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, -31, 0))
        XCTAssertEqual(host.steps, 1)
        let count = host.events.count
        wait(3 * BackspaceRepeater.interval)
        XCTAssertEqual(host.events.count, count, "滑起来以后不再自己连删")
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.events.last, .ended)
    }

    // MARK: - 上滑清空、下滑撤销

    func testUpClearsAndDownUndoesOnRelease() throws {
        for (dy, gesture, title) in [(-44.0, DeleteGesture.clear, "松开清空"), (44.0, .undo, "松开撤销")] {
            let keyboard = makeKeyboard()
            let start = try center("删除", in: keyboard)
            keyboard.dispatchTouchBegin(id: 1, at: start)
            keyboard.dispatchTouchMove(id: 1, to: offset(start, 4, dy / 2))
            XCTAssertTrue(preview.isHidden)
            keyboard.dispatchTouchMove(id: 1, to: offset(start, 6, dy))
            XCTAssertEqual(host.events, [.trigger(.backspace), .armed(gesture)], "松开以前什么都不做")
            XCTAssertFalse(preview.isHidden)
            XCTAssertEqual(preview.subviews.compactMap { ($0 as? UILabel)?.text }, [title])
            keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.events, [.trigger(.backspace), .armed(gesture), .performed(gesture), .ended])
            XCTAssertTrue(preview.isHidden)
        }
    }

    func testSlidingBackCallsItOff() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -50))
        keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -30))
        XCTAssertFalse(preview.isHidden, "还没滑回按键，照样算")
        keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -10))
        XCTAssertTrue(preview.isHidden)
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.events, [.trigger(.backspace), .armed(.clear), .ended])
    }

    /// 系统打断（来电话、手势冲突）不等于松开
    func testCancelledTouchPerformsNothing() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -60))
        keyboard.dispatchTouchEnd(id: 1, trigger: false)
        XCTAssertEqual(host.events, [.trigger(.backspace), .armed(.clear), .ended])
        XCTAssertTrue(preview.isHidden)
    }

    func testCoveringTheKeyboardCallsItOff() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -60))
        keyboard.isUserInteractionEnabled = false
        XCTAssertEqual(host.events.last, .ended)
        XCTAssertTrue(preview.isHidden)
        keyboard.isUserInteractionEnabled = true
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertFalse(host.events.contains(.performed(.clear)))
        XCTAssertEqual(host.events.filter { $0 == .ended }.count, 1)
    }

    func testNothingToClearShowsNoHint() throws {
        host.canPerform = false
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, 0, -60))
        XCTAssertTrue(preview.isHidden)
        keyboard.dispatchTouchEnd(id: 1)
    }

    // MARK: - 和别的手指

    func testOtherFingersAreIgnoredWhileSliding() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        let q = try center("q", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, -40, 0))
        keyboard.dispatchTouchBegin(id: 2, at: q)
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertFalse(host.events.contains(.trigger(.letter("q"))))
        keyboard.dispatchTouchEnd(id: 1)
        keyboard.dispatchTouchBegin(id: 3, at: q)
        keyboard.dispatchTouchEnd(id: 3)
        XCTAssertEqual(host.events.last, .trigger(.letter("q")))
    }

    /// 按住删除键还没抬起就去按别的键：按着的到此为止，不能接着删刚打的
    func testAnotherKeyEndsTheHold() throws {
        for hold in [0.0, BackspaceRepeater.delay + 1.5 * BackspaceRepeater.interval] {
            let keyboard = makeKeyboard()
            let start = try center("删除", in: keyboard)
            keyboard.dispatchTouchBegin(id: 1, at: start)
            wait(hold)
            keyboard.dispatchTouchBegin(id: 2, at: try center("n", in: keyboard))
            XCTAssertEqual(host.events.last, .ended)
            keyboard.dispatchTouchEnd(id: 2)
            XCTAssertEqual(host.events.last, .trigger(.letter("n")))
            let count = host.events.count
            wait(BackspaceRepeater.delay + 2 * BackspaceRepeater.interval)
            keyboard.dispatchTouchMove(id: 1, to: offset(start, -60, 0))
            keyboard.dispatchTouchEnd(id: 1)
            XCTAssertEqual(host.events.count, count, "\(host.events)")
        }
    }

    /// 点删除键时手指蹭出去一点，另一只手同时打的字母要算数；滑得远的是有意的，滑回来以后也还是
    func testALetterTypedDuringASlightSlipCounts() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        let a = try center("a", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchMove(id: 1, to: offset(start, -20, 4))
        keyboard.dispatchTouchBegin(id: 2, at: a)
        keyboard.dispatchTouchEnd(id: 1)
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(host.events, [.trigger(.backspace), .slide(1), .ended, .trigger(.letter("a"))])

        host.events = []
        keyboard.dispatchTouchBegin(id: 3, at: start)
        keyboard.dispatchTouchMove(id: 3, to: offset(start, -60, 0))
        keyboard.dispatchTouchMove(id: 3, to: offset(start, -20, 0))
        keyboard.dispatchTouchBegin(id: 4, at: a)
        keyboard.dispatchTouchEnd(id: 4)
        keyboard.dispatchTouchEnd(id: 3)
        XCTAssertFalse(host.events.contains(.trigger(.letter("a"))))
        XCTAssertEqual(host.events.last, .ended)
    }

    /// 旁白在删除键上的两个操作。「撤销删除」不能先删一个：有的输入框里那一个放不回来
    func testVoiceOverActions() throws {
        let keyboard = makeKeyboard()
        let actions = try XCTUnwrap(key("删除", in: keyboard).accessibilityCustomActions)
        XCTAssertEqual(actions.map(\.name), ["清空", "撤销删除"])
        XCTAssertEqual(actions[0].actionHandler?(actions[0]), true)
        XCTAssertEqual(host.events, [.trigger(.backspace), .performed(.clear), .ended])
        host.events = []
        XCTAssertEqual(actions[1].actionHandler?(actions[1]), true)
        XCTAssertEqual(host.events, [.armed(.undo), .performed(.undo)])
        host.events = []
        host.canPerform = false
        XCTAssertEqual(actions[1].actionHandler?(actions[1]), false, "没有可撤销的")
        XCTAssertEqual(host.events, [.armed(.undo)])
    }

    /// 两根手指先后点删除键：后一根还按着时，前一根抬起不能把它的连删停掉
    func testSecondFingerOnDeleteKeepsRepeating() throws {
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        keyboard.dispatchTouchBegin(id: 2, at: start)
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.events, [.trigger(.backspace), .ended, .trigger(.backspace)])
        wait(BackspaceRepeater.delay + 2.5 * BackspaceRepeater.interval)
        XCTAssertTrue(host.events.contains(.repeated(1)))
        keyboard.dispatchTouchEnd(id: 2)
        XCTAssertEqual(host.events.last, .ended)
    }

    // MARK: - 关掉手势

    func testOnByDefaultAndForSettingsSavedByEarlierVersions() throws {
        XCTAssertTrue(IMESettings().deleteKeyGestures)
        func decode(_ json: String) throws -> IMESettings { try JSONDecoder().decode(IMESettings.self, from: Data(json.utf8)) }
        XCTAssertTrue(try decode("{}").deleteKeyGestures, "旧版存的设置里没有这一项")
        XCTAssertFalse(try decode(#"{"deleteKeyGestures": false}"#).deleteKeyGestures)
        var settings = IMESettings()
        settings.deleteKeyGestures = false
        XCTAssertEqual(try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(settings)), settings)
    }

    func testTurnedOffItOnlyDeletesAndRepeats() throws {
        config.deleteGestures = false
        let keyboard = makeKeyboard()
        let start = try center("删除", in: keyboard)
        XCTAssertNil(try key("删除", in: keyboard).accessibilityCustomActions)
        keyboard.dispatchTouchBegin(id: 1, at: start)
        for (dx, dy) in [(-60.0, 0.0), (0, -60), (0, 60)] { keyboard.dispatchTouchMove(id: 1, to: offset(start, dx, dy)) }
        wait(BackspaceRepeater.delay + 2.5 * BackspaceRepeater.interval)
        keyboard.dispatchTouchEnd(id: 1)
        XCTAssertEqual(host.events, [.trigger(.backspace), .repeated(0), .repeated(1), .ended])
    }

    // MARK: - 旁白

    func testVoiceOverOffersBothActions() throws {
        let keyboard = makeKeyboard()
        let actions = try XCTUnwrap(try key("删除", in: keyboard).accessibilityCustomActions)
        XCTAssertEqual(actions.map(\.name), ["清空", "撤销删除"])
        XCTAssertNil(try key("q", in: keyboard).accessibilityCustomActions)
    }

    // MARK: - 每种键位

    /// 折叠屏、分离键盘、数字页、九宫格：删除键都在，都能滑
    func testEveryLayoutHasASlidableDeleteKey() throws {
        var checked = 0
        for size in [CGSize(width: 390, height: 216), CGSize(width: 844, height: 160), CGSize(width: 951, height: 208)] {
            for page in [KeyboardPage.letters, .numbers, .symbols] {
                for (nineKey, split) in [(false, false), (true, false), (false, true)] {
                    if split, size.width < 900 { continue }
                    config.page = page
                    config.nineKey = nineKey
                    config.split = split
                    let keyboard = makeKeyboard(size: size)
                    let start = try center("删除", in: keyboard)
                    keyboard.dispatchTouchBegin(id: 1, at: start)
                    keyboard.dispatchTouchMove(id: 1, to: offset(start, -48, 0))
                    XCTAssertEqual(host.steps, 3, "\(size) \(page) \(nineKey) \(split)")
                    keyboard.dispatchTouchEnd(id: 1)
                    keyboard.dispatchTouchBegin(id: 2, at: start)
                    keyboard.dispatchTouchMove(id: 2, to: offset(start, 0, -max(50, keyboard.bounds.height / 4)))
                    keyboard.dispatchTouchEnd(id: 2)
                    XCTAssertTrue(host.events.contains(.performed(.clear)), "\(size) \(page) \(nineKey) \(split)")
                    checked += 1
                }
            }
        }
        XCTAssertGreaterThan(checked, 15)
    }

    // MARK: - 符号面板和工具条

    func testSymbolPanelDeleteKeyRepeatsAndEnds() throws {
        final class PanelHost: SymbolPanelDelegate {
            var events: [String] = []
            func symbolPanel(_ panel: SymbolPanelView, didSelectSymbol text: String) {}
            func symbolPanel(_ panel: SymbolPanelView, didSelectCategory category: SymbolCategory) {}
            func symbolPanelDidToggleLock(_ panel: SymbolPanelView) {}
            func symbolPanelDidTapBack(_ panel: SymbolPanelView) {}
            func symbolPanelDidTriggerBackspace(_ panel: SymbolPanelView) { events.append("down") }
            func symbolPanel(_ panel: SymbolPanelView, didRepeatBackspace tick: Int) { events.append("\(tick)") }
            func symbolPanelDidEndBackspace(_ panel: SymbolPanelView) { events.append("up") }
            func symbolPanelDidTouchDown(_ panel: SymbolPanelView) {}
        }
        let panel = SymbolPanelView()
        let host = PanelHost()
        panel.delegate = host
        let button = try XCTUnwrap(panel.descendants(of: UIButton.self).first { $0.accessibilityLabel == "删除" })
        func send(_ event: UIControl.Event) {
            for target in button.allTargets {
                for name in button.actions(forTarget: target, forControlEvent: event) ?? [] {
                    _ = (target as NSObject).perform(Selector(name))
                }
            }
        }
        send(.touchDown)
        wait(BackspaceRepeater.delay + 2.5 * BackspaceRepeater.interval)
        send(.touchUpInside)
        XCTAssertEqual(host.events, ["down", "0", "1", "up"])
        // 按着时面板收起了：算抬起，之后真抬起不再报第二次
        host.events = []
        send(.touchDown)
        panel.isHidden = true
        send(.touchUpInside)
        wait(BackspaceRepeater.delay + 2 * BackspaceRepeater.interval)
        XCTAssertEqual(host.events, ["down", "up"])
    }

    func testToolbarShowsTheUndoButton() throws {
        for width in [320.0, 390, 951] {
            let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: width, height: 50))
            var undone = 0
            toolbar.onUndoDeletion = { undone += 1 }
            let button = try XCTUnwrap(toolbar.descendants(of: UIButton.self).first { $0.accessibilityIdentifier == "undoDeletionButton" })
            toolbar.layoutIfNeeded()
            XCTAssertTrue(button.isHidden)
            toolbar.setUndoDeletionVisible(true)
            toolbar.layoutIfNeeded()
            XCTAssertFalse(button.isHidden)
            XCTAssertTrue(toolbar.bounds.contains(button.convert(button.bounds, to: toolbar)), "\(width)")
            XCTAssertGreaterThan(button.bounds.width, 60)
            button.sendActions(for: .touchUpInside)
            XCTAssertEqual(undone, 1)
            toolbar.setUndoDeletionVisible(false)
            toolbar.layoutIfNeeded()
            XCTAssertTrue(button.isHidden)
        }
    }
}

private extension UIView {
    func descendants<T: UIView>(of type: T.Type) -> [T] {
        subviews.flatMap { ($0 as? T).map { [$0] } ?? [] } + subviews.flatMap { $0.descendants(of: type) }
    }
}
