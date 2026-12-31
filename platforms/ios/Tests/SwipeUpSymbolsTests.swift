import UIKit
import XCTest

/// 「上划输入数字和符号」这个开关：默认打开，和没有开关时一样；关掉以后字母键和九宫格键只剩字母
final class SwipeUpSymbolsTests: XCTestCase {
    private final class Host: KeyboardViewDelegate {
        var actions: [KeyAction] = []
        func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) { actions.append(action) }
        func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {}
    }

    private struct Form {
        let name: String
        let size: CGSize
        var config: KeyboardView.Config
    }

    /// 有字母键的每一种键盘：直板竖屏、横屏、展开屏分离，全拼、双拼、英文、大写，九宫格空闲和输入中
    private var letterForms: [Form] {
        func form(_ name: String, _ width: CGFloat, _ height: CGFloat, _ change: (inout KeyboardView.Config) -> Void) -> Form {
            var config = KeyboardView.Config()
            config.returnTitle = "发送"
            change(&config)
            return Form(name: name, size: CGSize(width: width, height: height), config: config)
        }
        return [
            form("全键盘", 390, 216) { _ in },
            form("全键盘（地球键）", 375, 216) { $0.showsGlobe = true },
            form("全键盘大写", 440, 224) { $0.shift = .once },
            form("英文", 390, 216) { $0.chineseMode = false },
            form("双拼", 375, 216) { $0.shuangpin = .xiaohe },
            form("横屏", 844, 160) { $0.landscape = true },
            form("横屏大写", 667, 160) { $0.landscape = true; $0.shift = .locked },
            form("横屏双拼", 844, 160) { $0.landscape = true; $0.shuangpin = .xiaohe },
            form("分离", 951, 208) { $0.split = true },
            form("分离双拼", 669, 208) { $0.split = true; $0.shuangpin = .xiaohe },
            form("九宫格", 390, 216) { $0.nineKey = true },
            form("九宫格输入中", 390, 216) { $0.nineKey = true; $0.isComposing = true },
            form("横屏九宫格", 844, 160) { $0.nineKey = true; $0.landscape = true },
        ]
    }

    private func laidOut(_ form: Form, swipeUpSymbols: Bool) -> KeyboardView {
        var config = form.config
        config.swipeUpSymbols = swipeUpSymbols
        let keyboard = KeyboardView(frame: CGRect(origin: .zero, size: form.size))
        keyboard.apply(config)
        keyboard.layoutIfNeeded()
        return keyboard
    }

    private func keys(in keyboard: KeyboardView) -> [KeyView] {
        let keys = keyboard.subviews.compactMap { $0 as? KeyView }.filter { !$0.isHidden }
        keys.forEach { $0.layoutIfNeeded() }
        return keys
    }

    private func labels(of key: KeyView) -> [UILabel] {
        key.subviews.compactMap { $0 as? UILabel }.filter { !$0.isHidden && !$0.frame.isEmpty }.sorted { $0.frame.minY < $1.frame.minY }
    }

    private func isLetterOrNineKey(_ action: KeyAction) -> Bool {
        switch action {
        case .letter, .t9Key, .t9Separator: return true
        default: return false
        }
    }

    // MARK: - 设置

    func testOnByDefaultAndForSettingsSavedByEarlierVersions() throws {
        XCTAssertTrue(IMESettings().swipeUpSymbols)
        func decode(_ json: String) throws -> IMESettings { try JSONDecoder().decode(IMESettings.self, from: Data(json.utf8)) }
        XCTAssertTrue(try decode("{}").swipeUpSymbols, "旧版存的设置里没有这一项")
        XCTAssertTrue(try decode(#"{"swipeUpSymbols": "no"}"#).swipeUpSymbols)
        XCTAssertFalse(try decode(#"{"swipeUpSymbols": false}"#).swipeUpSymbols)
        var settings = IMESettings()
        settings.swipeUpSymbols = false
        XCTAssertEqual(try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(settings)), settings)
    }

    // MARK: - 键位

    /// 只去掉字母键和九宫格键的上划；键的作用、宽度、别的键（逗号键的句号、数字页、符号页）都不变
    func testOnlyLetterAndNineKeysLoseTheirSwipe() {
        var pages: [[KeySpec]] = []
        for page in [KeyboardPage.letters, .numbers, .symbols] {
            for (chinese, globe) in [(true, false), (true, true), (false, false)] {
                pages.append(KeyboardLayout.rows(for: page, chineseMode: chinese, showsGlobe: globe).flatMap { $0 })
                pages.append(KeyboardLayout.splitRows(for: page, chineseMode: chinese, showsGlobe: globe).flatMap { $0.left + $0.right })
            }
        }
        for page in [KeyboardPage.letters, .numbers] {
            for composing in [false, true] {
                pages.append(KeyboardGeometry.layoutNineKey(page: page, showsGlobe: false, isComposing: composing,
                                                            in: CGRect(x: 0, y: 0, width: 390, height: 216)).specs)
            }
        }
        var commas = 0
        for specs in pages {
            for spec in specs {
                let plain = spec.withoutSwipeUpSymbol
                XCTAssertEqual(plain.action, spec.action)
                XCTAssertEqual(plain.width, spec.width)
                if isLetterOrNineKey(spec.action) {
                    XCTAssertNil(plain.swipeUpAction, "\(spec.action)")
                } else {
                    XCTAssertEqual(plain, spec)
                    if spec.action == .symbol(","), spec.swipeUpAction == .symbol(".") { commas += 1 }
                }
            }
        }
        XCTAssertEqual(commas, 6, "全键盘和分离键盘的逗号键都还能上划句号")
    }

    // MARK: - 键帽

    /// 关掉以后：键的位置和主字符不变，字母键没有小字、旁白也不再说上划；别的键和打开时一模一样
    func testKeyCapsShowOnlyLetters() throws {
        for form in letterForms {
            let on = keys(in: laidOut(form, swipeUpSymbols: true)), off = keys(in: laidOut(form, swipeUpSymbols: false))
            XCTAssertEqual(on.map(\.frame), off.map(\.frame), form.name)
            XCTAssertEqual(on.map { $0.face?.title }, off.map { $0.face?.title }, form.name)
            var changed = 0
            for (before, after) in zip(on, off) where before.face != after.face {
                changed += 1
                let title = try XCTUnwrap(after.face?.title)
                XCTAssertNotNil(before.face?.subTitle, "\(form.name)「\(title)」原来就没有小字，不该变")
                XCTAssertNil(after.face?.subTitle, "\(form.name)「\(title)」")
                XCTAssertFalse(after.accessibilityHint?.contains("上划") ?? false, "\(form.name)「\(title)」")
                XCTAssertFalse(after.accessibilityLabel?.contains("数字") ?? false, "\(form.name)「\(title)」")
            }
            // 输入中的九宫格第一个键是「分词」，本来就没有小字
            XCTAssertEqual(changed, form.config.nineKey ? (form.config.isComposing ? 8 : 9) : 26, form.name)
            if !form.config.nineKey {
                let comma = try XCTUnwrap(off.first { $0.accessibilityLabel == (form.config.chineseMode ? "，" : ",") })
                XCTAssertEqual(comma.face?.subTitle, form.config.chineseMode ? "。" : ".", form.name)
            }
        }
    }

    /// 字母摆在键帽正中、和系统键盘一样大；双拼的字母用上划符号让出来的地方，不压着韵母
    func testLettersUseTheFreedSpace() throws {
        for form in letterForms where !form.config.nineKey {
            for key in keys(in: laidOut(form, swipeUpSymbols: false)) where key.face?.title?.count == 1 && key.face?.subTitle == nil {
                let title = try XCTUnwrap(key.face?.title), shown = labels(of: key)
                guard title.first?.isLetter == true, title.first?.isASCII == true else { continue }
                let letter = try XCTUnwrap(shown.first), context = "\(form.name)「\(title)」"
                XCTAssertEqual(letter.text, title, context)
                XCTAssertTrue(key.bounds.contains(letter.frame), context)
                XCTAssertGreaterThanOrEqual(letter.frame.height, letter.font.lineHeight, "\(context) 高度放不下")
                XCTAssertGreaterThanOrEqual(letter.frame.width, letter.intrinsicContentSize.width, "\(context) 宽度放不下")
                if form.config.shuangpin != nil {
                    XCTAssertEqual(shown.count, 2, context)
                    XCTAssertLessThanOrEqual(letter.frame.maxY, shown[1].frame.minY + 1, "\(context) 字母和韵母重叠")
                    XCTAssertEqual(letter.font.pointSize, form.config.landscape ? 17 : 22, context)
                } else {
                    XCTAssertEqual(shown.count, 1, context)
                    XCTAssertEqual(letter.center.y, key.bounds.midY, accuracy: 0.01, context)
                    let uppercase = form.config.shift != .off
                    XCTAssertEqual(letter.font.pointSize, form.config.landscape ? (uppercase ? 19 : 22) : (uppercase ? 22 : 25), context)
                }
            }
        }
    }

    /// 键盘开着时改了设置：换过去再换回来，和一开始就那样设的一样；空闲和输入中切换也不会把小字带回来
    func testChangingTheSettingInPlace() {
        for form in letterForms {
            let keyboard = laidOut(form, swipeUpSymbols: true)
            for swipeUpSymbols in [false, true, false] {
                var config = form.config
                config.swipeUpSymbols = swipeUpSymbols
                keyboard.apply(config)
                keyboard.layoutIfNeeded()
                let fresh = keys(in: laidOut(form, swipeUpSymbols: swipeUpSymbols)), current = keys(in: keyboard)
                XCTAssertEqual(current.map(\.face), fresh.map(\.face), form.name)
                XCTAssertEqual(current.map(\.accessibilityHint), fresh.map(\.accessibilityHint), form.name)
                XCTAssertEqual(current.map { labels(of: $0).map(\.frame) }, fresh.map { labels(of: $0).map(\.frame) }, form.name)
            }
            guard form.config.nineKey else { continue }
            for composing in [true, false] {
                var config = form.config
                config.swipeUpSymbols = false
                config.isComposing = composing
                keyboard.apply(config)
                XCTAssertTrue(keys(in: keyboard).allSatisfy { $0.face?.subTitle == nil }, "\(form.name) 输入中=\(composing)")
            }
        }
    }

    // MARK: - 触摸

    /// 每个字母键和九宫格键上划，还没滑出这个键时，打出来的都是它自己；逗号键上划仍是句号
    func testSwipingUpTypesTheKeyItself() throws {
        let digits: [String: Character] = ["ABC": "2", "DEF": "3", "GHI": "4", "JKL": "5", "MNO": "6", "PQRS": "7", "TUV": "8", "WXYZ": "9"]
        for form in letterForms {
            let keyboard = laidOut(form, swipeUpSymbols: false)
            let root = UIView(frame: CGRect(x: 0, y: 0, width: form.size.width, height: form.size.height + 60))
            let preview = KeyPreviewView()
            keyboard.frame.origin.y = 60
            root.addSubview(keyboard)
            root.addSubview(preview)
            keyboard.preview = preview
            let host = Host()
            keyboard.delegate = host
            for key in keys(in: keyboard) {
                guard let title = key.face?.title, let label = key.accessibilityLabel else { continue }
                let isLetter = title.count == 1 && title.first?.isLetter == true && title.first?.isASCII == true
                let isComma = label == "，" || label == ","
                guard isLetter || isComma || digits[title] != nil || label == "常用符号" || label == "分词" else { continue }
                host.actions = []
                let start = CGPoint(x: key.frame.midX, y: key.frame.midY)
                // 上划 20 点：打开时已经算上划（键高 43 时是 16 点），又还没有滑出这个键的触摸范围
                keyboard.dispatchTouchBegin(id: 1, at: start)
                keyboard.dispatchTouchMove(id: 1, to: CGPoint(x: start.x, y: start.y - 9))
                keyboard.dispatchTouchMove(id: 1, to: CGPoint(x: start.x, y: max(key.frame.minY - 1, start.y - 20)))
                let bubble = preview.isHidden ? nil : preview.subviews.compactMap { ($0 as? UILabel)?.text }.first
                XCTAssertEqual(bubble, isLetter ? title : isComma ? key.face?.subTitle : nil, "\(form.name)「\(title)」上划时的气泡")
                keyboard.dispatchTouchEnd(id: 1)
                XCTAssertEqual(host.actions.count, 1, "\(form.name)「\(title)」")
                switch host.actions.first {
                case .letter(let c)?: XCTAssertEqual(String(c), title.lowercased(), form.name)
                // 抬手处靠近键边时，键盘把可能想按的邻键一起报上去，那时只带数字、不带字母
                case .t9Key(let digit, _)?: XCTAssertEqual(digit, digits[title], form.name)
                case .t9Separator?: XCTAssertTrue(label == "常用符号" || label == "分词", form.name)
                case .symbol(".")?: XCTAssertTrue(isComma, "\(form.name)「\(title)」")
                default: XCTFail("\(form.name)「\(title)」上划打出了 \(String(describing: host.actions.first))")
                }
            }
        }
    }

    /// 按在字母键上沿，指腹往上滚一点仍是这个键（打开上划时也是这样）
    func testRollingUpKeepsTheKey() throws {
        for form in letterForms where !form.config.nineKey {
            let bounds = CGRect(origin: .zero, size: form.size)
            for swipeUpSymbols in [true, false] {
                let host = Host()
                let keyboard = laidOut(form, swipeUpSymbols: swipeUpSymbols)
                keyboard.delegate = host
                for key in keys(in: keyboard) {
                    guard let title = key.face?.title, title.count == 1, let c = title.lowercased().first, c.isLetter, c.isASCII else { continue }
                    for up in [CGFloat(5), 8, 13] {
                        host.actions = []
                        let start = CGPoint(x: key.frame.midX, y: max(bounds.minY, key.frame.minY))
                        keyboard.dispatchTouchBegin(id: 1, at: start)
                        keyboard.dispatchTouchMove(id: 1, to: CGPoint(x: start.x + 1, y: start.y - up))
                        keyboard.dispatchTouchEnd(id: 1)
                        XCTAssertEqual(host.actions, [.letter(c)], "\(form.name)「\(title)」上滚 \(up) 点，上划\(swipeUpSymbols ? "开" : "关")")
                    }
                }
            }
        }
    }

    /// 关掉上划以后在字母键之间滑，滑到哪个就打哪个，和系统键盘一样：横滑时略微偏上也算横滑，滑过键缝来回抖也跟着手指走
    func testSlidingFollowsTheFinger() throws {
        let host = Host()
        let keyboard = laidOut(letterForms[0], swipeUpSymbols: false)
        keyboard.delegate = host
        func center(_ label: String) throws -> CGPoint {
            let key = try XCTUnwrap(keys(in: keyboard).first { $0.accessibilityLabel == label })
            return CGPoint(x: key.frame.midX, y: key.frame.midY)
        }
        func slide(_ path: [CGPoint]) -> [KeyAction] {
            host.actions = []
            keyboard.dispatchTouchBegin(id: 1, at: path[0])
            path.dropFirst().forEach { keyboard.dispatchTouchMove(id: 1, to: $0) }
            keyboard.dispatchTouchEnd(id: 1)
            return host.actions
        }
        for (from, to, rise) in [("s", "w", 0), ("a", "q", 0), ("x", "d", 0), ("w", "s", 0), ("f", "g", 0), ("g", "f", 0),
                                 ("f", "g", 3), ("g", "f", 5)] as [(String, String, CGFloat)] {
            let start = try center(from), end = try center(to)
            let path = (0...6).map { step -> CGPoint in
                let t = CGFloat(step) / 6
                return CGPoint(x: start.x + (end.x - start.x) * t, y: start.y + (end.y - rise - start.y) * t)
            }
            XCTAssertEqual(slide(path), [.letter(Character(to))], "从 \(from) 滑到 \(to)，偏上 \(rise) 点")
        }
        // 正上方是 d 的 x：滑进 d 又退回一点再往上；正下方是 x 的 d：滑进 x 又回到 d
        let x = try center("x"), d = try center("d")
        XCTAssertEqual(slide([0, -10, -20, -28, -26, -30, -36, -41].map { CGPoint(x: x.x, y: x.y + $0) }), [.letter("d")])
        XCTAssertEqual(slide([0, 14, 28, 34, 24, 15].map { CGPoint(x: d.x, y: d.y + $0) }), [.letter("d")])
    }
}
