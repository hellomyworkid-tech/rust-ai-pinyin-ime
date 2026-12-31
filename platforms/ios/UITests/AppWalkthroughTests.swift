import XCTest

/// 宿主 App 自己的界面：逐屏走一遍并截图，下载走调试用的假通道（启动参数 -simulateDownloads，不联网）。
/// 截图写到 SCREENSHOT_DIR（xcodebuild 用 TEST_RUNNER_SCREENSHOT_DIR 传入）下的 app/ 目录。
final class AppWalkthroughTests: XCTestCase {
    private var app: XCUIApplication!
    private let qwen25 = "qwen2.5-0.5b-2026.12.26"

    override func setUp() {
        super.setUp()
        continueAfterFailure = false
        XCUIDevice.shared.appearance = .light
        XCUIDevice.shared.orientation = .portrait
    }

    private func launch(_ environment: [String: String] = [:]) {
        app = XCUIApplication()
        app.launchArguments = ["-simulateDownloads"]
        app.launchEnvironment = environment
        app.launch()
    }

    /// 借键盘测试的启动参数把设置写成已知状态（不带参数就是默认设置），再退出
    private func resetSettings(_ environment: [String: String] = [:]) {
        app = XCUIApplication()
        app.launchArguments = ["-hostTest"]
        app.launchEnvironment = environment
        app.launch()
        app.terminate()
    }

    private func shot(_ name: String) {
        let shot = XCUIScreen.main.screenshot()
        let attachment = XCTAttachment(screenshot: shot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        if let dir = ProcessInfo.processInfo.environment["SCREENSHOT_DIR"], !dir.isEmpty {
            let folder = URL(fileURLWithPath: dir).appendingPathComponent("app")
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            try? shot.pngRepresentation.write(to: folder.appendingPathComponent("\(name).png"))
        }
    }

    private func tab(_ name: String) {
        let button = app.tabBars.buttons[name]
        XCTAssertTrue(button.waitForExistence(timeout: 5), "找不到标签 \(name)")
        button.tap()
    }

    private func element(_ id: String) -> XCUIElement {
        app.descendants(matching: .any)[id].firstMatch
    }

    private func button(_ id: String) -> XCUIElement { app.buttons[id].firstMatch }

    private func scrollTo(_ element: XCUIElement) {
        var tries = 0
        while !element.isHittable && tries < 8 {
            app.swipeUp()
            tries += 1
        }
    }

    /// 点开关右端的滑块（点中心是点在文字上，不一定翻转）
    private func flip(_ toggle: XCUIElement) {
        toggle.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
    }

    private func tapMode(_ mode: String) {
        let row = button("mode-\(mode)")
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.tap()
    }

    /// 把两个模型清回「未下载」，让每条测试从同样的状态开始
    private func cleanModels() {
        for id in [qwen25, "qwen3-0.6b-q4km"] {
            for action in ["delete", "cancel"] {
                let b = button("\(action)-\(id)")
                if b.exists, b.isHittable {
                    b.tap()
                    if action == "delete" {
                        let confirm = app.buttons["删除"].firstMatch
                        if confirm.waitForExistence(timeout: 2) { confirm.tap() }
                    }
                }
            }
        }
    }

    // MARK: - 测试

    func testWalkThroughEveryScreen() {
        launch()
        // 首页
        XCTAssertTrue(element("keyboardStatus").waitForExistence(timeout: 5))
        shot("01-home")
        app.swipeUp()
        shot("01-home-scrolled")

        // AI 选词：三种方式
        tab("AI 选词")
        tapMode("off")
        shot("02-ai-off")
        tapMode("apple")
        XCTAssertTrue(element("appleStatus").waitForExistence(timeout: 5))
        shot("03-ai-apple")
        tapMode("local")
        XCTAssertTrue(button("mode-local").isSelected)
        shot("04-ai-local")

        // 语音输入
        tab("语音输入")
        XCTAssertTrue(button("voiceASRMode-apple").waitForExistence(timeout: 5))
        XCTAssertTrue(button("voiceASRMode-senseVoice").exists)
        shot("05-voice-apple")
        button("voiceASRMode-senseVoice").tap()
        XCTAssertTrue(button("voiceASRMode-senseVoice").isSelected)
        shot("05-voice-sensevoice")
        button("voiceASRMode-apple").tap()

        // 输入设置（键盘布局置顶 + 模糊音二级页）
        tab("输入设置")
        let fuzzyLink = app.buttons["nav-fuzzyPinyin"].firstMatch
        scrollTo(fuzzyLink)
        XCTAssertTrue(fuzzyLink.waitForExistence(timeout: 5))
        shot("06-input-settings")
        fuzzyLink.tap()
        let zh = app.switches["toggle-z / zh"].firstMatch
        XCTAssertTrue(zh.waitForExistence(timeout: 5))
        flip(zh)
        let inIng = app.switches["toggle-in / ing"].firstMatch
        scrollTo(inIng)
        flip(inIng)
        shot("06-fuzzy-pinyin")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let haptics = app.switches["toggle-haptics"].firstMatch
        scrollTo(haptics)
        if haptics.waitForExistence(timeout: 2) { flip(haptics) }
        shot("06-input-settings-bottom")

        // 关于
        tab("关于")
        shot("07-about")
        app.swipeUp()
        shot("07-about-bottom")
        // 协议文本跟着安装包走，新加的两份打得开
        for (title, line) in [("Rust 标准库与依赖库（MIT）", "serde_json"), ("SenseVoice 离线语音与 Ooura FFT（MIT / FunASR v1.1）", "Takuya OOURA")] {
            let row = app.buttons[title].firstMatch
            scrollTo(row)
            row.tap()
            XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", line)).firstMatch.waitForExistence(timeout: 5), title)
            shot("07-license-\(line)")
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
    }

    /// 选了 Apple 端侧模型、它却用不上：首页要写明，不能只有一行不起眼的字
    func testHomePointsOutUnavailableAppleModel() {
        for (status, expected) in [("deviceNotEligible", "不可用"), ("appleIntelligenceNotEnabled", "不可用"),
                                   ("modelNotReady", "准备中"), ("available", "（可用）")] {
            launch(["SIM_APPLE_MODEL": status])
            tab("AI 选词")
            tapMode("apple")
            shot("08-ai-apple-\(status)")
            tab("首页")
            let row = element("homeAIRouteStatus")
            scrollTo(row)
            XCTAssertTrue(row.label.contains(expected), row.label)
            shot("08-home-apple-\(status)")
        }
    }

    func testDownloadPauseResumeFinishDelete() {
        launch(["SIM_DOWNLOAD_SECONDS": "5"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = qwen25
        scrollTo(button("download-\(id)"))
        button("download-\(id)").tap()
        XCTAssertTrue(button("pause-\(id)").waitForExistence(timeout: 5))
        shot("10-downloading")
        button("pause-\(id)").tap()
        XCTAssertTrue(button("resume-\(id)").waitForExistence(timeout: 5))
        shot("11-paused")
        button("resume-\(id)").tap()
        XCTAssertTrue(button("delete-\(id)").waitForExistence(timeout: 20), "下载没有完成")
        shot("12-downloaded")
        button("delete-\(id)").tap()
        app.buttons["删除"].firstMatch.tap()
        XCTAssertTrue(button("download-\(id)").waitForExistence(timeout: 5))
    }

    /// 以前下载过旧版的用户：旧版一直能用，更新可做可不做，下完换成新版
    func testUpdateKeepsTheEarlierModelUntilDone() {
        launch(["SIM_DOWNLOAD_SECONDS": "5"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        app.terminate()

        launch(["SIM_DOWNLOAD_SECONDS": "5", "SIM_EARLIER_MODEL": "1"])
        tab("AI 选词")
        let update = button("download-\(qwen25)")
        scrollTo(update)
        XCTAssertEqual(update.label, "更新")
        XCTAssertTrue(button("delete-\(qwen25)").exists)
        let use = button("use-\(qwen25)")
        XCTAssertTrue(use.exists, "旧版应当能用")
        if !use.isSelected { use.tap() }
        XCTAssertTrue(use.isSelected)
        Thread.sleep(forTimeInterval: 1) // 等勾选的动画结束
        shot("18-update-available")
        tab("首页")
        // 词库还没下载时上面多几行，这一行在屏幕外，List 还没有生成它
        scrollTo(app.staticTexts["当前：本地模型（已就绪，有新版）"])
        XCTAssertTrue(app.staticTexts["当前：本地模型（已就绪，有新版）"].exists)
        scrollTo(button("homeOpenAITabButton"))
        XCTAssertEqual(button("homeOpenAITabButton").label, "前往「AI 选词」更新本地模型")
        shot("19-update-home")
        tab("AI 选词")
        scrollTo(update)
        update.tap()
        XCTAssertTrue(button("pause-\(qwen25)").waitForExistence(timeout: 5))
        XCTAssertEqual(use.label, "使用中", "更新期间旧版照常使用")
        shot("20-updating")
        XCTAssertTrue(app.staticTexts["已下载"].waitForExistence(timeout: 20), "更新没有完成")
        XCTAssertEqual(use.label, "使用中")
        shot("21-updated")
        app.terminate()

        launch()
        tab("首页")
        scrollTo(app.staticTexts["当前：本地模型（已就绪）"])
        XCTAssertTrue(app.staticTexts["当前：本地模型（已就绪）"].exists)
        tab("AI 选词")
        cleanModels()
    }

    /// 下载源：几个页面上改的是同一个设置，换到镜像站照样能下载
    func testDownloadSource() {
        launch(["SIM_DOWNLOAD_SECONDS": "3"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        chooseSource("原站")
        let hint = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '可将下载源改为镜像站'")).firstMatch
        XCTAssertTrue(hint.exists)
        shot("22-source-original")
        chooseSource("镜像站")
        XCTAssertFalse(hint.exists, "已经在用镜像站，不用再提")
        shot("23-source-mirror")
        let id = "qwen3-0.6b-q4km"
        button("download-\(id)").tap()
        XCTAssertTrue(button("delete-\(id)").waitForExistence(timeout: 20), "下载没有完成")
        cleanModels()

        tab("语音输入")
        button("voiceASRMode-senseVoice").tap()
        scrollTo(button("picker-downloadSource"))
        XCTAssertTrue(sourceIs("镜像站"))
        shot("24-source-voice-mirror")
        chooseSource("原站")
        XCTAssertTrue(hint.exists)
        shot("25-source-voice-original")
        button("voiceASRMode-apple").tap()
        XCTAssertFalse(button("picker-downloadSource").exists, "系统语音模型由系统下载，不归这里管")

        // 首页只在词库还没装好时才有这一项
        tab("首页")
        scrollTo(element("lexiconStatus"))
        if !element("lexiconStatus").label.contains("已就绪") {
            scrollTo(button("picker-downloadSource"))
            XCTAssertTrue(sourceIs("原站"))
            shot("26-source-home")
        }
    }

    private func sourceIs(_ title: String) -> Bool {
        let picker = button("picker-downloadSource")
        return "\(picker.label) \(picker.value as? String ?? "")".contains(title)
    }

    private func chooseSource(_ title: String) {
        let picker = button("picker-downloadSource")
        scrollTo(picker)
        XCTAssertTrue(picker.waitForExistence(timeout: 5))
        picker.tap()
        let choice = app.buttons[title].firstMatch
        XCTAssertTrue(choice.waitForExistence(timeout: 5))
        choice.tap()
        XCTAssertTrue(picker.waitForExistence(timeout: 5))
        XCTAssertTrue(sourceIs(title), "\(picker.label) \(picker.value ?? "")")
    }

    func testFailureThenAbandon() {
        launch(["SIM_DOWNLOAD_SECONDS": "5", "SIM_DOWNLOAD_FAIL": "qwen3-0.6b-q4km"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = "qwen3-0.6b-q4km"
        scrollTo(button("download-\(id)"))
        button("download-\(id)").tap()
        XCTAssertTrue(button("retry-\(id)").waitForExistence(timeout: 15))
        shot("13-failed")
        button("cancel-\(id)").tap()
        XCTAssertTrue(button("download-\(id)").waitForExistence(timeout: 5))
    }

    func testSizeMismatchIsRejected() {
        launch(["SIM_DOWNLOAD_SECONDS": "3", "SIM_DOWNLOAD_SHORT": "qwen3-0.6b-q4km"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = "qwen3-0.6b-q4km"
        scrollTo(button("download-\(id)"))
        button("download-\(id)").tap()
        XCTAssertTrue(element("failure-\(id)").waitForExistence(timeout: 15))
        shot("14-size-mismatch")
        XCTAssertFalse(button("use-\(id)").exists)
        button("cancel-\(id)").tap()
    }

    func testCellularWarning() {
        launch(["SIM_EXPENSIVE": "1"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = qwen25
        scrollTo(button("download-\(id)"))
        shot("15-cellular-banner")
        button("download-\(id)").tap()
        // iPhone 上这个对话框是气泡样式，没有单独的「取消」键，点气泡外面就是取消
        let proceed = app.buttons.matching(NSPredicate(format: "label BEGINSWITH '继续下载'")).firstMatch
        XCTAssertTrue(proceed.waitForExistence(timeout: 5))
        shot("16-cellular-confirm")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.05, dy: 0.08)).tap()
        XCTAssertTrue(button("download-\(id)").waitForExistence(timeout: 5))
        XCTAssertTrue(button("download-\(id)").exists, "取消后不该开始下载")
    }

    /// Wi‑Fi 上开始下载，下到一半换成了蜂窝网络：停下来等，写明白；点了「用流量继续」并确认才接着下
    func testLeavingWiFiWaitsUntilTheUserAllowsData() {
        launch(["SIM_DOWNLOAD_SECONDS": "30", "SIM_EXPENSIVE_AFTER": "15"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = qwen25
        scrollTo(button("download-\(id)"))
        button("download-\(id)").tap()
        XCTAssertTrue(button("pause-\(id)").waitForExistence(timeout: 5))
        XCTAssertFalse(button("proceed-\(id)").exists)
        let proceed = button("proceed-\(id)")
        XCTAssertTrue(proceed.waitForExistence(timeout: 20))
        XCTAssertEqual(proceed.label, "用流量继续")
        let waiting = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH '等待 Wi‑Fi'")).firstMatch
        XCTAssertTrue(waiting.exists)
        let stopped = waiting.label
        Thread.sleep(forTimeInterval: 2)
        XCTAssertEqual(waiting.label, stopped, "等的时候不再下")
        shot("27-waiting-for-wifi")
        proceed.tap()
        let confirm = app.buttons.matching(NSPredicate(format: "label BEGINSWITH '继续下载'")).firstMatch
        XCTAssertTrue(confirm.waitForExistence(timeout: 5))
        shot("28-waiting-confirm")
        confirm.tap()
        XCTAssertTrue(proceed.waitForNonExistence(timeout: 5))
        XCTAssertFalse(waiting.exists)
        XCTAssertTrue(button("delete-\(id)").waitForExistence(timeout: 60), "答应以后没有接着下完")
        cleanModels()
    }

    /// 低数据模式：和蜂窝网络一样先问
    func testLowDataModeAsksFirst() {
        launch(["SIM_CONSTRAINED": "1", "SIM_DOWNLOAD_SECONDS": "5"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = qwen25
        scrollTo(button("download-\(id)"))
        shot("29-low-data")
        button("download-\(id)").tap()
        let confirm = app.buttons.matching(NSPredicate(format: "label BEGINSWITH '继续下载'")).firstMatch
        XCTAssertTrue(confirm.waitForExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts["已打开低数据模式"].exists)
        shot("30-low-data-confirm")
        confirm.tap()
        XCTAssertTrue(button("delete-\(id)").waitForExistence(timeout: 20))
        cleanModels()
    }

    /// 系统给的文字跟着 App 的语言走：输入框里长按弹出的菜单是中文的
    func testSystemEditMenuIsChinese() {
        app = XCUIApplication()
        app.launchArguments = ["-simulateDownloads", "-AppleLanguages", "(zh-Hans)"]
        app.launch()
        let field = app.textViews["tryTextField"]
        scrollTo(field)
        app.swipeUp() // 到页面底部，输入框在上半屏，不会被键盘盖住
        field.tap()
        Thread.sleep(forTimeInterval: 1.5) // 等键盘升起来、页面停住
        field.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.2)).press(forDuration: 1.2)
        XCTAssertTrue(app.menuItems.firstMatch.waitForExistence(timeout: 5))
        shot("31-edit-menu")
        let labels = app.menuItems.allElementsBoundByIndex.map(\.label)
        XCTAssertFalse(labels.contains { $0.range(of: "^[A-Za-z ]+$", options: .regularExpression) != nil }, "\(labels)")
    }

    func testNotEnoughSpace() {
        launch(["SIM_FREE_BYTES": "150000000"])
        tab("AI 选词")
        tapMode("local")
        cleanModels()
        let id = qwen25
        scrollTo(button("download-\(id)"))
        button("download-\(id)").tap()
        XCTAssertTrue(app.alerts["存储空间不够"].waitForExistence(timeout: 5))
        shot("17-not-enough-space")
        app.alerts.buttons["好"].tap()
        XCTAssertTrue(button("download-\(id)").exists)
    }

    /// 首页的试打字框里，AI 拼音键盘照常工作（需要先运行 scripts/enable-keyboard.sh）
    func testKeyboardWorksInTryItField() {
        launch()
        app.swipeUp()
        let field = app.textViews["tryTextField"]
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        XCTAssertTrue(app.keys["q"].firstMatch.waitForExistence(timeout: 10), "AI 拼音键盘没有出现")
        for letter in "nihao" { app.keys[String(letter)].firstMatch.tap() }
        let candidate = app.buttons["你好"].firstMatch
        XCTAssertTrue(candidate.waitForExistence(timeout: 5))
        shot("08-try-it-composing")
        candidate.tap()
        let done = NSPredicate { _, _ in (field.value as? String) == "你好" }
        let wait = expectation(for: done, evaluatedWith: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [wait], timeout: 3), .completed, "输入框内容是 \(field.value ?? "nil")")
        shot("08-try-it-committed")
    }

    /// 「输入设置」里关掉「上划输入数字和符号」，首页试打框里的键盘就没有上划了；重新打开 App 设置还在，再打开就恢复
    func testSwipeUpSymbolsSwitch() {
        let field = { self.app.textViews["tryTextField"] }
        func setSwitch(_ on: Bool) {
            tab("输入设置")
            let toggle = app.switches["toggle-swipeUpSymbols"].firstMatch
            scrollTo(toggle)
            XCTAssertTrue(toggle.waitForExistence(timeout: 5))
            if (toggle.value as? String == "1") != on { flip(toggle) }
            XCTAssertEqual(toggle.value as? String, on ? "1" : "0")
            shot("06-swipe-up-\(on ? "on" : "off")")
        }
        /// 在首页试打框里切到英文，上划 q，看打出来的是什么
        func swipeUpQ() -> String? {
            tab("首页")
            scrollTo(field())
            field().tap()
            let q = app.keys["q"].firstMatch
            XCTAssertTrue(q.waitForExistence(timeout: 10), "AI 拼音键盘没有出现")
            Thread.sleep(forTimeInterval: 0.5)
            let chinese = app.keys["中文，点按切换到英文"].firstMatch
            if chinese.exists { chinese.tap() }
            let before = field().value as? String
            q.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
                .press(forDuration: 0.02, thenDragTo: q.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: -0.3)))
            let typed = expectation(for: NSPredicate { _, _ in field().value as? String != before }, evaluatedWith: nil)
            _ = XCTWaiter.wait(for: [typed], timeout: 3)
            shot("08-try-it-swipe-up")
            return field().value as? String
        }
        resetSettings()
        addTeardownBlock { self.resetSettings() }
        launch()
        setSwitch(false)
        XCTAssertEqual(swipeUpQ()?.lowercased(), "q")

        // 键盘挡着底部的标签，重新打开 App 再改；顺便看设置存下来了
        app.terminate()
        launch()
        tab("输入设置")
        let toggle = app.switches["toggle-swipeUpSymbols"].firstMatch
        XCTAssertTrue(toggle.waitForExistence(timeout: 5))
        XCTAssertEqual(toggle.value as? String, "0")
        setSwitch(true)
        XCTAssertEqual(swipeUpQ(), "1")
    }

    /// 键盘的快捷面板和 App 谁也不能把对方改的改回去：在试打框里切到九宫格，「输入设置」里跟着显示；
    /// 在那里关掉上划，键盘还是九宫格。真机上没开完全访问时走另一条路，见 KeyboardSettingsOverrideTests
    func testAppAndKeyboardPanelKeepEachOthersChanges() {
        resetSettings()
        addTeardownBlock { self.resetSettings() }
        launch()
        let field = app.textViews["tryTextField"]
        scrollTo(field)
        field.tap()
        // 键盘刚启动时，按钮已经查得到，键盘还没升上来
        let gear = app.buttons["快捷设置"].firstMatch
        let risen = expectation(for: NSPredicate { _, _ in gear.exists && gear.isHittable }, evaluatedWith: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [risen], timeout: 15), .completed, "AI 拼音键盘没有出现")
        gear.tap()
        let nineKey = app.buttons["九宫格"].firstMatch
        XCTAssertTrue(nineKey.waitForExistence(timeout: 3))
        // 面板刚打开时有 0.4 秒不收点按，免得连点误触
        Thread.sleep(forTimeInterval: 0.6)
        nineKey.tap()
        XCTAssertTrue(nineKey.isSelected)
        app.buttons["关闭设置"].firstMatch.tap()
        app.buttons["收起键盘"].firstMatch.tap()

        tab("输入设置")
        let layout = app.buttons["九宫格（T9 拼音）"].firstMatch
        let shown = expectation(for: NSPredicate { _, _ in layout.isSelected }, evaluatedWith: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [shown], timeout: 5), .completed, "键盘里切到了九宫格，这里还显示全键盘")
        let toggle = app.switches["toggle-swipeUpSymbols"].firstMatch
        scrollTo(toggle)
        flip(toggle)
        XCTAssertEqual(toggle.value as? String, "0")
        XCTAssertTrue(layout.isSelected)
        shot("06-nine-key-from-the-keyboard")

        tab("首页")
        scrollTo(field)
        field.tap()
        XCTAssertTrue(app.keys["GHI"].firstMatch.waitForExistence(timeout: 10), "在 App 里关掉上划以后，键盘应该还是九宫格，键上只有字母")
    }

    /// 键盘快捷设置面板里的「打开 AI 拼音设置」：未开完全访问时原位提示，开启完全访问后经原生 SwiftUI Link 跳到「输入设置」页
    func testQuickSettingsOpenHostAppLink() {
        // 1. 未开启完全访问：点击后在键盘工具栏原位提示，不强跳、不崩溃
        launch()
        let field = app.textViews["tryTextField"]
        scrollTo(field)
        field.tap()
        XCTAssertTrue(app.keys["q"].firstMatch.waitForExistence(timeout: 10), "AI 拼音键盘没有出现")

        let gear = app.buttons["快捷设置"].firstMatch
        XCTAssertTrue(gear.waitForExistence(timeout: 3))
        gear.tap()

        let openApp = app.buttons["打开 AI 拼音设置"].firstMatch
        XCTAssertTrue(openApp.waitForExistence(timeout: 3))
        Thread.sleep(forTimeInterval: 0.5)
        openApp.tap()
        let notice = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '允许完全访问'")).firstMatch
        XCTAssertTrue(notice.waitForExistence(timeout: 3), "未开启完全访问时应原位提示")

        // 2. 开启完全访问分支：点击原生 SwiftUI Link 应经 aipinyin://settings 切换到「输入设置」页
        app.terminate()
        launch(["SIM_KEYBOARD_FULL_ACCESS": "1"])
        scrollTo(field)
        field.tap()
        XCTAssertTrue(app.keys["q"].firstMatch.waitForExistence(timeout: 10))
        XCTAssertTrue(gear.waitForExistence(timeout: 3))
        gear.tap()
        XCTAssertTrue(openApp.waitForExistence(timeout: 3))
        XCTAssertEqual(openApp.value as? String, "模糊音 · 词库与模型下载")
        Thread.sleep(forTimeInterval: 0.5)
        openApp.tap()

        XCTAssertTrue(app.navigationBars["输入设置"].waitForExistence(timeout: 5), "点击原生 SwiftUI Link 后应经 aipinyin://settings 跳转到输入设置页")
    }

    /// 键盘上的更新提示：开了完全访问，点一下直接打开「AI 选词」页（没开时的说明见 KeyboardSmokeTests）。
    /// 需要旧版模型文件：xcodebuild 用 TEST_RUNNER_HOST_TEST_EARLIER_MODEL=<路径> 传入，没有就跳过。
    func testUpdateNoticeOpensAIPage() throws {
        guard let modelPath = ProcessInfo.processInfo.environment["HOST_TEST_EARLIER_MODEL"], !modelPath.isEmpty else {
            throw XCTSkip("没有设置 HOST_TEST_EARLIER_MODEL")
        }
        forgetDismissedUpdates()
        // 键盘读的是共享目录里的模型，不是假下载：借键盘测试的启动参数放好旧版模型并选中它，测完把设置还原
        resetSettings(["HOST_TEST_MODEL": modelPath, "HOST_TEST_MODEL_ID": qwen25])
        addTeardownBlock { self.resetSettings() }

        launch(["SIM_KEYBOARD_FULL_ACCESS": "1"])
        let field = app.textViews["tryTextField"]
        scrollTo(field)
        field.tap()
        let notice = button("本地模型有新版，打开 AI 拼音更新")
        XCTAssertTrue(notice.waitForExistence(timeout: 10), "键盘上应当提示有新版")
        Thread.sleep(forTimeInterval: 3) // 等跳转层装好
        shot("27-keyboard-update-notice")
        notice.tap()
        XCTAssertTrue(app.navigationBars["AI 选词"].waitForExistence(timeout: 5), "点提示应当打开「AI 选词」页")
    }
}
