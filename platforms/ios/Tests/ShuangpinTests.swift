import XCTest

/// 双拼：设置怎么存、怎么交给引擎，快捷面板的切换，键帽上的标注，真引擎里打字、退格、改写
final class ShuangpinTests: XCTestCase {
    private var xiaohe: IMESettings {
        var settings = IMESettings()
        settings.inputMode = .shuangpin
        return settings
    }

    // MARK: - 设置

    func testDefaultsToFullPinyinAndRoundTrips() throws {
        XCTAssertEqual(IMESettings().inputMode, .full)
        XCTAssertNil(IMESettings().pinyinScheme)

        let url = FileManager.default.temporaryDirectory.appendingPathComponent("shuangpin-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: url) }
        try xiaohe.save(to: url)
        XCTAssertEqual(IMESettings.load(from: url), xiaohe)

        // 旧版本的设置文件没有这两项；不认识的方案只让这一项回到默认
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        object["shuangpinScheme"] = "unknown"
        try JSONSerialization.data(withJSONObject: object).write(to: url)
        XCTAssertEqual(IMESettings.load(from: url).pinyinScheme, .xiaohe)
        object["shuangpin"] = nil
        object["shuangpinScheme"] = nil
        try JSONSerialization.data(withJSONObject: object).write(to: url)
        XCTAssertEqual(IMESettings.load(from: url), IMESettings())
    }

    /// 键位提示默认显示，旧版存的设置里没有这一项也一样；关掉以后存得住，双拼还是双拼
    func testHintsAreOnByDefaultAndCanBeTurnedOff() throws {
        XCTAssertTrue(IMESettings().shuangpinHints)
        func decode(_ json: String) throws -> IMESettings { try JSONDecoder().decode(IMESettings.self, from: Data(json.utf8)) }
        XCTAssertTrue(try decode(#"{"shuangpin": true}"#).shuangpinHints)
        XCTAssertTrue(try decode(#"{"shuangpinHints": 0.5}"#).shuangpinHints)
        XCTAssertFalse(try decode(#"{"shuangpinHints": false}"#).shuangpinHints)
        var settings = xiaohe
        settings.shuangpinHints = false
        XCTAssertEqual(try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(settings)), settings)
        XCTAssertEqual(settings.activeShuangpinScheme, .xiaohe)
    }

    /// 双拼只管 26 键：去九宫格再回来，还是双拼
    func testNineKeyLeavesTheSchemeAlone() {
        var settings = xiaohe
        settings.inputMode = .nineKey
        XCTAssertEqual(settings.keyboardLayout, .nineKey)
        XCTAssertNil(settings.activeShuangpinScheme)
        XCTAssertEqual(settings.pinyinScheme, .xiaohe)
        settings.keyboardLayout = .qwerty
        XCTAssertEqual(settings.inputMode, .shuangpin)
        XCTAssertEqual(settings.activeShuangpinScheme, .xiaohe)

        settings.pinyinScheme = nil
        XCTAssertEqual(settings.inputMode, .full)
    }

    /// 设置里能选的方案就是引擎有的方案，名字也一样
    func testSchemesMatchTheEngine() {
        XCTAssertEqual(ShuangpinKeymap.all.map(\.id), IMESettings.ShuangpinScheme.allCases.map(\.rawValue))
        XCTAssertEqual(ShuangpinKeymap.all.map(\.name), IMESettings.ShuangpinScheme.allCases.map(\.title))
    }

    // MARK: - 真引擎

    private func makeController(_ settings: IMESettings) throws -> InputController {
        let engine = try RustEngineTests.makeEngine()
        let controller = InputController(makeEngine: { engine })
        controller.apply(settings)
        controller.beginField(FieldTraits())
        return controller
    }

    private func syllables(_ controller: InputController) -> [String] {
        CompositionModel(view: controller.view).syllables.map(\.code)
    }

    func testTypingShowsFullPinyinAndBackspaceDeletesOneKey() throws {
        let controller = try makeController(xiaohe)
        "nihc".forEach { controller.typeLetter($0) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "你好")
        XCTAssertEqual(syllables(controller), ["ni", "hao"])

        controller.backspace()
        XCTAssertEqual(syllables(controller), ["ni", "h"])
        XCTAssertEqual(controller.pager.candidates.first?.text, "你好", "只敲了声母也给候选")
        controller.typeLetter("c")
        controller.space()
        XCTAssertFalse(controller.isComposing)
    }

    func testTappingASyllableAndTypingRewritesItInPlace() throws {
        let controller = try makeController(xiaohe)
        "womfqubwjk".forEach { controller.typeLetter($0) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "我们去北京")
        XCTAssertEqual(syllables(controller), ["wo", "men", "qu", "bei", "jing"])

        controller.tapSyllable(at: 3)
        "nj".forEach { controller.typeLetter($0) }
        XCTAssertEqual(syllables(controller), ["wo", "men", "qu", "nan", "jing"])
        XCTAssertEqual(controller.pager.candidates.first?.text, "我们去南京")
        XCTAssertEqual(CompositionModel(view: controller.view).syllables.map(\.isActive), [false, false, false, true, false])
    }

    func testSwitchingTheSchemeDropsWhatWasBeingTyped() throws {
        let controller = try makeController(xiaohe)
        "nihc".forEach { controller.typeLetter($0) }
        let snapshot = try XCTUnwrap(controller.compositionSnapshot())

        controller.apply(IMESettings())
        XCTAssertFalse(controller.isComposing)
        XCTAssertEqual(controller.view, .idle)
        "nihao".forEach { controller.typeLetter($0) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "你好")

        // 双拼时存下的按键，全拼不收；换回双拼照样能接着打
        controller.beginField(FieldTraits(), restoring: snapshot)
        XCTAssertFalse(controller.isComposing)
        controller.apply(xiaohe)
        controller.beginField(FieldTraits(), restoring: snapshot)
        XCTAssertEqual(syllables(controller), ["ni", "hao"])
    }

    func testNineKeyIgnoresTheScheme() throws {
        var settings = xiaohe
        settings.inputMode = .nineKey
        let controller = try makeController(settings)
        "64426".forEach { controller.typeT9Key($0) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "你好")
    }

    // MARK: - 快捷设置

    func testQuickPanelSwitchesInputMode() throws {
        final class Spy: QuickSettingsPanelDelegate {
            var selected: [IMESettings.PinyinInputMode] = []
            var toggled: [QuickSettingsToggle] = []
            func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectAIMode mode: IMESettings.AIMode) {}
            func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectInputMode mode: IMESettings.PinyinInputMode) {
                selected.append(mode)
            }
            func quickSettingsPanel(_ panel: QuickSettingsPanelView, didToggle item: QuickSettingsToggle) { toggled.append(item) }
            func quickSettingsPanelDidTapOpenApp(_ panel: QuickSettingsPanelView) {}
            func quickSettingsPanelDidTouchDownLink(_ panel: QuickSettingsPanelView) {}
        }
        let spy = Spy()
        for width in [375, 390, 402, 440, 844, 951] as [CGFloat] {
            let panel = QuickSettingsPanelView(frame: CGRect(x: 0, y: 0, width: width, height: width > 800 ? 160 : 216))
            panel.delegate = spy
            var state = QuickSettingsPanelView.State()
            state.landscape = width == 844
            state.isUnfolded = width == 951
            for mode in IMESettings.PinyinInputMode.allCases {
                spy.selected = []
                spy.toggled = []
                state.settings.inputMode = mode
                panel.apply(state)
                panel.layoutIfNeeded()

                let group = try XCTUnwrap(panel.subviews.first {
                    $0.subviews.first?.accessibilityIdentifier?.hasPrefix("quickSettings-inputMode-") == true
                })
                group.layoutIfNeeded()
                let buttons = group.subviews.compactMap { $0 as? UIControl }
                XCTAssertEqual(buttons.map(\.accessibilityLabel), ["全拼", "双拼", "九宫格"])
                XCTAssertEqual(buttons.map { $0.accessibilityTraits.contains(.selected) },
                               IMESettings.PinyinInputMode.allCases.map { $0 == mode })
                for button in buttons {
                    button.layoutIfNeeded()
                    let label = try XCTUnwrap(button.subviews.compactMap { $0 as? UILabel }.first)
                    XCTAssertGreaterThanOrEqual(label.frame.width, label.intrinsicContentSize.width, "\(width) 点宽放不下「\(label.text ?? "")」")
                    button.sendActions(for: .touchUpInside)
                }
                XCTAssertEqual(spy.selected, IMESettings.PinyinInputMode.allCases)

                // 拼写纠错认的是全拼字母，双拼和九宫格下不能点
                let typo = try XCTUnwrap(panel.subviews.first { $0.accessibilityLabel == "拼写纠错" } as? UIControl)
                XCTAssertEqual(typo.isEnabled, mode == .full)
                XCTAssertEqual(typo.accessibilityValue, mode == .full ? "已开启" : "仅全拼")
            }
        }
    }

    // MARK: - 键帽

    private func letterKeys(in keyboard: KeyboardView) -> [KeyView] {
        keyboard.subviews.compactMap { $0 as? KeyView }
            .filter { !$0.isHidden && $0.face?.title?.count == 1 && $0.face?.title?.first?.isASCII == true && $0.face?.title?.first?.isLetter == true }
    }

    /// 缩到最小字号时有多宽。字号小了字距会变宽，不能拿原来的宽度乘比例
    private func narrowestWidth(of label: UILabel) -> CGFloat {
        let text = NSMutableAttributedString(attributedString: label.attributedText ?? NSAttributedString())
        text.enumerateAttribute(.font, in: NSRange(location: 0, length: text.length)) { font, range, _ in
            guard let font = font as? UIFont else { return }
            text.addAttribute(.font, value: font.withSize(font.pointSize * label.minimumScaleFactor), range: range)
        }
        return text.size().width
    }

    /// 26 个字母键都标上，每种宽度的手机上都放得下；字母、上划符号、韵母互不重叠
    func testKeyCapsShowInitialsAndFinals() throws {
        for (size, landscape, split) in [(CGSize(width: 320, height: 216), false, false),
                                         (CGSize(width: 375, height: 216), false, false), (CGSize(width: 390, height: 216), false, false),
                                         (CGSize(width: 440, height: 224), false, false), (CGSize(width: 667, height: 160), true, false),
                                         (CGSize(width: 844, height: 160), true, false), (CGSize(width: 669, height: 208), false, true)] {
            let keyboard = KeyboardView(frame: CGRect(origin: .zero, size: size))
            var config = KeyboardView.Config()
            config.landscape = landscape
            config.split = split
            config.shuangpin = .xiaohe
            keyboard.apply(config)
            keyboard.layoutIfNeeded()

            let keys = letterKeys(in: keyboard)
            XCTAssertEqual(Set(keys.compactMap { $0.face?.title }).count, 26)
            for key in keys {
                key.layoutIfNeeded()
                let title = try XCTUnwrap(key.face?.title)
                let marks = try XCTUnwrap(key.face?.shuangpin, "\(title) 没有标注")
                let text = ([marks.initial].compactMap { $0 } + marks.finals).joined(separator: " ")
                let labels = key.subviews.compactMap { $0 as? UILabel }.filter { !$0.isHidden }.sorted { $0.frame.minY < $1.frame.minY }
                XCTAssertEqual(labels.count, 3)
                XCTAssertEqual(labels[1].text, title)
                XCTAssertEqual(labels[2].text, text)
                XCTAssertLessThanOrEqual(narrowestWidth(of: labels[2]), labels[2].frame.width, "\(size.width) 点宽的键盘放不下「\(text)」")
                XCTAssertTrue(key.bounds.contains(labels[2].frame) && key.bounds.contains(labels[0].frame))
            }
            XCTAssertEqual(keys.first { $0.face?.title == "v" }?.accessibilityHint, "声母 zh，韵母 ui、ü，上划输入 、")

            // 换回全拼（或切到英文）后不留痕迹
            config.shuangpin = nil
            keyboard.apply(config)
            keyboard.layoutIfNeeded()
            for key in letterKeys(in: keyboard) {
                XCTAssertNil(key.face?.shuangpin)
                XCTAssertEqual(key.subviews.compactMap { $0 as? UILabel }.filter { !$0.isHidden }.count, 2)
            }
        }
    }
}
