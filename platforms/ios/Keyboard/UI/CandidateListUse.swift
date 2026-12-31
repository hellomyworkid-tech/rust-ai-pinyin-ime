import UIKit

/// 候选列表是不是正被用着：手指按着某一项、正在拖动、还在惯性滚动，或者已经滑开开头在往后看。
/// 这期间到的 AI 结果先压着，不然列表会在手指底下重排、跳回开头。候选栏和展开态的候选面板共用。
final class CandidateListUse {
    private var isPressing = false
    private var isScrolling = false
    private var reported = false
    /// 正在画界面，这时变了也先不通知
    private var isRestarting = false
    private let isAwayFromStart: () -> Bool
    private let report: (Bool) -> Void

    init(isAwayFromStart: @escaping () -> Bool, report: @escaping (Bool) -> Void) {
        self.isAwayFromStart = isAwayFromStart
        self.report = report
    }

    func press() {
        isPressing = true
        update()
    }

    func release() {
        isPressing = false
        update()
    }

    /// 触摸被取消：多半是要变成拖动了，下一拍才知道。先松开的话，压着的结果会抢在拖动之前放出来
    func releaseLater() {
        DispatchQueue.main.async { [weak self] in self?.release() }
    }

    func beginScrolling() {
        isScrolling = true
        update()
    }

    func endScrolling() {
        isScrolling = false
        update()
    }

    /// 换了一批候选：滚回开头。还在惯性滚动的当场停下，不然会接着滑走，最前面的几个候选就看不见了
    func restart(_ scrollView: UIScrollView) {
        // 停下惯性时系统马上会报「滚完了」
        isRestarting = true
        scrollView.setContentOffset(.zero, animated: false)
        isRestarting = false
        reset(stillDragging: scrollView.isTracking && scrollView.isDragging)
    }

    /// 滚回了开头，或者列表收起来了。这时正在画界面，晚一拍再通知，免得画到一半又从头画
    func reset(stillDragging: Bool = false) {
        isPressing = false
        isScrolling = stillDragging
        guard reported else { return }
        DispatchQueue.main.async { [weak self] in self?.update() }
    }

    private func update() {
        guard !isRestarting else { return }
        let inUse = isPressing || isScrolling || isAwayFromStart()
        guard inUse != reported else { return }
        reported = inUse
        report(inUse)
    }
}
