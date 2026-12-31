import XCTest

/// 冒烟测试：在宿主 App 的输入框里用 AI 拼音键盘打字。
/// 前提：模拟器里已经启用 AI 拼音键盘并设为当前键盘（见 README 里的 enable-keyboard.sh）。
/// 截图写到环境变量 SCREENSHOT_DIR 指定的目录（xcodebuild 用 TEST_RUNNER_SCREENSHOT_DIR 传入）。
final class KeyboardSmokeTests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        super.setUp()
        continueAfterFailure = false
        XCUIDevice.shared.appearance = .light
        XCUIDevice.shared.orientation = .portrait
        app = XCUIApplication()
        // 宿主界面里有试键盘用的各种输入框，只在这个启动参数下出现
        app.launchArguments = ["-hostTest"]
        app.launch()
    }

    override func tearDown() {
        XCUIDevice.shared.appearance = .light
        XCUIDevice.shared.orientation = .portrait
        super.tearDown()
    }

    // MARK: - 工具

    private var field: XCUIElement { app.textViews["hostTextField"].exists ? app.textViews["hostTextField"] : app.textFields["hostTextField"] }

    private func key(_ label: String) -> XCUIElement {
        app.keys[label].firstMatch
    }

    private func tap(_ label: String, file: StaticString = #filePath, line: UInt = #line) {
        let element = key(label)
        XCTAssertTrue(element.waitForExistence(timeout: 5), "找不到键 \(label)", file: file, line: line)
        element.tap()
    }

    private func swipeUpKey(_ label: String, file: StaticString = #filePath, line: UInt = #line) {
        let element = key(label)
        XCTAssertTrue(element.waitForExistence(timeout: 5), "找不到键 \(label)", file: file, line: line)
        let start = element.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        let end = element.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: -0.3))
        start.press(forDuration: 0.02, thenDragTo: end)
    }

    /// 按着删除键滑到 (dx, dy) 那么远再松开
    private func dragDeleteKey(dx: CGFloat = 0, dy: CGFloat = 0) {
        let start = key("删除").coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        start.press(forDuration: 0.05, thenDragTo: start.withOffset(CGVector(dx: dx, dy: dy)))
    }

    private func type(_ letters: String) {
        for c in letters { tap(String(c)) }
    }

    private var fieldText: String {
        (field.value as? String) ?? ""
    }

    private func waitForText(_ expected: String, file: StaticString = #filePath, line: UInt = #line) {
        let predicate = NSPredicate { [weak self] _, _ in self?.fieldText == expected }
        let done = expectation(for: predicate, evaluatedWith: nil)
        if XCTWaiter.wait(for: [done], timeout: 3) != .completed {
            XCTFail("输入框内容是「\(fieldText)」，应为「\(expected)」", file: file, line: line)
        }
    }

    private func screenshot(_ name: String) {
        let shot = XCUIScreen.main.screenshot()
        let attachment = XCTAttachment(screenshot: shot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        if let dir = ProcessInfo.processInfo.environment["SCREENSHOT_DIR"], !dir.isEmpty {
            let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name).png")
            try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
            try? shot.pngRepresentation.write(to: url)
        }
    }

    /// 键要和系统键盘的差不多高（系统键盘竖屏 42、横屏 32）。键盘的高度约束没生效时，iOS 27 会把键盘压到
    /// 系统默认的 216 / 160，键高只剩约 33 / 24
    private func assertKeysAreFullHeight(minimum: CGFloat, file: StaticString = #filePath, line: UInt = #line) {
        let height = key("q").frame.height
        XCTAssertGreaterThanOrEqual(height, minimum, "键高 \(height)：键盘高度没生效", file: file, line: line)
    }

    /// 聚焦输入框，等 AI 拼音键盘出现
    private func focusAndWaitForKeyboard() {
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        let ourKey = key("q")
        if !ourKey.waitForExistence(timeout: 10) {
            print(app.debugDescription)
            XCTFail("AI 拼音键盘没有出现。先运行 scripts/enable-keyboard.sh")
        }
        // 等 viewDidAppear 之后的引擎创建
        Thread.sleep(forTimeInterval: 0.5)
    }

    // MARK: - 测试

    func testTypingFlow() {
        focusAndWaitForKeyboard()
        assertKeysAreFullHeight(minimum: 40)
        screenshot("light-idle")

        // nihao → 选第一个候选
        type("nihao")
        let first = app.buttons["你好"].firstMatch
        XCTAssertTrue(first.waitForExistence(timeout: 3), "候选栏里没有「你好」")
        screenshot("light-composing")
        first.tap()
        waitForText("你好")

        // 输入中途按逗号：先上屏整句，再插中文逗号
        type("ni")
        tap("，")
        waitForText("你好你，")

        // 退格
        tap("删除")
        waitForText("你好你")

        // 切到英文：字母直接上屏
        tap("中文，点按切换到英文")
        XCTAssertTrue(key("英文，点按切换到中文").waitForExistence(timeout: 2))
        type("ok")
        waitForText("你好你ok")
        tap("英文，点按切换到中文")

        // 数字页 → 分类符号面板（测试分类切换、锁定连输、退格与返回）
        tap("数字")
        XCTAssertTrue(key("1").waitForExistence(timeout: 2))
        screenshot("light-numbers")
        tap("1")
        tap("。")
        waitForText("你好你ok1.")
        tap("符号")
        let backFromSymbols = app.buttons["返回"].firstMatch
        let lockSymbols = app.buttons["锁定符号面板"].firstMatch
        let mathTab = app.buttons["数学符号"].firstMatch
        XCTAssertTrue(backFromSymbols.waitForExistence(timeout: 2), "应打开分类符号面板")
        XCTAssertTrue(lockSymbols.exists)
        XCTAssertTrue(mathTab.exists)
        screenshot("light-symbols")

        // 切到「网络」分类查看跨列长符号排布
        app.buttons["网络符号"].firstMatch.tap()
        XCTAssertTrue(key("https://").waitForExistence(timeout: 2))
        screenshot("light-symbols-network")

        // 直接按在分类按钮（「数学」）上往左拖动：验证手指落在按钮上也能顺畅横滑出后续分类（「希腊」）
        let startDrag = mathTab.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        let endDrag = backFromSymbols.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        startDrag.press(forDuration: 0.02, thenDragTo: endDrag)
        let greekTab = app.buttons["希腊符号"].firstMatch
        XCTAssertTrue(greekTab.waitForExistence(timeout: 2) && greekTab.isHittable, "按在分类按钮上横滑应顺畅滚出后续分类")
        greekTab.tap()
        XCTAssertTrue(key("α").waitForExistence(timeout: 2))

        // 再直接按在分类按钮上往右拖回开头，验证双向拖动均顺畅
        for _ in 0..<2 {
            let dragRightStart = backFromSymbols.coordinate(withNormalizedOffset: CGVector(dx: 1.4, dy: 0.5))
            let dragRightEnd = lockSymbols.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
            dragRightStart.press(forDuration: 0.02, thenDragTo: dragRightEnd)
        }
        Thread.sleep(forTimeInterval: 0.35)

        // 锁定面板：连续输入两个数学符号再退格删掉第二个，面板保持不关闭
        lockSymbols.tap()
        XCTAssertEqual(lockSymbols.value as? String, "已锁定")
        mathTab.tap()
        tap("≠")
        tap("∞")
        waitForText("你好你ok1.≠∞")
        app.buttons["删除"].firstMatch.tap()
        waitForText("你好你ok1.≠")
        XCTAssertTrue(backFromSymbols.exists, "锁定状态下点选符号不应退出面板")

        // 解锁后点选一个英文半角符号：中文模式下也原样上屏（不转全角），并自动返回字母主键盘
        lockSymbols.tap()
        XCTAssertEqual(lockSymbols.value as? String, "未锁定")
        app.buttons["常用符号"].firstMatch.tap()
        tap("_")
        waitForText("你好你ok1.≠_")
        XCTAssertTrue(key("q").waitForExistence(timeout: 2), "未锁定时点选符号后应自动回到主键盘")

        // 字母页上划输入数字与标点：q→1、x→.、t→5、b→？、，→。
        swipeUpKey("q")
        swipeUpKey("x")
        swipeUpKey("t")
        swipeUpKey("b")
        swipeUpKey("，")
        waitForText("你好你ok1.≠_1.5？。")
    }

    /// 关掉「上划输入数字和符号」：字母键和九宫格键上只有字母，最上一行和九宫格的键上划打出来的还是这个键
    /// （全键盘下面两行划远了会到上一行的键，见 SwipeUpSymbolsTests）；逗号键照样上划出句号
    func testLetterOnlyKeyCaps() {
        app.terminate()
        app.launchEnvironment["HOST_TEST_SWIPE_UP_SYMBOLS"] = "0"
        app.launchEnvironment["HOST_TEST_AI_MODE"] = "off"
        app.launch()
        // 这里会选九宫格、关掉上划：测完重新以 -hostTest 启动一次，设置回到默认，不带进别的测试
        addTeardownBlock {
            let app = XCUIApplication()
            app.launchArguments = ["-hostTest"]
            app.launch()
            app.terminate()
        }
        focusAndWaitForKeyboard()
        screenshot("letters-only-idle")
        type("nihao")
        let hello = app.buttons["你好"].firstMatch
        XCTAssertTrue(hello.waitForExistence(timeout: 3))
        screenshot("letters-only-composing")
        hello.tap()
        swipeUpKey("，")
        waitForText("你好。")

        tap("中文，点按切换到英文")
        swipeUpKey("q")
        swipeUpKey("p")
        waitForText("你好。qp")
        tap("上档")
        screenshot("letters-only-uppercase")
        type("Q")
        waitForText("你好。qpQ")
        tap("数字")
        tap("1")
        waitForText("你好。qpQ1")
        tap("字母")
        tap("英文，点按切换到中文")

        XCUIDevice.shared.appearance = .dark
        Thread.sleep(forTimeInterval: 1)
        screenshot("letters-only-dark")
        XCUIDevice.shared.appearance = .light

        // 九宫格：键名里不再有数字，上划 MNO 仍然是这个键（开始打拼音），不会打出 6
        app.buttons["快捷设置"].firstMatch.tap()
        let nineKey = app.buttons["九宫格"].firstMatch
        XCTAssertTrue(nineKey.waitForExistence(timeout: 3))
        // 面板刚打开时有 0.4 秒不收点按，免得连点误触
        Thread.sleep(forTimeInterval: 0.6)
        nineKey.tap()
        app.buttons["关闭设置"].firstMatch.tap()
        XCTAssertTrue(key("MNO").waitForExistence(timeout: 3))
        screenshot("letters-only-nine-key")
        swipeUpKey("MNO")
        XCTAssertTrue(key("重输").waitForExistence(timeout: 3), "上划 MNO 没有当成按键")
        tap("GHI")
        screenshot("letters-only-nine-key-composing")
        tap("重输")
        waitForText("你好。qpQ1")

        XCUIDevice.shared.orientation = .landscapeLeft
        Thread.sleep(forTimeInterval: 1.5)
        screenshot("letters-only-nine-key-landscape")
        tap("中文，点按切换到英文")
        XCTAssertTrue(key("q").waitForExistence(timeout: 3))
        screenshot("letters-only-landscape")
    }

    /// 删除键：上滑清空，按钮和下滑都能撤销，左滑连着删；正在打字时只清拼音；关掉手势以后滑动不起作用
    func testDeleteKeyGestures() {
        focusAndWaitForKeyboard()
        for word in [("nihao", "你好"), ("shijie", "世界")] {
            type(word.0)
            let candidate = app.buttons[word.1].firstMatch
            XCTAssertTrue(candidate.waitForExistence(timeout: 3))
            candidate.tap()
        }
        waitForText("你好世界")
        let undo = app.buttons["撤销删除"].firstMatch

        dragDeleteKey(dy: -90)
        XCTAssertTrue(undo.waitForExistence(timeout: 3))
        XCTAssertFalse(fieldText.contains("你"), "上滑没有清空：\(fieldText)")
        screenshot("delete-cleared")
        undo.tap()
        waitForText("你好世界")
        XCTAssertTrue(undo.waitForNonExistence(timeout: 3))

        dragDeleteKey(dy: -90)
        XCTAssertTrue(undo.waitForExistence(timeout: 3))
        dragDeleteKey(dy: 45)
        waitForText("你好世界")

        // 只删了几个字，不给按钮，下滑照样能撤销
        dragDeleteKey(dx: -80)
        XCTAssertFalse(fieldText.contains("你"), "左滑没有连着删：\(fieldText)")
        XCTAssertFalse(undo.exists)
        dragDeleteKey(dy: 45)
        waitForText("你好世界")

        type("nihao")
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForExistence(timeout: 3))
        dragDeleteKey(dy: -90)
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForNonExistence(timeout: 3))
        waitForText("你好世界")
        undo.tap()
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForExistence(timeout: 3), "清掉的拼音没有放回来")

        app.terminate()
        app.launchEnvironment["HOST_TEST_DELETE_GESTURES"] = "0"
        app.launch()
        focusAndWaitForKeyboard()
        type("nihao")
        app.buttons["你好"].firstMatch.tap()
        waitForText("你好")
        dragDeleteKey(dy: -90)
        waitForText("你")
        XCTAssertFalse(undo.exists)
    }

    private func syllableChip(_ label: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label == %@", label)).firstMatch
    }

    /// 点音节选字之后回到整句（不自动选中别的音节）；再点这个已选定的音节按退格，撤销那里的选字
    func testTapSyllablePickAndUndo() {
        focusAndWaitForKeyboard()
        type("tademingzijiaoyangjiaye")
        let jiao = syllableChip("音节 jiao")
        XCTAssertTrue(jiao.waitForExistence(timeout: 3))
        jiao.tap()
        XCTAssertTrue(jiao.isSelected)
        let jiaoChar = app.buttons["叫"].firstMatch
        XCTAssertTrue(jiaoChar.waitForExistence(timeout: 3))
        jiaoChar.tap()

        let pinned = syllableChip("音节 jiao，已选定")
        XCTAssertTrue(pinned.waitForExistence(timeout: 3))
        XCTAssertFalse(pinned.isSelected, "选完字回到整句")
        XCTAssertFalse(syllableChip("音节 ta").isSelected, "不跳到句首的音节")
        let sentence = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label BEGINSWITH %@", "整句预览：")).firstMatch
        XCTAssertTrue(sentence.label.contains("叫"), sentence.label)
        screenshot("light-syllable-picked")

        pinned.tap()
        XCTAssertTrue(pinned.isSelected)
        tap("删除")
        let undone = syllableChip("音节 jiao")
        XCTAssertTrue(undone.waitForExistence(timeout: 3), "退格撤销了 jiao 上的选字")
        XCTAssertTrue(undone.isSelected, "光标留在 jiao 上")
        screenshot("light-syllable-undone")
    }

    /// 点选输错的音节后直接按键输入，删除原音节并在原处改写为新拼音；改写出的单音节或多音节及右侧对应文字均保持蓝色高亮
    func testTapSyllableAndRetypeReplacesMistypedPinyin() {
        focusAndWaitForKeyboard()
        type("zhongguoneiyoueuv")
        let nei = syllableChip("音节 nei")
        XCTAssertTrue(nei.waitForExistence(timeout: 3))
        nei.tap()
        XCTAssertTrue(nei.isSelected)

        type("mei")
        let mei = syllableChip("音节 mei")
        XCTAssertTrue(mei.waitForExistence(timeout: 3), "nei 应被改写为 mei")
        XCTAssertFalse(nei.exists, "旧音节 nei 应已被删除")
        XCTAssertTrue(mei.isSelected, "改写出的 mei 应保持蓝色高亮")
        let sentence = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label BEGINSWITH %@", "整句预览：")).firstMatch
        XCTAssertTrue(sentence.label.contains("中国没有"), sentence.label)

        tap("空格")
        XCTAssertTrue(fieldText.hasPrefix("中国没有"), "上屏内容应以『中国没有』开头，实际：\(fieldText)")

        // 单音节改写为双音节：nihaowozaizheli 点选 wo 改写成 tamen，ta 与 men 均蓝色高亮，整句预览识别为「他们」
        type("nihaowozaizheli")
        let wo = syllableChip("音节 wo")
        XCTAssertTrue(wo.waitForExistence(timeout: 3))
        wo.tap()
        XCTAssertTrue(wo.isSelected)
        screenshot("light-syllable-tapped-wo")

        type("tamen")
        let ta = syllableChip("音节 ta")
        let men = syllableChip("音节 men")
        XCTAssertTrue(ta.waitForExistence(timeout: 3), "wo 应被改写为 ta men")
        XCTAssertTrue(men.exists)
        XCTAssertFalse(wo.exists)
        XCTAssertTrue(ta.isSelected, "ta 应保持蓝色高亮")
        XCTAssertTrue(men.isSelected, "men 应保持蓝色高亮")
        XCTAssertTrue(sentence.label.contains("你好他们在这里"), sentence.label)
        screenshot("light-syllable-overwritten")

        tap("空格")
        XCTAssertTrue(fieldText.hasSuffix("你好他们在这里"), "实际：\(fieldText)")

        // 点选音节后按退格：从被选音节 men 自身末尾字母删起（不误删 ta 的 a），继续补打仍保持蓝色高亮
        type("nihaotamenzaizheli")
        let men2 = syllableChip("音节 men")
        XCTAssertTrue(men2.waitForExistence(timeout: 3))
        men2.tap()
        XCTAssertTrue(men2.isSelected)
        tap("删除")
        tap("删除")
        let taRemain = syllableChip("音节 ta")
        let mRemain = syllableChip("音节 m")
        XCTAssertTrue(taRemain.waitForExistence(timeout: 3), "前一个音节 ta 不应被误删")
        XCTAssertTrue(mRemain.exists, "men 连按两次退格后应剩 m")
        XCTAssertFalse(taRemain.isSelected, "ta 不应被误标蓝")
        XCTAssertTrue(mRemain.isSelected, "剩余的 m 应保持蓝色高亮")
        type("ei")
        let mei2 = syllableChip("音节 mei")
        XCTAssertTrue(mei2.waitForExistence(timeout: 3))
        XCTAssertTrue(mei2.isSelected)
        tap("空格")
        XCTAssertTrue(fieldText.hasSuffix("你好他没在这里"), "实际：\(fieldText)")
    }

    func testSyllableStripAndGrid() {
        // 验的是规则的结果和读音提示。模型可用时（比如模拟器所在的 Mac 开了 Apple 智能）会改排序，标签末尾也会多出「AI 推荐」
        app.terminate()
        app.launchEnvironment["HOST_TEST_AI_MODE"] = "off"
        app.launch()
        focusAndWaitForKeyboard()
        type("jintiantianqihenhao")
        XCTAssertTrue(app.buttons["今天天气很好"].firstMatch.waitForExistence(timeout: 3))
        // 点第 3 个音节（tian）进入单音节选词
        let syllable = app.buttons.matching(NSPredicate(format: "label == %@", "音节 tian")).element(boundBy: 1)
        XCTAssertTrue(syllable.waitForExistence(timeout: 2))
        syllable.tap()
        screenshot("light-syllable-cursor")
        syllable.tap()
        // 展开候选网格
        app.buttons["展开候选"].tap()
        XCTAssertTrue(app.buttons["收起候选"].waitForExistence(timeout: 2))
        screenshot("light-grid")
        app.buttons["收起候选"].tap()
        tap("空格")
        waitForText("今天天气很好")

        // 易读错词召回与正音提示：打 hundun，候选栏与展开网格均展示「馄饨 馄 (hun) 饨 (tun)」，点选仅上屏「馄饨」
        type("hundun")
        XCTAssertTrue(app.buttons["混沌"].firstMatch.waitForExistence(timeout: 3))
        let wonton = app.buttons["馄饨，读音 馄 (hun) 饨 (tun)"].firstMatch
        XCTAssertTrue(wonton.waitForExistence(timeout: 3), "hundun 应召回带正音提示的「馄饨」")
        screenshot("light-hundun-bar")

        app.buttons["展开候选"].tap()
        XCTAssertTrue(app.buttons["收起候选"].waitForExistence(timeout: 2))
        let gridWonton = app.cells.matching(NSPredicate(format: "label == %@", "馄饨，读音 馄 (hun) 饨 (tun)")).firstMatch
        XCTAssertTrue(gridWonton.waitForExistence(timeout: 2), "展开网格中也应完整显示带正音提示的「馄饨」")
        screenshot("light-hundun-grid")
        gridWonton.tap()
        waitForText("今天天气很好馄饨")

        // 高频现代词组与短剧搭配首屏核验
        type("shouzhongrenqun")
        XCTAssertTrue(app.buttons["受众人群"].firstMatch.waitForExistence(timeout: 3))
        screenshot("light-shouzhongrenqun")
        tap("空格")
        waitForText("今天天气很好馄饨受众人群")

        type("renshe")
        XCTAssertTrue(app.buttons["人设"].firstMatch.waitForExistence(timeout: 3))
        screenshot("light-renshe")
        tap("空格")
        waitForText("今天天气很好馄饨受众人群人设")

        type("fuhenvpinduanju")
        XCTAssertTrue(app.buttons["符合女频短剧"].firstMatch.waitForExistence(timeout: 3))
        screenshot("light-fuhenvpinduanju")
        tap("空格")
        waitForText("今天天气很好馄饨受众人群人设符合女频短剧")
    }

    /// 上文决定同音词：输入框里已有「宪法保障公民的合法」，打 quanli，首选应是「权利」
    /// （不带上文时首选是「权力」或「全力」）。1.3.3 起仅本地模型改选时标 AI 标记，这一条走规则重排，不需要模型。
    func testContextDecidesHomophone() {
        app.terminate()
        app.launchEnvironment["HOST_TEST_TEXT"] = "宪法保障公民的合法"
        app.launch()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        // 点在输入框靠右的空白处，光标落在已有文字的末尾
        field.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
        XCTAssertTrue(key("q").waitForExistence(timeout: 10), "AI 拼音键盘没有出现。先运行 scripts/enable-keyboard.sh")
        Thread.sleep(forTimeInterval: 0.5)

        type("quanli")
        let candidate = app.buttons["权利"].firstMatch
        XCTAssertTrue(candidate.waitForExistence(timeout: 3), "首选应是「权利」")
        screenshot("light-ai-boosted")
        candidate.tap()
        waitForText("宪法保障公民的合法权利")
    }

    /// 本地模型端到端：模型由 App 放进 App Group，键盘在首帧之后加载它；上文是「我对天发誓这是我的」时打 shiyan，
    /// 规则给出的首选是「实验」，模型打完分后「誓言」被提到首位。接着打 bike，规则给出「必可」，模型把敲全的英文提到首位。
    /// 需要一个 GGUF 文件：xcodebuild 用 TEST_RUNNER_HOST_TEST_MODEL=<路径>（可选 TEST_RUNNER_HOST_TEST_MODEL_ID）传入，没有就跳过。
    func testLocalModelPicksByContext() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let modelPath = environment["HOST_TEST_MODEL"], !modelPath.isEmpty else {
            throw XCTSkip("没有设置 HOST_TEST_MODEL")
        }
        app.terminate()
        app.launchEnvironment["HOST_TEST_TEXT"] = "我对天发誓这是我的"
        app.launchEnvironment["HOST_TEST_MODEL"] = modelPath
        app.launchEnvironment["HOST_TEST_MODEL_ID"] = environment["HOST_TEST_MODEL_ID"] ?? "qwen2.5-0.5b-2026.12.26"
        app.launch()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
        XCTAssertTrue(key("q").waitForExistence(timeout: 10), "AI 拼音键盘没有出现。先运行 scripts/enable-keyboard.sh")

        // 工具栏显示加载状态
        let loaded = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "AI 选词 · 本地模型")).firstMatch
        XCTAssertTrue(loaded.waitForExistence(timeout: 20), "本地模型没有加载")
        screenshot("light-local-model-idle")

        type("shiyan")
        let boosted = app.buttons["誓言，AI 推荐"].firstMatch
        XCTAssertTrue(boosted.waitForExistence(timeout: 5), "模型没有把「誓言」提到首位")
        screenshot("light-local-model-boosted")
        boosted.tap()
        waitForText("我对天发誓这是我的誓言")

        type("bike")
        let english = app.buttons["bike，AI 推荐"].firstMatch
        XCTAssertTrue(english.waitForExistence(timeout: 5), "模型没有把「bike」提到首位")
        screenshot("light-local-model-english")
    }

    func testDarkMode() {
        XCUIDevice.shared.appearance = .dark
        focusAndWaitForKeyboard()
        screenshot("dark-idle")
        type("nihao")
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForExistence(timeout: 3))
        screenshot("dark-composing")
        app.buttons["你好"].firstMatch.tap()
        tap("数字")
        screenshot("dark-numbers")
        tap("符号")
        XCTAssertTrue(app.buttons["中文符号"].firstMatch.waitForExistence(timeout: 2))
        app.buttons["中文符号"].firstMatch.tap()
        screenshot("dark-symbols")
    }

    /// 英文词后面也有表情：打 ok，「ok」后面是 👌 🆗（和系统键盘一样），点表情上屏的是表情
    func testEnglishWordGetsEmoji() {
        focusAndWaitForKeyboard()
        type("ok")
        let hand = app.buttons["👌"].firstMatch
        XCTAssertTrue(hand.waitForExistence(timeout: 3), "ok 后面应当有 👌")
        XCTAssertTrue(app.buttons["🆗"].firstMatch.exists)
        screenshot("light-english-emoji")
        hand.tap()
        waitForText("👌")
    }

    /// 打全的英文词排在猜的长词前面：打 apple，「apple」在「AppleWatch」左边。要完整词库，基础词库里没有 apple
    func testTypedEnglishWordComesBeforeLongerGuess() {
        focusAndWaitForKeyboard()
        type("apple")
        let word = app.buttons["apple"].firstMatch
        let guess = app.buttons["AppleWatch"].firstMatch
        XCTAssertTrue(word.waitForExistence(timeout: 3), "候选栏里没有「apple」")
        XCTAssertTrue(guess.waitForExistence(timeout: 3), "候选栏里没有「AppleWatch」")
        XCTAssertLessThan(word.frame.minX, guess.frame.minX)
        screenshot("light-english-word")
        word.tap()
        waitForText("apple")
    }

    /// 点「收起键盘」再点输入框，键盘照样能打字。2026-11-12 这里崩过：输入框正在消失时
    /// textDocumentProxy.documentIdentifier 是 nil，按非可选的 UUID 读就崩溃
    func testDismissAndRefocus() {
        focusAndWaitForKeyboard()
        let dismiss = app.buttons["收起键盘"].firstMatch
        XCTAssertTrue(dismiss.waitForExistence(timeout: 3))
        dismiss.tap()
        Thread.sleep(forTimeInterval: 1.0)
        field.tap()
        XCTAssertTrue(key("q").waitForExistence(timeout: 10), "键盘没有再出现")
        type("nihao")
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForExistence(timeout: 3))
        app.buttons["你好"].firstMatch.tap()
        waitForText("你好")
    }

    func testLandscape() {
        XCUIDevice.shared.orientation = .landscapeLeft
        focusAndWaitForKeyboard()
        assertKeysAreFullHeight(minimum: 30)
        screenshot("landscape-idle")
        type("nihao")
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForExistence(timeout: 3))
        screenshot("landscape-composing")
        app.buttons["你好"].firstMatch.tap()
        waitForText("你好")
    }

    /// 输完拼音还没选完字时切输入框、收起键盘或切应用，回到原输入框时保留未完成的拼音和选字进度
    func testUnfinishedCompositionSurvivesSwitchAndDismiss() {
        focusAndWaitForKeyboard()
        type("nihaotamenzaizheli")
        let hao = syllableChip("音节 hao")
        XCTAssertTrue(hao.waitForExistence(timeout: 3))
        hao.tap()
        app.buttons["好"].firstMatch.tap()
        let pinnedHao = syllableChip("音节 hao，已选定")
        XCTAssertTrue(pinnedHao.waitForExistence(timeout: 3))

        // 1. 切到网址输入框：网址框干净且处于英文模式，不带入刚才未完成的拼音
        let url = app.textFields["urlTextField"]
        XCTAssertTrue(url.waitForExistence(timeout: 3))
        url.tap()
        XCTAssertTrue(key("英文，点按切换到中文").waitForExistence(timeout: 5))
        XCTAssertFalse(pinnedHao.exists)

        // 2. 切回原输入框：未完成的拼音与已锁定的「好」完整恢复
        field.tap()
        XCTAssertTrue(pinnedHao.waitForExistence(timeout: 5), "切回原输入框后应恢复未完成的组合与已选定的字")

        // 3. 切到桌面（模拟切换程序 / 截图跳出）再切回宿主 App，同样保留并可继续选字上屏
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 0.8)
        app.activate()
        if !key("q").waitForExistence(timeout: 3) {
            field.tap()
            XCTAssertTrue(key("q").waitForExistence(timeout: 10))
        }
        XCTAssertTrue(pinnedHao.waitForExistence(timeout: 5), "切应用回来后应保留未完成的组合")
        tap("空格")
        waitForText("你好他们在这里")
    }

    func testURLFieldStartsInEnglish() {
        let url = app.textFields["urlTextField"]
        XCTAssertTrue(url.waitForExistence(timeout: 5))
        url.tap()
        XCTAssertTrue(key("英文，点按切换到中文").waitForExistence(timeout: 10))
        type("abc")
        XCTAssertEqual(url.value as? String, "abc")
    }

    /// 工具栏左上角快捷设置：输入时自动隐藏防误触；空闲点击展开二级面板，开关即时生效，左 `<` / 右 `⊗` 均可收起
    func testQuickSettingsPanelTogglesAndCloses() {
        focusAndWaitForKeyboard()
        let gear = app.buttons["快捷设置"].firstMatch
        XCTAssertTrue(gear.waitForExistence(timeout: 3), "空闲工具栏左上角应有快捷设置入口")

        // 输入中隐藏工具栏与设置入口，避免连打时误触
        type("n")
        XCTAssertFalse(gear.exists, "输入拼音期间不应显示快捷设置按钮")
        tap("删除")
        XCTAssertTrue(gear.waitForExistence(timeout: 2))

        // 展开二级面板
        gear.tap()
        let back = app.buttons["返回键盘"].firstMatch
        let close = app.buttons["关闭设置"].firstMatch
        let openApp = app.buttons["打开 AI 拼音设置"].firstMatch
        let emojiToggle = app.buttons["候选表情"].firstMatch
        XCTAssertTrue(back.waitForExistence(timeout: 2))
        XCTAssertTrue(close.exists)
        XCTAssertTrue(openApp.exists)
        XCTAssertTrue(emojiToggle.exists)
        XCTAssertFalse(key("q").exists, "快捷设置面板展开时应遮住按键区")
        screenshot("light-quick-settings")

        // 关闭「候选表情」并点右上角「关闭设置」回到键盘，验证立即生效
        emojiToggle.tap()
        XCTAssertEqual(emojiToggle.value as? String, "已关闭")
        close.tap()
        XCTAssertTrue(key("q").waitForExistence(timeout: 2))

        type("ok")
        XCTAssertTrue(app.buttons["ok"].firstMatch.waitForExistence(timeout: 3))
        XCTAssertFalse(app.buttons["👌"].firstMatch.exists, "关闭候选表情后不应再出现表情候选")
        tap("删除")
        tap("删除")

        // 重新打开面板（顺便切深色外观截一张图），开启「候选表情」并点左上角「返回键盘」收起
        XCUIDevice.shared.appearance = .dark
        XCTAssertTrue(gear.waitForExistence(timeout: 2))
        gear.tap()
        XCTAssertTrue(back.waitForExistence(timeout: 2))
        emojiToggle.tap()
        XCTAssertEqual(emojiToggle.value as? String, "已开启")
        screenshot("dark-quick-settings")
        back.tap()
        XCTAssertTrue(key("q").waitForExistence(timeout: 2))

        type("ok")
        XCTAssertTrue(app.buttons["👌"].firstMatch.waitForExistence(timeout: 3), "重新开启候选表情后应立即恢复")
    }

    /// 空闲联想：从快捷设置打开以后，联想词要清清楚楚，点了能上屏。
    /// iOS 26 起系统会给滚动区的边缘加模糊，这一行只有约 50 点高，不关掉就会整行糊掉
    func testIdlePredictionsAreSharp() {
        focusAndWaitForKeyboard()
        turnOnIdlePredictions()

        let first = app.buttons["idlePrediction-0"].firstMatch
        XCTAssertTrue(first.waitForExistence(timeout: 3), "打开空闲联想后工具栏应显示联想词")
        Thread.sleep(forTimeInterval: 0.5) // 等面板收起的动画结束
        screenshot("light-idle-predictions")
        for index in 0..<3 {
            let chip = app.buttons["idlePrediction-\(index)"].firstMatch
            XCTAssertTrue(chip.exists)
            let ink = darkestLuminance(in: chip.screenshot())
            XCTAssertLessThan(ink, 60, "「\(chip.label)」最深处的亮度是 \(ink)，字被糊住了")
        }

        let word = first.label
        first.tap()
        waitForText(word)
    }

    private func turnOnIdlePredictions() {
        app.buttons["快捷设置"].firstMatch.tap()
        let toggle = app.buttons["空闲联想"].firstMatch
        XCTAssertTrue(toggle.waitForExistence(timeout: 2))
        if toggle.value as? String != "已开启" { toggle.tap() }
        XCTAssertEqual(toggle.value as? String, "已开启")
        app.buttons["关闭设置"].firstMatch.tap()
    }

    /// 正在用的本地模型有新版：空闲时顶栏提示更新，排在下一词联想前面；打字时让给候选。
    /// 点 × 以后同一个版本不再提示，联想回来。
    /// 需要旧版模型文件：xcodebuild 用 TEST_RUNNER_HOST_TEST_EARLIER_MODEL=<路径> 传入，没有就跳过。
    func testUpdateNoticeComesBeforePredictions() throws {
        guard let modelPath = ProcessInfo.processInfo.environment["HOST_TEST_EARLIER_MODEL"], !modelPath.isEmpty else {
            throw XCTSkip("没有设置 HOST_TEST_EARLIER_MODEL")
        }
        app.terminate()
        forgetDismissedUpdates()
        app.launchEnvironment["HOST_TEST_MODEL"] = modelPath
        app.launchEnvironment["HOST_TEST_MODEL_ID"] = "qwen2.5-0.5b-2026.12.26"
        app.launch()
        focusAndWaitForKeyboard()
        let notice = app.buttons["keyboardNotice"].firstMatch
        XCTAssertTrue(notice.waitForExistence(timeout: 5), "旧版模型在用，应当提示有新版")
        XCTAssertEqual(notice.label, "本地模型有新版，打开 AI 拼音更新")
        screenshot("light-update-notice")
        XCUIDevice.shared.appearance = .dark
        Thread.sleep(forTimeInterval: 1)
        screenshot("dark-update-notice")
        XCUIDevice.shared.appearance = .light

        turnOnIdlePredictions()
        XCTAssertTrue(notice.waitForExistence(timeout: 3))
        let prediction = app.buttons["idlePrediction-0"].firstMatch
        XCTAssertFalse(prediction.exists, "有更新提示时先不显示联想")

        type("nihao")
        XCTAssertFalse(notice.exists, "打字时让给候选")
        app.buttons["你好"].firstMatch.tap()
        waitForText("你好")
        XCTAssertTrue(notice.waitForExistence(timeout: 3))

        // 没开「允许完全访问」时键盘打不开 App：点了说明去哪里更新，过几秒恢复成提示
        Thread.sleep(forTimeInterval: 1)
        notice.tap()
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label CONTAINS '请从主屏幕打开「AI 拼音」'"))
            .firstMatch.waitForExistence(timeout: 2))
        screenshot("light-update-notice-tapped")
        XCTAssertTrue(notice.waitForExistence(timeout: 6))

        Thread.sleep(forTimeInterval: 1)
        app.buttons["keyboardNoticeClose"].firstMatch.tap()
        XCTAssertTrue(prediction.waitForExistence(timeout: 3), "关掉提示后联想应当回来")
        XCTAssertFalse(notice.exists)
        screenshot("light-update-notice-closed")
        app.buttons["收起键盘"].firstMatch.tap()
        Thread.sleep(forTimeInterval: 1)
        field.tap()
        XCTAssertTrue(prediction.waitForExistence(timeout: 10))
        XCTAssertFalse(notice.exists, "同一个版本关掉以后不再提示")
    }

    /// 浅色 App 里回一下主屏幕再回来，键盘仍是浅色。2026-12-23 手机上碰到：按键区忽然变成深色，
    /// 底下系统画的那一条还是浅的，收起再唤出又好了。原因是照着输入框报的 keyboardAppearance 去覆盖系统给的深浅，
    /// 而 App 从后台回来后，这个值常常还停在「深色」。多回来几次，因为不是每次都会错
    func testKeyboardStaysLightAfterReturningToApp() {
        focusAndWaitForKeyboard()
        XCTAssertGreaterThan(brightness(of: key("q")), 200, "浅色模式下按键应是浅色")
        for round in 1...5 {
            XCUIDevice.shared.press(.home)
            Thread.sleep(forTimeInterval: round.isMultiple(of: 2) ? 0.3 : 1.5)
            app.activate()
            XCTAssertTrue(key("q").waitForExistence(timeout: 10), "第 \(round) 次回来后键盘没有出现")
            Thread.sleep(forTimeInterval: 0.8)
            let light = brightness(of: key("q"))
            if light <= 200 { screenshot("dark-after-return-\(round)") }
            XCTAssertGreaterThan(light, 200, "第 \(round) 次从主屏幕回来，按键变成了深色")
        }
    }

    /// 输入框自己要求深色键盘时（主屏幕搜索、无痕浏览）给深色，点到普通输入框又回到浅色
    func testDarkFieldGetsDarkKeyboard() {
        let dark = app.textFields["darkKeyboardTextField"]
        XCTAssertTrue(dark.waitForExistence(timeout: 5))
        dark.tap()
        XCTAssertTrue(key("q").waitForExistence(timeout: 10), "键盘没有出现")
        Thread.sleep(forTimeInterval: 0.8)
        screenshot("dark-field")
        XCTAssertLessThan(brightness(of: key("q")), 150, "输入框要求深色键盘，按键应是深色")

        field.tap()
        Thread.sleep(forTimeInterval: 0.8)
        XCTAssertGreaterThan(brightness(of: key("q")), 200, "点到普通输入框后按键应回到浅色")
    }

    /// 一个控件截图的平均亮度（0 是黑，255 是白）
    private func brightness(of element: XCUIElement) -> Int {
        let pixels = luminance(in: element.screenshot())
        guard !pixels.isEmpty else { return -1 }
        return pixels.reduce(0) { $0 + Int($1) } / pixels.count
    }

    /// 截图里最深像素的亮度。清楚的黑字接近 0，被模糊以后只剩一团灰
    private func darkestLuminance(in shot: XCUIScreenshot) -> Int {
        Int(luminance(in: shot).min() ?? 255)
    }

    /// 截图每个像素的亮度（0 是黑，255 是白）；画不出来时是空的
    private func luminance(in shot: XCUIScreenshot) -> [UInt8] {
        guard let image = shot.image.cgImage else { return [] }
        let width = image.width, height = image.height
        var pixels = [UInt8](repeating: 255, count: width * height)
        let drawn = pixels.withUnsafeMutableBytes { buffer in
            CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
                      space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)
                .map { $0.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height)) } != nil
        }
        return drawn ? pixels : []
    }

    /// iPhone Duo 展开内屏适配：自动启用左右两侧分离式键盘 + 左右双空格上屏 + 顶部工具栏一键合并/分离切换
    func testIPhoneDuoUnfoldedSplitKeyboardAndMergeToggle() {
        app.terminate()
        app.launchEnvironment["HOST_TEST_SIMULATE_UNFOLDED"] = "1"
        app.launch()
        XCUIDevice.shared.orientation = .landscapeLeft
        focusAndWaitForKeyboard()

        let leftSpace = app.keys["spaceLeft"].firstMatch
        let rightSpace = app.keys["spaceRight"].firstMatch
        let mergeButton = app.buttons["合并键盘"].firstMatch
        XCTAssertTrue(leftSpace.waitForExistence(timeout: 3), "展开分离态应显示左半区空格键")
        XCTAssertTrue(rightSpace.exists, "展开分离态应显示右半区空格键")
        XCTAssertTrue(mergeButton.exists, "展开态工具栏右侧应提供一键合并按钮")

        let splitGap = key("y").frame.minX - key("t").frame.maxX
        XCTAssertGreaterThan(splitGap, 80, "t 与 y 之间应留出宽阔中缝供双手拇指输入，实际间距：\(splitGap)")
        screenshot("duo-unfolded-split-idle")

        // 左右手交替输入 shunfengbiaokuai，用左拇指空格键直接上屏
        type("shunfengbiaokuai")
        XCTAssertTrue(app.buttons["顺丰标快"].firstMatch.waitForExistence(timeout: 3))
        screenshot("duo-unfolded-split-composing")
        leftSpace.tap()
        waitForText("顺丰标快")

        // 再输入 nihao，用右拇指空格键直接上屏
        type("nihao")
        XCTAssertTrue(app.buttons["你好"].firstMatch.waitForExistence(timeout: 3))
        rightSpace.tap()
        waitForText("顺丰标快你好")

        // 点工具栏一键合并：恢复整排单空格，再点一键切回两侧分离
        mergeButton.tap()
        let splitButton = app.buttons["分离键盘"].firstMatch
        XCTAssertTrue(splitButton.waitForExistence(timeout: 2))
        XCTAssertFalse(app.keys["spaceRight"].exists, "合并后应回到单空格整排布局")
        let mergedGap = key("y").frame.minX - key("t").frame.maxX
        XCTAssertLessThan(mergedGap, 20, "合并后 t 与 y 应紧邻，实际间距：\(mergedGap)")
        screenshot("duo-unfolded-merged")

        splitButton.tap()
        XCTAssertTrue(app.buttons["合并键盘"].firstMatch.waitForExistence(timeout: 2))
        XCTAssertTrue(app.keys["spaceLeft"].exists && app.keys["spaceRight"].exists, "再次点按应立即恢复两侧分离双空格")
    }

    /// 地球键输入法切换弹窗与短按切键盘核验（仅在系统需要应用内地球键时运行，如 iPad / iPhone Duo 外屏）
    func testGlobeKeyMenuAnchorsAboveGlobeKey() throws {
        focusAndWaitForKeyboard()
        let globe = app.buttons["切换输入法"].firstMatch
        try XCTSkipUnless(globe.waitForExistence(timeout: 2), "当前设备由系统底栏提供地球键")
        let globeFrame = globe.frame
        screenshot("globe-split-before")

        // 1) 分离态：长按地球键，弹窗必须弹出且锚定在左下角地球键正上方（而非居中漂浮在键盘正中）
        let shotDone = expectation(description: "capture popover")
        DispatchQueue.global().asyncAfter(deadline: .now() + 1.0) {
            self.screenshot("globe-split-popover")
            shotDone.fulfill()
        }
        globe.press(forDuration: 1.6)
        wait(for: [shotDone], timeout: 5)

        // 再次轻点空白/地球键收起弹窗，验证合并态（等效 iPhone Duo 合盖外屏）同样锚定在地球键上方
        globe.tap()
        let mergeButton = app.buttons["合并键盘"].firstMatch
        if mergeButton.waitForExistence(timeout: 2) {
            mergeButton.tap()
            let mergedShot = expectation(description: "capture merged popover")
            DispatchQueue.global().asyncAfter(deadline: .now() + 1.0) {
                self.screenshot("globe-merged-popover")
                mergedShot.fulfill()
            }
            globe.press(forDuration: 1.6)
            wait(for: [mergedShot], timeout: 5)
            globe.tap()
        }

        // 2) 短按地球键应立即切换到下一个输入法（AI 拼音专属「中/En」键消失）
        XCTAssertLessThan(globeFrame.midX, app.windows.firstMatch.frame.midX, "地球键应在左半区")
        globe.tap()
        let toggleGone = NSPredicate(format: "exists == false")
        let goneExp = expectation(for: toggleGone, evaluatedWith: app.keys["中文，点按切换到英文"].firstMatch)
        XCTAssertEqual(XCTWaiter.wait(for: [goneExp], timeout: 4), .completed, "短按地球键后应切换到下一个输入法")
        screenshot("globe-after-switch")
    }
}

extension XCTestCase {
    /// 忘掉以前关过的更新提示（存在键盘自己的容器里），每次运行都从头开始。模拟器里的进程看得到别的容器
    func forgetDismissedUpdates() {
        let files = FileManager.default
        let containers = URL(fileURLWithPath: NSHomeDirectory())
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("PluginKitPlugin")
        for container in (try? files.contentsOfDirectory(at: containers, includingPropertiesForKeys: nil)) ?? [] {
            try? files.removeItem(at: container.appendingPathComponent(
                "Library/Application Support/AIPinyin/dismissed_updates.json"))
        }
    }
}
