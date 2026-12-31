import UIKit
import XCTest

/// 看候选、选候选前后的触摸：列表正被用着时压住 AI 结果，选完词以后紧跟着的一下不算，输入中打开的符号面板不变高
@MainActor
final class CandidateListUseTests: XCTestCase {
    private final class BarHost: CandidateBarDelegate {
        var events: [String] = []
        func candidateBar(_ bar: CandidateBarView, didSelect index: Int) { events.append("选\(index)") }
        func candidateBar(_ bar: CandidateBarView, isTouching: Bool) { events.append(isTouching ? "用着" : "用完") }
        func candidateBarNeedsMore(_ bar: CandidateBarView) {}
        func candidateBarDidToggleExpand(_ bar: CandidateBarView) {}
        func take() -> [String] {
            defer { events = [] }
            return events
        }
    }

    private final class PanelHost: T9CandidatePanelDelegate {
        var touching: [Bool] = []
        var idleWords: [String] = []
        func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectCandidateAt index: Int) {}
        func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectIdleWord word: String) { idleWords.append(word) }
        func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectSyllable syllable: IMET9Syllable) {}
        func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingCandidate: Bool) { touching.append(isTouchingCandidate) }
        func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingIdleWord: Bool) {}
        func t9CandidatePanelNeedsMoreCandidates(_ panel: T9CandidatePanelView) {}
        func t9CandidatePanelDidTouchDown(_ panel: T9CandidatePanelView) {}
    }

    private func candidates(_ prefix: String, count: Int = 12) -> [IMECandidate] {
        (0..<count).map { IMECandidate(text: "\(prefix)候选词\($0)", preedit: "", consumedLen: 1, tag: "", aiBoosted: false) }
    }

    private func nextTurn() {
        let done = expectation(description: "下一拍")
        DispatchQueue.main.async { done.fulfill() }
        wait(for: [done], timeout: 1)
    }

    private func makeBar(_ host: BarHost) throws -> (bar: CandidateBarView, scroll: UIScrollView, cells: [CandidateCell]) {
        let bar = CandidateBarView(frame: CGRect(x: 0, y: 0, width: 390, height: 44))
        bar.delegate = host
        bar.show(candidates("甲"), batch: 1, hasMore: false, landscape: false)
        bar.layoutIfNeeded()
        let scroll = try XCTUnwrap(bar.subviews.compactMap { $0 as? UIScrollView }.first)
        return (bar, scroll, scroll.subviews.compactMap { $0 as? CandidateCell }.sorted { $0.index < $1.index })
    }

    /// 单元测试里没有 UIApplication，sendActions 不会调用 addTarget 登记的方法：自己照着登记表调
    private func send(_ event: UIControl.Event, to control: UIControl) {
        var sent = 0
        for target in control.allTargets {
            for name in control.actions(forTarget: target, forControlEvent: event) ?? [] {
                _ = (target as AnyObject).perform(Selector(name), with: control)
                sent += 1
            }
        }
        XCTAssertGreaterThan(sent, 0)
    }

    // MARK: - 候选栏

    func testTappingACandidateSelectsBeforeReleasing() throws {
        let host = BarHost()
        let (bar, _, cells) = try makeBar(host)
        withExtendedLifetime(bar) {
            send(.touchDown, to: cells[1])
            XCTAssertEqual(host.take(), ["用着"])
            send(.touchUpInside, to: cells[1])
            XCTAssertEqual(host.take(), ["选1", "用完"], "先选词，再放开压着的 AI 结果")
        }
    }

    /// 从候选上开始拖：触摸先被取消，再变成拖动。中间不能松开，停在别处看的时候也不能松开，滚回开头才算用完
    func testBrowsingTheBarHoldsUntilItIsBackAtTheStart() throws {
        let host = BarHost()
        let (bar, scroll, cells) = try makeBar(host)
        send(.touchDown, to: cells[0])
        XCTAssertEqual(host.take(), ["用着"])
        send(.touchCancel, to: cells[0])
        bar.scrollViewWillBeginDragging(scroll)
        nextTurn()
        XCTAssertEqual(host.take(), [])

        scroll.contentOffset.x = 300
        bar.scrollViewDidEndDragging(scroll, willDecelerate: true)
        nextTurn()
        XCTAssertEqual(host.take(), [], "还在惯性滚动")
        bar.scrollViewDidEndDecelerating(scroll)
        XCTAssertEqual(host.take(), [], "停在后面看候选")

        bar.scrollViewWillBeginDragging(scroll)
        scroll.contentOffset.x = 0
        bar.scrollViewDidEndDragging(scroll, willDecelerate: false)
        XCTAssertEqual(host.take(), ["用完"])
    }

    /// 接着打字换了一批候选、滚回了开头，或者候选栏收起来了：不再压着
    func testNewCandidatesAndHidingReleaseTheBar() throws {
        let host = BarHost()
        let (bar, scroll, cells) = try makeBar(host)
        func browse() {
            bar.scrollViewWillBeginDragging(scroll)
            scroll.contentOffset.x = 300
            bar.scrollViewDidEndDragging(scroll, willDecelerate: false)
            XCTAssertEqual(host.take(), ["用着"])
        }
        browse()
        bar.show(candidates("乙"), batch: 2, hasMore: false, landscape: false)
        XCTAssertEqual(host.take(), [], "正在画界面，晚一拍再说")
        nextTurn()
        XCTAssertEqual(host.take(), ["用完"])
        XCTAssertEqual(scroll.contentOffset.x, 0)

        browse()
        bar.isHidden = true
        nextTurn()
        XCTAssertEqual(host.take(), ["用完"])

        bar.isHidden = false
        send(.touchDown, to: cells[0])
        XCTAssertEqual(host.take(), ["用着"])
        bar.isHidden = true
        nextTurn()
        XCTAssertEqual(host.take(), ["用完"], "手指还按着，候选栏就没了")
        // 晚到的抬手不再多报一次
        send(.touchCancel, to: cells[0])
        nextTurn()
        XCTAssertEqual(host.take(), [])
    }

    /// 甩了一下候选栏，没等停就接着打字：惯性当场停下、回到开头，这一键的 AI 结果不能一直压着。
    /// 惯性滚动时系统的 isDragging 也是 true，停下时会马上报「滚完了」，照着它做一个假的
    func testNewCandidatesStopTheFling() {
        final class Fling: UIScrollView {
            var fingerIsDown = false, isMoving = false
            override var isTracking: Bool { fingerIsDown }
            override var isDragging: Bool { isMoving }
            override func setContentOffset(_ offset: CGPoint, animated: Bool) {
                super.setContentOffset(offset, animated: animated)
                guard isMoving, !fingerIsDown else { return }
                isMoving = false
                delegate?.scrollViewDidEndDecelerating?(self)
            }
        }
        for fingerIsDown in [false, true] {
            let host = BarHost(), list = Fling()
            let bar = CandidateBarView(frame: CGRect(x: 0, y: 0, width: 390, height: 44), scrollView: list)
            bar.delegate = host
            bar.show(candidates("甲"), batch: 1, hasMore: false, landscape: false)
            bar.layoutIfNeeded()
            list.fingerIsDown = fingerIsDown
            list.isMoving = true
            bar.scrollViewWillBeginDragging(list)
            list.contentOffset.x = 300
            XCTAssertEqual(host.take(), ["用着"])

            bar.show(candidates("甲"), batch: 2, hasMore: false, landscape: false)
            XCTAssertEqual(list.contentOffset.x, 0)
            XCTAssertEqual(host.take(), [], "正在画界面，晚一拍再说")
            nextTurn()
            XCTAssertEqual(host.take(), fingerIsDown ? [] : ["用完"], "手指还拖着的，等它抬起")
        }
    }

    /// 看着后面的候选时：换了一批就从头看，哪怕第一项和一共几个都没变；往后加载、AI 把后面的重排了，还停在原处
    func testOnlyANewBatchStartsOver() throws {
        let short = candidates("甲", count: 20), long = candidates("甲", count: 40)
        var reordered = long
        reordered.swapAt(3, 9)

        let bar = CandidateBarView(frame: CGRect(x: 0, y: 0, width: 390, height: 44))
        bar.show(short, batch: 1, hasMore: true, landscape: false)
        bar.layoutIfNeeded()
        let strip = try XCTUnwrap(bar.subviews.compactMap { $0 as? UIScrollView }.first)

        let grid = CandidateGridView(frame: CGRect(x: 0, y: 0, width: 390, height: 120))
        grid.show(short, batch: 1, hasMore: true, landscape: false)
        grid.layoutIfNeeded()
        let gridList = try XCTUnwrap(grid.subviews.compactMap { $0 as? UICollectionView }.first)

        let panel = T9CandidatePanelView(frame: CGRect(x: 0, y: 0, width: 320, height: 120))
        panel.apply(.composing(candidates: short, batch: 1, hasMore: true, syllables: []), landscape: false)
        panel.layoutIfNeeded()
        let panelList = try XCTUnwrap(panel.subviews.compactMap { $0 as? UICollectionView }.first)

        func show(_ list: [IMECandidate], batch: Int) -> [CGPoint] {
            bar.show(list, batch: batch, hasMore: false, landscape: false)
            grid.show(list, batch: batch, hasMore: false, landscape: false)
            panel.apply(.composing(candidates: list, batch: batch, hasMore: false, syllables: []), landscape: false)
            [bar, grid, panel].forEach { $0.layoutIfNeeded() }
            return [strip, gridList, panelList].map(\.contentOffset)
        }
        let away = [CGPoint(x: 300, y: 0), CGPoint(x: 0, y: 80), CGPoint(x: 0, y: 80)]
        func browse() { zip([strip, gridList, panelList], away).forEach { $0.contentOffset = $1 } }

        browse()
        XCTAssertEqual(show(long, batch: 1), away, "往后加载")
        XCTAssertEqual(show(reordered, batch: 1), away, "AI 重排了后面的")
        XCTAssertEqual(show(reordered, batch: 2), [.zero, .zero, .zero], "接着打了一个键，候选碰巧一样")
        browse()
        XCTAssertEqual(show(candidates("乙", count: 40), batch: 2), [.zero, .zero, .zero], "AI 换了首选")
    }

    /// 压着的 AI 结果真的不会在滚动时换掉候选
    func testAIResultWaitsWhileTheBarIsBrowsed() throws {
        final class Bridge: CandidateBarDelegate {
            let input: InputController
            init(_ input: InputController) { self.input = input }
            func candidateBar(_ bar: CandidateBarView, didSelect index: Int) { input.selectCandidate(at: index) }
            func candidateBar(_ bar: CandidateBarView, isTouching: Bool) { input.isTouchingCandidate = isTouching }
            func candidateBarNeedsMore(_ bar: CandidateBarView) {}
            func candidateBarDidToggleExpand(_ bar: CandidateBarView) {}
        }
        let engine = RecordingEngine()
        engine.candidateCount = 9
        let input = InputController(makeEngine: { engine })
        input.output = RecordingTextOutput()
        input.apply(IMESettings())
        input.typeLetter("n")
        let bar = CandidateBarView(frame: CGRect(x: 0, y: 0, width: 200, height: 44))
        let bridge = Bridge(input)
        bar.delegate = bridge
        bar.show(input.view.visibleCandidates, batch: input.candidateBatch, hasMore: false, landscape: false)
        bar.layoutIfNeeded()
        let scroll = try XCTUnwrap(bar.subviews.compactMap { $0 as? UIScrollView }.first)

        bar.scrollViewWillBeginDragging(scroll)
        scroll.contentOffset.x = 120
        engine.fireAsyncUpdate()
        XCTAssertEqual(engine.count(.refreshAfterAI), 0)
        bar.scrollViewDidEndDragging(scroll, willDecelerate: false)
        XCTAssertEqual(engine.count(.refreshAfterAI), 0, "停下来看的时候也不换")
        bar.scrollViewWillBeginDragging(scroll)
        scroll.contentOffset.x = 0
        bar.scrollViewDidEndDragging(scroll, willDecelerate: false)
        XCTAssertEqual(engine.count(.refreshAfterAI), 1)
    }

    // MARK: - 展开态的候选面板

    func testUnfoldedPanelHoldsWhileBrowsed() throws {
        let host = PanelHost()
        let panel = T9CandidatePanelView(frame: CGRect(x: 0, y: 0, width: 320, height: 180))
        panel.delegate = host
        panel.apply(.composing(candidates: candidates("甲", count: 60), batch: 1, hasMore: false, syllables: []), landscape: false)
        panel.layoutIfNeeded()
        let grid = try XCTUnwrap(panel.subviews.compactMap { $0 as? UICollectionView }.first)
        panel.scrollViewWillBeginDragging(grid)
        grid.contentOffset.y = 100
        panel.scrollViewDidEndDragging(grid, willDecelerate: false)
        XCTAssertEqual(host.touching, [true])

        panel.apply(.composing(candidates: candidates("甲", count: 60), batch: 2, hasMore: false, syllables: []), landscape: false)
        nextTurn()
        XCTAssertEqual(host.touching, [true, false], "点了左边的音节，或者接着打字：换了一批")

        panel.collectionView(grid, didHighlightItemAt: IndexPath(item: 0, section: 0))
        panel.apply(.idle(words: ["今天"]), landscape: false)
        nextTurn()
        XCTAssertEqual(host.touching, [true, false, true, false], "输入结束，候选换成了联想词")
    }

    // MARK: - 选完词以后紧跟着的一下

    private func control(at point: CGPoint, in view: UIView) -> String? {
        var hit = view.hitTest(point, with: nil)
        while let current = hit, !(current is UIControl) { hit = current.superview }
        return hit.map { $0.accessibilityLabel ?? $0.accessibilityIdentifier ?? "\(type(of: $0))" }
    }

    func testToolbarIgnoresTheTapRightAfterAPick() {
        let toolbar = IdleToolbarView(frame: CGRect(x: 0, y: 0, width: 390, height: 50))
        toolbar.setIdlePredictions(["天气", "晚上", "明天"])
        toolbar.layoutIfNeeded()
        let points = [CGPoint(x: 24, y: 25), CGPoint(x: 110, y: 25), CGPoint(x: 366, y: 25)]
        let before = points.map { control(at: $0, in: toolbar) }
        XCTAssertFalse(before.contains(nil), "\(before)")

        toolbar.ignoreTouchesAfterPick()
        for point in points {
            XCTAssertTrue(toolbar.hitTest(point, with: nil) === toolbar, "这一下留在工具条上，不漏给后面的键盘")
        }
        RunLoop.main.run(until: Date(timeIntervalSinceNow: IdleToolbarView.touchLockout + 0.05))
        XCTAssertEqual(points.map { control(at: $0, in: toolbar) }, before)
    }

    func testUnfoldedPanelIgnoresTheTapRightAfterAPick() throws {
        let panel = T9CandidatePanelView(frame: CGRect(x: 0, y: 0, width: 320, height: 180))
        panel.apply(.idle(words: ["今天", "明天", "天气"]), landscape: false)
        panel.layoutIfNeeded()
        let point = CGPoint(x: 90, y: 20)
        XCTAssertFalse(panel.hitTest(point, with: nil) === panel)
        panel.ignoreTouchesAfterPick()
        XCTAssertTrue(panel.hitTest(point, with: nil) === panel)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: IdleToolbarView.touchLockout + 0.05))
        XCTAssertFalse(panel.hitTest(point, with: nil) === panel)
    }

    // MARK: - 符号面板

    /// 输入中打开符号面板、锁定后连点：第一个符号结束输入，面板的大小和位置都不能变
    func testSymbolPanelKeepsItsSizeWhenTheCompositionEnds() {
        let root = KeyboardRootView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
        root.isComposing = true
        root.layoutIfNeeded()
        root.isSymbolPanelVisible = true
        root.layoutIfNeeded()
        let opened = root.symbolPanel.frame
        XCTAssertEqual(opened, root.keyboard.frame, "输入中只盖住按键区，候选栏还在")
        XCTAssertTrue(root.toolbar.isHidden)

        root.isComposing = false
        root.layoutIfNeeded()
        XCTAssertEqual(root.symbolPanel.frame, opened)
        XCTAssertFalse(root.toolbar.isHidden, "候选栏的位置换成工具条，不留空白")

        // 收起来再打开：这次没在输入，连顶栏一起盖住
        root.isSymbolPanelVisible = false
        root.isSymbolPanelVisible = true
        root.layoutIfNeeded()
        XCTAssertEqual(root.symbolPanel.frame, root.bounds)
        XCTAssertTrue(root.toolbar.isHidden)

        // 这时开始输入（外接键盘或恢复未完成的拼音），候选栏要露出来
        root.isComposing = true
        root.layoutIfNeeded()
        XCTAssertEqual(root.symbolPanel.frame, root.keyboard.frame)
    }
}
