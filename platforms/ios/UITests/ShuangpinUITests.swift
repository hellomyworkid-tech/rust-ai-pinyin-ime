import XCTest

/// 双拼从设置到打字走一遍。前提和 KeyboardSmokeTests 一样：模拟器里 AI 拼音是当前键盘（scripts/enable-keyboard.sh）。
/// 截图写到 TEST_RUNNER_SCREENSHOT_DIR。
final class ShuangpinUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        super.setUp()
        continueAfterFailure = false
        XCUIDevice.shared.appearance = .light
        XCUIDevice.shared.orientation = .portrait
        app = XCUIApplication()
    }

    override func tearDown() {
        XCUIDevice.shared.appearance = .light
        XCUIDevice.shared.orientation = .portrait
        super.tearDown()
    }

    private func shot(_ name: String) {
        guard let dir = ProcessInfo.processInfo.environment["SCREENSHOT_DIR"], !dir.isEmpty else { return }
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
    }

    private func type(_ keys: String) {
        for key in keys { app.keys[String(key)].firstMatch.tap() }
    }

    private func expect(_ field: XCUIElement, toBe text: String, file: StaticString = #filePath, line: UInt = #line) {
        let done = expectation(for: NSPredicate { _, _ in (field.value as? String) == text }, evaluatedWith: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [done], timeout: 3), .completed,
                       "输入框内容是「\(field.value ?? "")」，应为「\(text)」", file: file, line: line)
    }

    private func focus(_ field: XCUIElement) {
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        XCTAssertTrue(app.keys["q"].firstMatch.waitForExistence(timeout: 10), "AI 拼音键盘没有出现。先运行 scripts/enable-keyboard.sh")
        Thread.sleep(forTimeInterval: 0.5)
    }

    private var hostField: XCUIElement {
        app.textViews["hostTextField"].exists ? app.textViews["hostTextField"] : app.textFields["hostTextField"]
    }

    /// 在键盘的快捷设置里选「全拼」「双拼」或「九宫格」，回到键盘
    private func chooseInputMode(_ title: String, file: StaticString = #filePath, line: UInt = #line) {
        app.buttons["快捷设置"].firstMatch.tap()
        let option = app.buttons[title].firstMatch
        XCTAssertTrue(option.waitForExistence(timeout: 3), file: file, line: line)
        // 面板刚打开时有 0.4 秒不收点按，免得连点误触
        Thread.sleep(forTimeInterval: 0.6)
        option.tap()
        XCTAssertTrue(option.isSelected, "没有切换到\(title)", file: file, line: line)
        shot("shuangpin-panel-\(title)")
        app.buttons["关闭设置"].firstMatch.tap()
        XCTAssertTrue(app.keys["q"].firstMatch.waitForExistence(timeout: 3), file: file, line: line)
    }

    /// 键盘快捷设置里切到双拼：打字、退格、点音节改写、中英切换、横屏，再切回全拼
    func testSwitchInQuickSettingsAndType() {
        app.launchArguments = ["-hostTest"]
        app.launchEnvironment["HOST_TEST_AI_MODE"] = "off"
        app.launch()
        let field = hostField
        focus(field)
        chooseInputMode("双拼")
        shot("shuangpin-idle")

        type("nihc")
        let hello = app.buttons["你好"].firstMatch
        XCTAssertTrue(hello.waitForExistence(timeout: 3))
        XCTAssertTrue(app.buttons["音节 hao"].firstMatch.exists, "音节栏显示换成的全拼")
        app.keys["删除"].firstMatch.tap()
        XCTAssertTrue(app.buttons["音节 h"].firstMatch.waitForExistence(timeout: 2), "退格删一个键，剩下声母")
        type("c")
        hello.tap()
        expect(field, toBe: "你好")

        type("womfqubwjk")
        let bei = app.buttons["音节 bei"].firstMatch
        XCTAssertTrue(bei.waitForExistence(timeout: 3))
        shot("shuangpin-composing")
        bei.tap()
        type("nj")
        XCTAssertTrue(app.buttons["音节 nan"].firstMatch.waitForExistence(timeout: 3))
        XCTAssertFalse(bei.exists)
        shot("shuangpin-rewritten")
        app.keys["空格"].firstMatch.tap()
        expect(field, toBe: "你好我们去南京")

        app.keys["中文，点按切换到英文"].firstMatch.tap()
        XCTAssertTrue(app.keys["英文，点按切换到中文"].firstMatch.waitForExistence(timeout: 2))
        shot("shuangpin-english")
        type("ok")
        expect(field, toBe: "你好我们去南京ok")
        app.keys["英文，点按切换到中文"].firstMatch.tap()

        XCUIDevice.shared.appearance = .dark
        Thread.sleep(forTimeInterval: 1)
        shot("shuangpin-dark")
        XCUIDevice.shared.appearance = .light

        XCUIDevice.shared.orientation = .landscapeLeft
        Thread.sleep(forTimeInterval: 1.5)
        type("vsgo")
        XCTAssertTrue(app.buttons["中国"].firstMatch.waitForExistence(timeout: 3), "横屏时照样按双拼输入")
        shot("shuangpin-landscape")
        app.buttons["中国"].firstMatch.tap()
        expect(field, toBe: "你好我们去南京ok中国")
        XCUIDevice.shared.orientation = .portrait
        Thread.sleep(forTimeInterval: 1.5)

        chooseInputMode("全拼")
        type("nihao")
        XCTAssertTrue(hello.waitForExistence(timeout: 3))
        hello.tap()
        expect(field, toBe: "你好我们去南京ok中国你好")
    }

    /// 双拼打的字，本地模型照样按上文选：「我对天发誓这是我的」后面敲 uiyj（shi yan），规则给「实验」，模型选「誓言」。
    /// 需要 TEST_RUNNER_HOST_TEST_MODEL，和 KeyboardSmokeTests.testLocalModelPicksByContext 一样；没有就跳过
    func testLocalModelPicksByContext() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let modelPath = environment["HOST_TEST_MODEL"], !modelPath.isEmpty else {
            throw XCTSkip("没有设置 HOST_TEST_MODEL")
        }
        app.launchArguments = ["-hostTest"]
        app.launchEnvironment["HOST_TEST_TEXT"] = "我对天发誓这是我的"
        app.launchEnvironment["HOST_TEST_MODEL"] = modelPath
        app.launchEnvironment["HOST_TEST_MODEL_ID"] = environment["HOST_TEST_MODEL_ID"] ?? "qwen2.5-0.5b-2026.12.26"
        app.launch()
        let field = hostField
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        // 点在靠右的空白处，光标落在已有文字的末尾
        field.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
        XCTAssertTrue(app.keys["q"].firstMatch.waitForExistence(timeout: 10), "AI 拼音键盘没有出现。先运行 scripts/enable-keyboard.sh")
        let loaded = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "AI 选词 · 本地模型")).firstMatch
        XCTAssertTrue(loaded.waitForExistence(timeout: 20), "本地模型没有加载")
        chooseInputMode("双拼")

        type("uiyj")
        let picked = app.buttons["誓言，AI 推荐"].firstMatch
        XCTAssertTrue(picked.waitForExistence(timeout: 5), "模型没有把「誓言」提到首位")
        shot("shuangpin-local-model")
        picked.tap()
        expect(field, toBe: "我对天发誓这是我的誓言")
    }

    /// App 的「输入设置」里选小鹤双拼，首页的试打框里键盘就按双拼打；选九宫格时这一项不能选。
    /// 「双拼键位提示」只在用双拼时出现，关掉以后照样按双拼打
    func testChooseSchemeInTheApp() {
        app.launchArguments = ["-simulateDownloads"]
        app.launch()
        app.tabBars.buttons["输入设置"].tap()
        let picker = app.buttons["picker-pinyinScheme"].firstMatch
        XCTAssertTrue(picker.waitForExistence(timeout: 5))
        let hints = app.switches["toggle-shuangpinHints"].firstMatch
        choose("全拼", in: picker)
        XCTAssertFalse(hints.exists)
        shot("shuangpin-app-settings-full")
        choose("小鹤双拼", in: picker)
        XCTAssertTrue(hints.waitForExistence(timeout: 3))
        shot("shuangpin-app-settings")

        app.buttons["九宫格（T9 拼音）"].firstMatch.tap()
        XCTAssertFalse(picker.isEnabled)
        XCTAssertTrue(hints.waitForNonExistence(timeout: 3))
        shot("shuangpin-app-settings-nine-key")
        app.buttons["全键盘（26 键）"].firstMatch.tap()
        XCTAssertTrue(picker.isEnabled)
        XCTAssertTrue(hints.waitForExistence(timeout: 3))
        setHints(hints, on: false)
        shot("shuangpin-app-settings-no-hints")

        app.tabBars.buttons["首页"].tap()
        let field = app.textViews["tryTextField"]
        var tries = 0
        while !field.isHittable, tries < 5 {
            app.swipeUp()
            tries += 1
        }
        focus(field)
        shot("shuangpin-no-hints")
        type("nihc")
        let hello = app.buttons["你好"].firstMatch
        XCTAssertTrue(hello.waitForExistence(timeout: 5))
        hello.tap()
        expect(field, toBe: "你好")

        // 键盘挡着底部的标签，重新打开 App 再改；顺便看设置存下来了
        app.terminate()
        app.launch()
        app.tabBars.buttons["输入设置"].tap()
        XCTAssertTrue(picker.waitForExistence(timeout: 5))
        XCTAssertTrue(shows("小鹤双拼", picker))
        XCTAssertEqual(hints.value as? String, "0")
        setHints(hints, on: true)
        choose("全拼", in: picker)
    }

    private func setHints(_ toggle: XCUIElement, on: Bool, file: StaticString = #filePath, line: UInt = #line) {
        if (toggle.value as? String == "1") != on {
            toggle.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
        }
        XCTAssertEqual(toggle.value as? String, on ? "1" : "0", file: file, line: line)
    }

    private func choose(_ title: String, in picker: XCUIElement, file: StaticString = #filePath, line: UInt = #line) {
        picker.tap()
        let option = app.buttons[title].firstMatch
        XCTAssertTrue(option.waitForExistence(timeout: 5), "菜单里没有「\(title)」", file: file, line: line)
        option.tap()
        XCTAssertTrue(picker.waitForExistence(timeout: 5))
        XCTAssertTrue(shows(title, picker), "没有选中「\(title)」", file: file, line: line)
    }

    private func shows(_ title: String, _ picker: XCUIElement) -> Bool {
        "\(picker.label) \(picker.value as? String ?? "")".contains(title)
    }
}
