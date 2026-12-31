import UIKit
import XCTest

/// 键盘新出现时，画出来的第一帧就要按设置来。先按默认设置画、读完再换的话，关掉上划、用九宫格或双拼的人会看到别的键帽闪一下，
/// 换键时正按着的那一下也会作废
final class FirstFrameTests: XCTestCase {
    /// 键盘自己容器里的设置文件。这里的“容器”是测试进程自己的，和真正的键盘不是同一个
    private var settingsURL: URL!
    /// 模拟器里的测试进程看得到 App 真正的共享设置，界面测试和手动试用留下的都在里面：先挪开，测完放回
    private var sharedSettings: Data?

    override func setUpWithError() throws {
        try super.setUpWithError()
        settingsURL = try XCTUnwrap(EngineFactory.keyboardSettingsURL)
        try? FileManager.default.removeItem(at: settingsURL)
        if let shared = AppGroup.settingsURL {
            sharedSettings = try? Data(contentsOf: shared)
            try? FileManager.default.removeItem(at: shared)
        }
    }

    override func tearDown() {
        try? FileManager.default.removeItem(at: settingsURL)
        if let shared = AppGroup.settingsURL {
            try? FileManager.default.removeItem(at: shared)
            try? sharedSettings?.write(to: shared, options: .atomic)
        }
        super.tearDown()
    }

    /// 键区里由设置决定的几样，默认值就是默认设置的样子
    private struct Look: Equatable {
        var swipeUpSymbols = true
        var nineKey = false
        var shuangpin: IMESettings.ShuangpinScheme?
        var deleteGestures = true
    }

    private func save(_ change: (inout IMESettings) -> Void) {
        var settings = IMESettings()
        change(&settings)
        settings.saveFromKeyboard(sharedURL: nil, overrideURL: settingsURL)
    }

    /// 刚建好、排布过一遍的键盘。系统也是先排布一遍，再 viewWillAppear
    private func newKeyboard() -> KeyboardViewController {
        let controller = KeyboardViewController()
        controller.loadViewIfNeeded()
        controller.view.frame = CGRect(x: 0, y: 0, width: 390, height: 260)
        controller.view.layoutIfNeeded()
        return controller
    }

    private func root(of controller: KeyboardViewController) throws -> KeyboardRootView {
        try XCTUnwrap(controller.view as? KeyboardRootView)
    }

    private func look(of controller: KeyboardViewController) throws -> Look {
        let keyboard = try root(of: controller).keyboard
        XCTAssertTrue(keyboard.isConfigured)
        return Look(swipeUpSymbols: keyboard.config.swipeUpSymbols,
                    nineKey: keyboard.config.nineKey,
                    shuangpin: keyboard.config.shuangpin,
                    deleteGestures: keyboard.config.deleteGestures)
    }

    func testKeysFollowTheSettingsFromTheStart() throws {
        let cases: [(name: String, change: (inout IMESettings) -> Void, look: Look)] = [
            ("默认", { _ in }, Look()),
            ("关掉上划", { $0.swipeUpSymbols = false }, Look(swipeUpSymbols: false)),
            ("九宫格", { $0.keyboardLayout = .nineKey }, Look(nineKey: true)),
            ("双拼", { $0.shuangpin = true }, Look(shuangpin: .xiaohe)),
            ("双拼，键帽上不标", { $0.shuangpin = true; $0.shuangpinHints = false }, Look()),
            ("关掉删除键手势", { $0.deleteKeyGestures = false }, Look(deleteGestures: false)),
        ]
        for item in cases {
            save(item.change)
            let controller = newKeyboard()
            XCTAssertEqual(try look(of: controller), item.look, "\(item.name)：第一次建的键就要对，不能建好默认的再换")
            controller.viewWillAppear(false)
            controller.view.layoutIfNeeded()
            XCTAssertEqual(try look(of: controller), item.look, "\(item.name)：出现时")
        }
    }

    /// 键盘收起以后在 App 里改了设置，同一个键盘再出现时照新的画，哪怕引擎还没建过
    func testReappearingFollowsChangedSettings() throws {
        save { _ in }
        let controller = newKeyboard()
        controller.viewWillAppear(false)
        XCTAssertEqual(try look(of: controller), Look())
        controller.viewWillDisappear(false)
        save { $0.swipeUpSymbols = false }
        controller.viewWillAppear(false)
        XCTAssertEqual(try look(of: controller), Look(swipeUpSymbols: false))
    }

    /// 打开了「空闲态显示下一词联想」：引擎建好以前顶栏先不放词，那时只有固定的几个，马上又会换掉
    func testNoPlaceholderWordsBeforeTheEngineIsReady() throws {
        save { $0.portraitIdleNextWordBar = true }
        let controller = newKeyboard()
        controller.viewWillAppear(false)
        controller.view.layoutIfNeeded()
        let words = try root(of: controller).toolbar.subviews.first { $0.accessibilityIdentifier == "idlePredictionScroll" }
        XCTAssertTrue(words?.isHidden ?? true)
    }
}
