import QuartzCore
import UIKit

enum QuickSettingsToggle: CaseIterable {
    case splitKeyboard
    case idlePrediction
    case cloudRerank
    case emoji
    case typoCorrection
    case keyClickSound
    case haptics
    /// 按住按键时键上方的放大气泡（按键气泡提示）
    case keyPreview
    /// 候选样式：经典候选栏 / 星语整句词块，点一下循环切换
    case candidateStyle
    /// 短词备选常显：关掉后恢复原来的候选栏，点候选再按空格
    case inlineAlternatives
    /// 星语词块 / 备选是否显示模型概率（置信度百分比）
    case candidateProbability
    /// 中文标点成对符号自动补全（引号/括号补出一对、光标居中；选中文本时包裹选区）
    case pairedSymbols
    /// 音节栏显示拼音编码（关掉是显示输入编码）。只在双拼下显示，全拼下两者相同
    case syllablePinyin
    /// 空格弧形上滑扇形菜单
    case spaceArcFan
    /// 内存读数（调试用）：打开后空格键右下角显示键盘的内存占用 / 额度
    case memoryReadout
    /// 工具栏左上角快捷设置（齿轮）键是否显示
    case toolbarQuickSettings
    /// 工具栏剪贴板键是否显示
    case toolbarClipboard
    /// 工具栏常用语键是否显示
    case toolbarPhrase
    /// 工具栏语音输入键是否显示
    case toolbarVoice
}

/// 快捷设置的顶部分类胶囊标签。每类独占一组磁贴，≤ 8 格、4 列 2 行一屏放下。
enum QuickSettingsCategory: CaseIterable {
    case common
    case candidate
    case keyboard
    case toolbar
    case data

    var title: String {
        switch self {
        case .common: return "常用"
        case .candidate: return "候选"
        case .keyboard: return "键盘"
        case .toolbar: return "工具栏"
        case .data: return "数据"
        }
    }
}

protocol QuickSettingsPanelDelegate: AnyObject {
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectAIMode mode: IMESettings.AIMode)
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectKeyboardLayout layout: IMESettings.KeyboardLayoutMode)
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didToggle item: QuickSettingsToggle)
    func quickSettingsPanelDidTapScheme(_ panel: QuickSettingsPanelView)
    func quickSettingsPanelDidTapOpenApp(_ panel: QuickSettingsPanelView)
    /// 用户点了两次「清空记忆」确认：清空全部个人记忆（系统词库不受影响）
    func quickSettingsPanelDidTapClearMemory(_ panel: QuickSettingsPanelView)
    func quickSettingsPanelDidTouchDownLink(_ panel: QuickSettingsPanelView)
    /// 星语 Nova 掉线后手动重启模型
    func quickSettingsPanelDidTapRestartModel(_ panel: QuickSettingsPanelView)
    /// 循环切换 tree_lm 前缀树节点上限挡位（切挡会按新 cap 重载模型）
    func quickSettingsPanelDidTapNovaTreeCap(_ panel: QuickSettingsPanelView)
    /// 打开「添加词条」录入栏（手动添加带大小写的英文词 / 自定义中文词）
    func quickSettingsPanelDidTapAddUserWord(_ panel: QuickSettingsPanelView)
    /// 打开「词条管理」面板（查看 / 删除手动添加的词条）
    func quickSettingsPanelDidTapManageUserWords(_ panel: QuickSettingsPanelView)
    /// 进入字母键上下滑设置模式（键盘侧配置，写入键盘容器持久化）
    func quickSettingsPanelDidTapLetterSwipe(_ panel: QuickSettingsPanelView)
    /// 进入「同步数据」页面（WebDAV 同步设置 / 常用语 / 剪贴板 / 用户词）
    func quickSettingsPanelDidTapSync(_ panel: QuickSettingsPanelView)
    /// 候选设置页里调整了候选词 / 编码字号（调用方负责保存并刷新键盘）
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeCandidateFontSize candidateFontSize: Int,
                            syllableFontSize: Int)
    /// 打开候选设置子页面
    func quickSettingsPanelDidOpenCandidateSettings(_ panel: QuickSettingsPanelView)
    /// 候选设置子页面点「完成」返回网格
    func quickSettingsPanelDidFinishCandidateSettings(_ panel: QuickSettingsPanelView)
    /// 星语内联数量页里调整了单字 / 双字 / 三字 / 四字词的首选 + 备选合计数量
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeNovaInlineSingle single: Int,
                            double: Int,
                            triple: Int,
                            quad: Int)
    /// 打开星语内联数量子页面
    func quickSettingsPanelDidOpenNovaInlineSettings(_ panel: QuickSettingsPanelView)
    /// 星语内联数量子页面点「完成」返回网格
    func quickSettingsPanelDidFinishNovaInlineSettings(_ panel: QuickSettingsPanelView)
    /// 扇形菜单页里改了十格动作表 / 底色不透明度（调用方负责保存并刷新键盘）
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeSpaceArcFanActions actions: [IMESettings.SwipeAction],
                            backgroundPercent: Int)
    /// 打开扇形菜单设置子页面
    func quickSettingsPanelDidOpenSpaceArcFanSettings(_ panel: QuickSettingsPanelView)
    /// 扇形菜单设置子页面点「完成」返回网格
    func quickSettingsPanelDidFinishSpaceArcFanSettings(_ panel: QuickSettingsPanelView)
}

extension QuickSettingsPanelDelegate {
    func quickSettingsPanelDidTapRestartModel(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidTapNovaTreeCap(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidTapAddUserWord(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidTapManageUserWords(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidTapLetterSwipe(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidTapSync(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeCandidateFontSize candidateFontSize: Int,
                            syllableFontSize: Int) {}
    func quickSettingsPanelDidOpenCandidateSettings(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidFinishCandidateSettings(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeNovaInlineSingle single: Int,
                            double: Int,
                            triple: Int,
                            quad: Int) {}
    func quickSettingsPanelDidOpenNovaInlineSettings(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidFinishNovaInlineSettings(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeSpaceArcFanActions actions: [IMESettings.SwipeAction],
                            backgroundPercent: Int) {}
    func quickSettingsPanelDidOpenSpaceArcFanSettings(_ panel: QuickSettingsPanelView) {}
    func quickSettingsPanelDidFinishSpaceArcFanSettings(_ panel: QuickSettingsPanelView) {}
}

/// 点击工具栏齿轮后，在按键区原位展开的快捷配置面板（不改变键盘高度、不跳出宿主应用）。
///
/// 版式是**顶部一行分类胶囊标签 + 4 列磁贴网格**：按「常用 / 候选 / 键盘 / 工具栏 / 数据」
/// 分类直达，每类 ≤ 8 格、一屏放得下，不再需要横向翻页和页码点。
/// 一格只有「图标 + 一行标题」，所有项都是同一尺寸的磁贴。
///
/// 为什么去掉副标题：原来每格是「图标 + 标题 + 一行说明」，格子高到一屏只排得下两行，
/// 而说明里大半是「已开启 / 已关闭」这种颜色已经说清楚的话。去掉之后空间留给分类标签，
/// 一格只回答「这是什么、开没开」。
final class QuickSettingsPanelView: UIView,
                                    CandidateSettingsViewDelegate, NovaInlineSettingsViewDelegate,
                                    SpaceArcFanSettingsViewDelegate {
    struct State: Equatable {
        var settings = IMESettings()
        var hasFullAccess = false
        var appleAvailable = false
        var localModelSubtitle = "未下载"
        var hasDownloadedLocalModel = false
        var landscape = false
        var isUnfolded = false
        /// 内存读数开着没（`showsMemoryUsage` 不在 IMESettings 里，单独带进来）
        var showsMemoryUsage = false
    }

    /// 面板上的一格
    private enum Item {
        case mode(IMESettings.AIMode)
        case scheme
        case keyboardLayout
        case toggle(QuickSettingsToggle)
        case restartModel
        case novaTreeCap
        case letterSwipe
        case candidateSettings
        case novaInlineSettings
        case spaceArcFanSettings
        case addUserWord
        case manageUserWords
        case syncData
        case clearMemory
        case openApp
    }

    weak var delegate: QuickSettingsPanelDelegate?

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    /// 顶部分类胶囊标签栏
    private let categoryBar = UIView()
    private let categoryDivider = UIView()
    private var categoryTabs: [QuickSettingsCategory: CategoryTabButton] = [:]
    private var activeCategory: QuickSettingsCategory = .common
    /// 当前分类的磁贴网格容器（每类 ≤ 8 格、一屏放得下，不需要横向翻页）
    private let gridView = UIView()
    private var tiles: [String: ToggleTileButton] = [:]
    /// 面板内的子页面：点「候选设置」/「内联数量」磁贴后在原面板范围内切换显示，键盘高度不变
    private enum Subpage: Equatable {
        case candidateSettings
        case novaInlineSettings
        case spaceArcFanSettings
    }
    private let candidateSettingsView = CandidateSettingsView()
    private let novaInlineSettingsView = NovaInlineSettingsView()
    private let spaceArcFanSettingsView = SpaceArcFanSettingsView()
    private var activeSubpage: Subpage?

    /// 第一次点「清空记忆」的时刻；3 秒内再点一次才真的清空
    private var clearMemoryArmedAt: CFTimeInterval = 0
    /// 刚清空的时刻：面板每次 render 都会重新 configure，靠它把「已清空」多显示几秒
    private var clearMemoryClearedAt: CFTimeInterval = 0
    /// 3 秒后把「再点一次」变回「清空记忆」：一格只有一行字，停在「再点一次」会看不懂
    private var clearMemoryResetWork: DispatchWorkItem?

    private static let settingsURL = URL(string: "aipinyin://settings")!
    private static let aiURL = URL(string: "aipinyin://ai")!

    private var openAppLinkHost: AuxLinkHostControlling?
    private var localModelLinkHost: AuxLinkHostControlling?
    private var linksInteractive = false

    private var state = State()

    /// 每行 4 格
    private static let columns = 4
    private static let tabGap: CGFloat = 6

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        categoryDivider.backgroundColor = KeyboardTheme.separator
        addSubview(categoryDivider)
        for category in QuickSettingsCategory.allCases {
            let tab = CategoryTabButton()
            tab.addAction(UIAction { [weak self] _ in self?.selectCategory(category) }, for: .touchUpInside)
            categoryTabs[category] = tab
            categoryBar.addSubview(tab)
        }
        addSubview(categoryBar)
        addSubview(gridView)

        candidateSettingsView.isHidden = true
        candidateSettingsView.delegate = self
        addSubview(candidateSettingsView)
        novaInlineSettingsView.isHidden = true
        novaInlineSettingsView.delegate = self
        addSubview(novaInlineSettingsView)
        spaceArcFanSettingsView.isHidden = true
        spaceArcFanSettingsView.delegate = self
        addSubview(spaceArcFanSettingsView)

        apply(state)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit { clearMemoryResetWork?.cancel() }

    // MARK: - 链接宿主（跳到主 App）

    /// 按需从 `AIPinyinAux.framework` 挂载原生 SwiftUI `Link` 子控制器：
    /// 仅在用户主动点开设置面板时才触发加载 `SwiftUI.framework`，正常呼出键盘全程零 SwiftUI 初始化开销。
    func installLinkHosts(in parent: UIViewController) {
        guard openAppLinkHost == nil, let bridge = AuxBridgeLoader.shared() else { return }
        let params = makeOpenAppLinkParams(for: state)
        let host = bridge.makeLinkHost(
            destination: Self.settingsURL,
            isInteractive: linksInteractive,
            accessibilityLabel: params.label,
            accessibilityValue: params.value,
            onPressChanged: params.onPressChanged
        )
        let vc = host.viewController
        parent.addChild(vc)
        addSubview(vc.view)
        vc.didMove(toParent: parent)
        openAppLinkHost = host

        // 本地模型卡未下载时盖一层 SwiftUI Link，点它跳到 App 的 AI 页下载模型
        let localParams = makeLocalModelLinkParams(for: state)
        let localHost = bridge.makeLinkHost(
            destination: Self.aiURL,
            isInteractive: linksInteractive,
            accessibilityLabel: localParams.label,
            accessibilityValue: localParams.value,
            onPressChanged: localParams.onPressChanged
        )
        let localVC = localHost.viewController
        parent.addChild(localVC)
        addSubview(localVC.view)
        localVC.didMove(toParent: parent)
        localModelLinkHost = localHost

        syncLinkHost()
        setNeedsLayout()
    }

    /// 内存警告释放隐藏面板时，完整解除 SwiftUI 子控制器绑定
    func removeLinkHosts() {
        for host in [openAppLinkHost, localModelLinkHost].compactMap({ $0 }) {
            let vc = host.viewController
            vc.willMove(toParent: nil)
            vc.view.removeFromSuperview()
            vc.removeFromParent()
        }
        openAppLinkHost = nil
        localModelLinkHost = nil
    }

    func setLinksInteractive(_ interactive: Bool) {
        guard linksInteractive != interactive else { return }
        linksInteractive = interactive
        if !interactive {
            tiles[itemKey(.openApp)]?.isLinkHighlighted = false
            tiles[itemKey(.mode(.local))]?.isLinkHighlighted = false
        }
        syncLinkHost()
    }

    private func syncLinkHost() {
        let canOpenSettings = state.hasFullAccess
        tiles[itemKey(.openApp)]?.isAccessibilityElement = !canOpenSettings
        if !canOpenSettings { tiles[itemKey(.openApp)]?.isLinkHighlighted = false }
        guard let host = openAppLinkHost else { return }
        host.viewController.view.isHidden = !canOpenSettings
        let params = makeOpenAppLinkParams(for: state)
        host.update(
            destination: Self.settingsURL,
            isInteractive: linksInteractive,
            accessibilityLabel: params.label,
            accessibilityValue: params.value,
            onPressChanged: params.onPressChanged
        )

        // 本地模型未下载时，磁贴上的 Link 才可见（有完全访问才能跳 App 下载）
        let canOpenAIDownload = state.hasFullAccess && !state.hasDownloadedLocalModel
        let localTile = tiles[itemKey(.mode(.local))]
        localTile?.isAccessibilityElement = !canOpenAIDownload
        if !canOpenAIDownload { localTile?.isLinkHighlighted = false }
        guard let localHost = localModelLinkHost else { return }
        localHost.viewController.view.isHidden = !canOpenAIDownload
        let localParams = makeLocalModelLinkParams(for: state)
        localHost.update(
            destination: Self.aiURL,
            isInteractive: linksInteractive,
            accessibilityLabel: localParams.label,
            accessibilityValue: localParams.value,
            onPressChanged: localParams.onPressChanged
        )
        if activeSubpage != nil {
            openAppLinkHost?.viewController.view.isHidden = true
            localModelLinkHost?.viewController.view.isHidden = true
        }
    }

    private func makeLocalModelLinkParams(for state: State) -> (label: String, value: String, onPressChanged: (Bool) -> Void) {
        (
            label: "本地模型",
            value: state.localModelSubtitle,
            onPressChanged: { [weak self] pressed in
                guard let self else { return }
                self.tiles[self.itemKey(.mode(.local))]?.isLinkHighlighted = pressed
                if pressed { self.delegate?.quickSettingsPanelDidTouchDownLink(self) }
            }
        )
    }

    private func makeOpenAppLinkParams(for state: State) -> (label: String, value: String, onPressChanged: (Bool) -> Void) {
        let subtitle = state.hasFullAccess ? "模糊音 · 词库与模型下载" : "模糊音 · 模型下载（需完全访问跳转）"
        return (
            label: "打开 AI 拼音设置",
            value: subtitle,
            onPressChanged: { [weak self] pressed in
                guard let self else { return }
                self.tiles[self.itemKey(.openApp)]?.isLinkHighlighted = pressed
                if pressed { self.delegate?.quickSettingsPanelDidTouchDownLink(self) }
            }
        )
    }

    // MARK: - 内容

    func apply(_ newState: State) {
        let layoutChanged = newState.landscape != state.landscape || newState.isUnfolded != state.isUnfolded
        state = newState
        let s = newState.settings
        let compact = newState.landscape

        refreshCategoryTabs()

        configure(.mode(.apple), icon: "sparkles", title: "Apple 智能",
                  isOn: s.aiMode == .apple, dimmed: !newState.appleAvailable, compact: compact,
                  emphasized: s.aiMode == .apple)
        configure(.mode(.local), icon: "cpu", title: "本地模型",
                  isOn: s.aiMode == .local && newState.hasDownloadedLocalModel,
                  dimmed: !newState.hasDownloadedLocalModel, compact: compact,
                  emphasized: s.aiMode == .local && newState.hasDownloadedLocalModel)
        let nova = NovaModel.resolved(preferenceID: s.novaModelID)
        // 标题带上当前模型短名，点这颗磁贴就在 Lite ↔ GPT-2 间轮换；
        // 用专用的 modeTileTitle（Nova GPT-2 / GPT-2 Lite），够短不被截断
        configure(.mode(.nova), icon: "sparkles.rectangle.stack",
                  title: nova.modeTileTitle,
                  isOn: s.aiMode == .nova, dimmed: !nova.isReady, compact: compact,
                  emphasized: s.aiMode == .nova)
        configure(.toggle(.cloudRerank), icon: "cloud", title: "云端重排",
                  isOn: s.cloudRerankEnabled, dimmed: !newState.hasFullAccess || CloudChat(s) == nil,
                  compact: compact, emphasized: s.cloudRerankEnabled)
        configure(.mode(.off), icon: "power", title: "本地选词",
                  isOn: s.aiChoiceEnabled, dimmed: false, compact: compact, emphasized: s.aiChoiceEnabled)
        // Nova 模式下给一个手动重启入口：自动退避重试失败后还能一键重载，不必收起键盘
        if s.aiMode == .nova {
            configure(.restartModel, icon: "arrow.triangle.2.circlepath", title: "重启模型",
                      isOn: false, dimmed: !nova.isReady, compact: compact)
            // 树容量挡位：长句撞树时手动升一档；KV 内存线性增长，低端机要留神。
            configure(.novaTreeCap, icon: "square.stack.3d.up", title: s.novaTreeCap.quickTitle,
                      isOn: false, dimmed: !nova.isReady, compact: compact)
        }

        // 方案切换排在最前面：没有 App Group 权限时这是键盘内唯一能改输入方案的地方。
        // 标题直接写当前方案名（全拼 / 小鹤双拼 …）—— 去掉副标题之后，
        // 这里是唯一能看出「现在用的是哪个方案」的地方
        configure(.scheme, icon: "keyboard", title: s.shuangpin.title,
                  isOn: s.shuangpin != .none, dimmed: false, compact: compact)

        // 候选设置：候选词 / 编码字号调节（进入子页面）
        configure(.candidateSettings, icon: "textformat.size", title: "候选设置",
                  isOn: false, dimmed: false, compact: compact, emphasized: true,
                  showsNewBadge: true)

        // 星语内联数量：单字 / 双字 / 三字 / 四字词的首选 + 备选合计显示数量（进入子页面）
        configure(.novaInlineSettings, icon: "list.number", title: "内联数量",
                  isOn: false, dimmed: false, compact: compact)

        // 字母滑动设置：键盘侧配置每个字母的上/下滑动作，写键盘容器持久化，不依赖共享目录
        configure(.letterSwipe, icon: "hand.draw", title: "滑动设置",
                  isOn: false, dimmed: false, compact: compact)

        // 键盘布局：点一下在全键盘 / 九宫格之间切换（标题直接写当前布局）
        configure(.keyboardLayout, icon: "square.grid.3x3", title: s.keyboardLayout.title,
                  isOn: s.keyboardLayout == .nineKey, dimmed: false, compact: compact)

        // 空闲联想：九宫格展开态左侧已常驻联想面板，那一格压暗提示重复
        let idleDimmed = newState.isUnfolded && s.keyboardLayout == .nineKey
        configure(.toggle(.idlePrediction), icon: "text.word.spacing", title: "空闲联想",
                  isOn: s.portraitIdleNextWordBar, dimmed: idleDimmed, compact: compact)

        // 分离键盘：展开内屏控制 Duo 的分离开关；直板机始终提供，横屏切当前布局、竖屏用于预设横屏默认状态
        let splitOn = newState.isUnfolded ? s.splitUnfoldedKeyboard : s.splitLandscapeKeyboard
        let splitTitle = (!newState.isUnfolded && !newState.landscape) ? "横屏分离键盘" : "分离键盘"
        configure(.toggle(.splitKeyboard),
                  icon: splitOn ? "rectangle.split.2x1.fill" : "rectangle.split.2x1",
                  title: splitTitle,
                  isOn: splitOn, dimmed: false, compact: compact)
        configure(.toggle(.emoji), icon: "face.smiling", title: "候选表情",
                  isOn: s.emojiCandidates, dimmed: false, compact: compact)
        configure(.toggle(.typoCorrection), icon: "character.textbox", title: "拼写纠错",
                  isOn: s.fuzzy.typoCorrection, dimmed: false, compact: compact)
        // 按键音 / 触感在没开完全访问时是「开着但不生效」：颜色照旧点亮，整格压暗提示这一点
        configure(.toggle(.keyClickSound),
                  icon: s.keyClickSound ? "speaker.wave.2" : "speaker.slash",
                  title: "按键音",
                  isOn: s.keyClickSound, dimmed: s.keyClickSound && !newState.hasFullAccess,
                  compact: compact)
        configure(.toggle(.haptics), icon: "hand.tap", title: "触感反馈",
                  isOn: s.haptics, dimmed: s.haptics && !newState.hasFullAccess, compact: compact)
        configure(.toggle(.keyPreview), icon: "bubble.left", title: "按键气泡",
                  isOn: s.keyPreview, dimmed: false, compact: compact)
        // 候选样式：磁贴标题直接写当前样式，亮起表示星语整句词块
        configure(.toggle(.candidateStyle),
                  icon: s.candidateStyle.icon,
                  title: s.candidateStyle.title,
                  isOn: s.candidateStyle == .nova, dimmed: false, compact: compact)
        configure(.toggle(.inlineAlternatives), icon: "list.bullet", title: "短词备选",
                  isOn: s.inlineAlternatives, dimmed: false, compact: compact)
        configure(.toggle(.candidateProbability), icon: "percent", title: "候选概率",
                  isOn: s.showCandidateProbability, dimmed: false, compact: compact)
        configure(.toggle(.pairedSymbols), icon: "parentheses", title: "成对符号",
                  isOn: s.pairedSymbols, dimmed: false, compact: compact)
        // 音节栏显示：标题直接写当前显示的是「输入编码」还是「拼音编码」。
        // 全拼下两者内容一样，这一格由 currentItems() 直接不显示；
        // 双拼下才会看到 `li ua xb qu` ↔ `li sha xin qu` 的区别。
        configure(.toggle(.syllablePinyin),
                  icon: s.syllableDisplay == .pinyin ? "textformat.abc" : "keyboard",
                  title: s.syllableDisplay == .pinyin ? "拼音编码" : "输入编码",
                  isOn: s.syllableDisplay == .pinyin,
                  dimmed: false, compact: compact)
        configure(.toggle(.spaceArcFan),
                  icon: s.spaceArcFanEnabled ? "circle.hexagongrid.fill" : "circle.hexagongrid",
                  title: "扇形菜单",
                  isOn: s.spaceArcFanEnabled, dimmed: false, compact: compact)
        // 扇形菜单设置：十格动作与底色不透明度（进入子页面；关掉开关也能先改好）
        configure(.spaceArcFanSettings, icon: "circle.hexagongrid", title: "扇形设置",
                  isOn: false, dimmed: false, compact: compact)
        configure(.toggle(.memoryReadout), icon: "memorychip", title: "内存",
                  isOn: newState.showsMemoryUsage, dimmed: false, compact: compact)
        // 工具栏显示哪些按钮（与 App 设置页「工具栏」共用同一组设置项）
        configure(.toggle(.toolbarQuickSettings), icon: "gearshape", title: "快捷菜单",
                  isOn: s.toolbarQuickSettings, dimmed: false, compact: compact)
        configure(.toggle(.toolbarClipboard), icon: "doc.on.clipboard", title: "剪贴板",
                  isOn: s.toolbarClipboard, dimmed: false, compact: compact)
        configure(.toggle(.toolbarPhrase), icon: "text.bubble", title: "常用语",
                  isOn: s.toolbarPhrase, dimmed: false, compact: compact)
        configure(.toggle(.toolbarVoice), icon: "mic", title: "语音",
                  isOn: s.voiceInput, dimmed: false, compact: compact)

        configure(.clearMemory, icon: "trash", title: clearMemoryTitle(),
                  isOn: false, dimmed: false, compact: compact)

        // 手动添加词条：录入栏（编码 + 词 + 大小写档位）与词条管理列表
        configure(.addUserWord, icon: "plus.circle", title: "添加词条",
                  isOn: false, dimmed: false, compact: compact)
        configure(.manageUserWords, icon: "list.bullet.rectangle", title: "词条管理",
                  isOn: false, dimmed: false, compact: compact)

        // WebDAV 同步：设置 / 常用语 / 剪贴板 / 用户词
        configure(.syncData, icon: "icloud.and.arrow.up", title: "同步数据",
                  isOn: false, dimmed: false, compact: compact)

        // 没开完全访问时这颗跳不过去，压暗表示「现在按不了」
        configure(.openApp, icon: "arrow.up.forward.app", title: "打开 App",
                  isOn: false, dimmed: !newState.hasFullAccess, compact: compact)

        syncLinkHost()
        switch activeSubpage {
        case .candidateSettings:
            candidateSettingsView.apply(s, landscape: compact)
        case .novaInlineSettings:
            novaInlineSettingsView.apply(s, landscape: compact)
        case .spaceArcFanSettings:
            spaceArcFanSettingsView.apply(s, landscape: compact)
        case nil:
            break
        }
        if layoutChanged { setNeedsLayout() }
        // 项的显隐变化会改页数
        setNeedsLayout()
    }

    /// 切换顶部分类标签：只换当前显示的那一组磁贴，键盘高度和所有设置状态都不变
    func selectCategory(_ category: QuickSettingsCategory) {
        guard activeCategory != category else { return }
        activeCategory = category
        refreshCategoryTabs()
        setNeedsLayout()
    }

    private func refreshCategoryTabs() {
        for category in QuickSettingsCategory.allCases {
            categoryTabs[category]?.configure(
                title: category.title,
                isSelected: category == activeCategory,
                compact: state.landscape)
        }
    }

    /// 「清空记忆」这一格唯一的一行字：平时是名字，点过一次变「再点一次」，清完短暂显示「已清空」
    private func clearMemoryTitle() -> String {
        let now = CACurrentMediaTime()
        if clearMemoryClearedAt > 0 && now - clearMemoryClearedAt < 3 { return "已清空" }
        if clearMemoryArmedAt > 0 && now - clearMemoryArmedAt < 3 { return "再点一次" }
        return "清空记忆"
    }

    // MARK: - 磁贴

    /// 一格的稳定 key（用来在多次 `apply` 之间复用同一个磁贴视图）
    private func itemKey(_ item: Item) -> String {
        switch item {
        case .mode(let mode): return "mode.\(mode.rawValue)"
        case .scheme: return "scheme"
        case .keyboardLayout: return "keyboardLayout"
        case .toggle(let item): return "toggle.\(item)"
        case .restartModel: return "restartModel"
        case .novaTreeCap: return "novaTreeCap"
        case .letterSwipe: return "letterSwipe"
        case .candidateSettings: return "candidateSettings"
        case .novaInlineSettings: return "novaInlineSettings"
        case .spaceArcFanSettings: return "spaceArcFanSettings"
        case .addUserWord: return "addUserWord"
        case .manageUserWords: return "manageUserWords"
        case .syncData: return "syncData"
        case .clearMemory: return "clearMemory"
        case .openApp: return "openApp"
        }
    }

    private func tile(for item: Item) -> ToggleTileButton {
        let key = itemKey(item)
        if let existing = tiles[key] { return existing }
        let created = ToggleTileButton()
        created.addAction(UIAction { [weak self] _ in self?.handleTap(item) }, for: .touchUpInside)
        tiles[key] = created
        return created
    }

    private func configure(
        _ item: Item,
        icon: String,
        title: String,
        isOn: Bool,
        dimmed: Bool,
        compact: Bool,
        emphasized: Bool = false,
        showsNewBadge: Bool = false
    ) {
        tile(for: item).configure(
            icon: icon,
            title: title,
            isOn: isOn,
            dimmed: dimmed,
            compact: compact,
            emphasized: emphasized,
            showsNewBadge: showsNewBadge
        )
    }

    private func handleTap(_ item: Item) {
        switch item {
        case .mode(let mode):
            let target = mode == .off && !state.settings.aiChoiceEnabled ? state.settings.lastAIChoiceMode : mode
            delegate?.quickSettingsPanel(self, didSelectAIMode: target)
        case .scheme:
            delegate?.quickSettingsPanelDidTapScheme(self)
        case .keyboardLayout:
            let next: IMESettings.KeyboardLayoutMode = state.settings.keyboardLayout == .qwerty ? .nineKey : .qwerty
            delegate?.quickSettingsPanel(self, didSelectKeyboardLayout: next)
        case .toggle(let toggle):
            delegate?.quickSettingsPanel(self, didToggle: toggle)
        case .restartModel:
            delegate?.quickSettingsPanelDidTapRestartModel(self)
        case .novaTreeCap:
            delegate?.quickSettingsPanelDidTapNovaTreeCap(self)
        case .letterSwipe:
            delegate?.quickSettingsPanelDidTapLetterSwipe(self)
        case .candidateSettings:
            showSubpage(.candidateSettings)
        case .novaInlineSettings:
            showSubpage(.novaInlineSettings)
        case .spaceArcFanSettings:
            showSubpage(.spaceArcFanSettings)
        case .addUserWord:
            delegate?.quickSettingsPanelDidTapAddUserWord(self)
        case .manageUserWords:
            delegate?.quickSettingsPanelDidTapManageUserWords(self)
        case .syncData:
            delegate?.quickSettingsPanelDidTapSync(self)
        case .openApp:
            delegate?.quickSettingsPanelDidTapOpenApp(self)
        case .clearMemory:
            handleClearMemoryTap()
        }
    }

    /// 键盘扩展里弹不出 UIAlertController，用「连点两次」做确认：3 秒内第二次点击才真清空。
    /// 这一格只有一行字，所以确认提示直接占用标题本身，3 秒后自己变回来。
    private func handleClearMemoryTap() {
        let now = CACurrentMediaTime()
        let armed = clearMemoryArmedAt > 0 && now - clearMemoryArmedAt < 3
        if armed {
            clearMemoryArmedAt = 0
            clearMemoryClearedAt = now
            delegate?.quickSettingsPanelDidTapClearMemory(self)
        } else {
            clearMemoryArmedAt = now
            clearMemoryClearedAt = 0
        }
        refreshClearMemoryTile()

        clearMemoryResetWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.clearMemoryArmedAt = 0
            self.clearMemoryClearedAt = 0
            self.refreshClearMemoryTile()
        }
        clearMemoryResetWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: work)
    }

    /// 只重画这一格：面板每次 render 都会整盘 configure，这里直接把标题换掉就行
    private func refreshClearMemoryTile() {
        tile(for: .clearMemory).configure(
            icon: "trash",
            title: clearMemoryTitle(),
            isOn: false,
            dimmed: false,
            compact: state.landscape
        )
    }

    /// 某个分类下要显示的项（顺序就是 4 列网格的平铺顺序）。
    /// 每类控制在 ≤ 8 格、一屏放得下；跨类高频项（候选样式 / 候选设置 / 空闲联想）
    /// 在「常用」再放一份快捷入口，读的是同一份设置，itemKey 相同、复用同一颗磁贴。
    private func items(for category: QuickSettingsCategory) -> [Item] {
        switch category {
        case .common:
            return [.mode(.apple), .mode(.local), .mode(.nova), .mode(.off),
                    .toggle(.cloudRerank), .scheme, .toggle(.candidateStyle), .candidateSettings]
        case .candidate:
            return [.toggle(.candidateStyle), .candidateSettings,
                    .toggle(.inlineAlternatives), .novaInlineSettings,
                    .toggle(.candidateProbability), .toggle(.pairedSymbols),
                    .toggle(.emoji), .toggle(.typoCorrection)]
        case .keyboard:
            var items: [Item] = [.keyboardLayout, .toggle(.splitKeyboard)]
            // 「输入编码 / 拼音编码」只在双拼下有区别：全拼本来敲的就是完整拼音，放这格只会误导。
            if state.settings.shuangpin != .none {
                items.append(.toggle(.syllablePinyin))
            }
            items.append(contentsOf: [.letterSwipe, .toggle(.keyClickSound),
                                      .toggle(.haptics), .toggle(.keyPreview),
                                      .toggle(.idlePrediction)])
            return items
        case .toolbar:
            var items: [Item] = [.toggle(.toolbarQuickSettings), .toggle(.toolbarClipboard),
                                 .toggle(.toolbarPhrase), .toggle(.toolbarVoice),
                                 .toggle(.spaceArcFan), .spaceArcFanSettings]
            // Nova 模式下给一个手动重启 / 树容量挡位入口
            if state.settings.aiMode == .nova {
                items.append(contentsOf: [.restartModel, .novaTreeCap])
            }
            return items
        case .data:
            return [.addUserWord, .manageUserWords, .syncData, .clearMemory,
                    .toggle(.memoryReadout), .openApp]
        }
    }

    /// 当前分类的磁贴项
    private func currentItems() -> [Item] {
        items(for: activeCategory)
    }

    // MARK: - 布局

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = state.landscape
        let items = currentItems()
        let padX = horizontalInset + 10
        let contentWidth = max(0, bounds.width - padX * 2)
        let topPad: CGFloat = compact ? 5 : 7
        let bottomPad: CGFloat = compact ? 6 : 8
        let gap: CGFloat = 8
        let tabHeight: CGFloat = compact ? 26 : 30
        let tabBottomGap: CGFloat = compact ? 8 : 10
        // 一格只放「图标 + 一行标题」，最多 2 行，高度按可用空间自适应并有上限
        let desiredTileHeight: CGFloat = compact ? 50 : 66

        // 顶部分类胶囊标签
        categoryBar.frame = CGRect(x: padX, y: topPad, width: contentWidth, height: tabHeight)
        let tabCount = QuickSettingsCategory.allCases.count
        let tabWidth = max(0, (contentWidth - CGFloat(tabCount - 1) * Self.tabGap) / CGFloat(tabCount))
        for (index, category) in QuickSettingsCategory.allCases.enumerated() {
            categoryTabs[category]?.frame = CGRect(
                x: CGFloat(index) * (tabWidth + Self.tabGap),
                y: 0, width: tabWidth, height: tabHeight)
        }
        categoryDivider.frame = CGRect(
            x: padX, y: categoryBar.frame.maxY + tabBottomGap / 2 - 0.5,
            width: contentWidth, height: 0.5)

        // 当前分类的磁贴网格：≤ 8 格、4 列 2 行，一屏放得下
        let gridTop = categoryBar.frame.maxY + tabBottomGap
        let gridHeight = max(0, bounds.height - gridTop - bottomPad)
        let rows = max(1, Int(ceil(Double(items.count) / Double(Self.columns))))
        let fitTileHeight = (gridHeight - CGFloat(rows - 1) * gap) / CGFloat(rows)
        let tileHeight = max(0, min(desiredTileHeight, fitTileHeight))
        let usedHeight = tileHeight * CGFloat(rows) + CGFloat(rows - 1) * gap
        let gridViewHeight = min(gridHeight, max(0, usedHeight))
        // 磁贴总高小于可用区时垂直居中，避免贴着分类栏显得上重下轻
        let gridViewTop = gridTop + max(0, (gridHeight - gridViewHeight) / 2)
        gridView.frame = CGRect(x: 0, y: gridViewTop, width: bounds.width, height: gridViewHeight)

        let tileWidth = max(0, (contentWidth - CGFloat(Self.columns - 1) * gap) / CGFloat(Self.columns))
        for (index, item) in items.enumerated() {
            let row = index / Self.columns
            let column = index % Self.columns
            let tile = tile(for: item)
            if tile.superview !== gridView { gridView.addSubview(tile) }
            tile.isHidden = false
            tile.frame = CGRect(
                x: padX + CGFloat(column) * (tileWidth + gap),
                y: CGFloat(row) * (tileHeight + gap),
                width: tileWidth,
                height: tileHeight)
        }
        // 其它分类的项收起来，避免残留在视图树里被命中或参与 Link 浮层定位
        let visibleKeys = Set(items.map { itemKey($0) })
        for (key, tile) in tiles where !visibleKeys.contains(key) {
            tile.isHidden = true
            tile.frame = .zero
        }

        let subpageActive = activeSubpage != nil
        categoryBar.isHidden = subpageActive
        categoryDivider.isHidden = subpageActive
        gridView.isHidden = subpageActive

        candidateSettingsView.frame = bounds
        candidateSettingsView.isHidden = activeSubpage != .candidateSettings
        novaInlineSettingsView.frame = bounds
        novaInlineSettingsView.isHidden = activeSubpage != .novaInlineSettings
        spaceArcFanSettingsView.frame = bounds
        spaceArcFanSettingsView.isHidden = activeSubpage != .spaceArcFanSettings
        layoutLinkHost()
    }

    // MARK: - 子页面（候选设置 / 星语内联数量）

    /// 点磁贴：在当前面板范围内切换为对应子页面（键盘高度不变）
    private func showSubpage(_ subpage: Subpage) {
        guard activeSubpage != subpage else { return }
        activeSubpage = subpage
        switch subpage {
        case .candidateSettings:
            candidateSettingsView.apply(state.settings, landscape: state.landscape)
        case .novaInlineSettings:
            novaInlineSettingsView.apply(state.settings, landscape: state.landscape)
        case .spaceArcFanSettings:
            spaceArcFanSettingsView.apply(state.settings, landscape: state.landscape)
        }
        categoryBar.isHidden = true
        categoryDivider.isHidden = true
        gridView.isHidden = true
        layoutLinkHost()
        switch subpage {
        case .candidateSettings:
            delegate?.quickSettingsPanelDidOpenCandidateSettings(self)
        case .novaInlineSettings:
            delegate?.quickSettingsPanelDidOpenNovaInlineSettings(self)
        case .spaceArcFanSettings:
            delegate?.quickSettingsPanelDidOpenSpaceArcFanSettings(self)
        }
        setNeedsLayout()
    }

    /// 从子页面返回快捷设置网格（收起面板时由控制器调用，保证下次打开回到网格）
    func resetToGrid() {
        guard activeSubpage != nil else { return }
        activeSubpage = nil
        categoryBar.isHidden = false
        categoryDivider.isHidden = false
        gridView.isHidden = false
        setNeedsLayout()
    }

    func candidateSettingsView(_ view: CandidateSettingsView,
                               didChangeCandidateFontSize candidateFontSize: Int,
                               syllableFontSize: Int) {
        state.settings.candidateFontSize = candidateFontSize
        state.settings.syllableFontSize = syllableFontSize
        delegate?.quickSettingsPanel(self, didChangeCandidateFontSize: candidateFontSize,
                                     syllableFontSize: syllableFontSize)
    }

    func candidateSettingsViewDidFinish(_ view: CandidateSettingsView) {
        delegate?.quickSettingsPanelDidFinishCandidateSettings(self)
        resetToGrid()
    }

    func novaInlineSettingsView(_ view: NovaInlineSettingsView,
                                didChangeSingle single: Int,
                                double: Int,
                                triple: Int,
                                quad: Int) {
        state.settings.novaInlineSingleTotal = single
        state.settings.novaInlineDoubleTotal = double
        state.settings.novaInlineTripleTotal = triple
        state.settings.novaInlineQuadTotal = quad
        delegate?.quickSettingsPanel(self, didChangeNovaInlineSingle: single,
                                     double: double, triple: triple, quad: quad)
    }

    func novaInlineSettingsViewDidFinish(_ view: NovaInlineSettingsView) {
        delegate?.quickSettingsPanelDidFinishNovaInlineSettings(self)
        resetToGrid()
    }

    func spaceArcFanSettingsView(_ view: SpaceArcFanSettingsView,
                                 didChangeActions actions: [IMESettings.SwipeAction],
                                 backgroundPercent: Int) {
        state.settings.spaceArcFanActions = actions
        state.settings.spaceArcFanBackgroundPercent = backgroundPercent
        delegate?.quickSettingsPanel(self, didChangeSpaceArcFanActions: actions,
                                     backgroundPercent: backgroundPercent)
    }

    func spaceArcFanSettingsViewDidFinish(_ view: SpaceArcFanSettingsView) {
        delegate?.quickSettingsPanelDidFinishSpaceArcFanSettings(self)
        resetToGrid()
    }

    /// 打开 App 那颗磁贴上的 SwiftUI Link 浮层：跟着磁贴走，切到别的分类就藏起来
    private func layoutLinkHost() {
        if activeSubpage != nil {
            openAppLinkHost?.viewController.view.isHidden = true
            localModelLinkHost?.viewController.view.isHidden = true
            return
        }
        if let host = openAppLinkHost {
            let tile = tiles[itemKey(.openApp)]
            guard let tile, !tile.isHidden, let container = tile.superview else {
                host.viewController.view.isHidden = true
                return
            }
            host.viewController.view.isHidden = !state.hasFullAccess
            host.viewController.view.frame = container.convert(tile.frame, to: self)
        }
        if let host = localModelLinkHost {
            let tile = tiles[itemKey(.mode(.local))]
            let canOpenAIDownload = state.hasFullAccess && !state.hasDownloadedLocalModel
            guard let tile, !tile.isHidden, let container = tile.superview else {
                host.viewController.view.isHidden = true
                return
            }
            host.viewController.view.isHidden = !canOpenAIDownload
            host.viewController.view.frame = container.convert(tile.frame, to: self)
        }
    }
}

// MARK: - 磁贴

/// 面板上的一格：图标 + 一行标题。
///
/// 没有副标题是有意的：一格只回答「这是什么、开没开」，开没开靠颜色和整格底色表达。
/// 之前每格三行字（图标 + 标题 + 说明），竖屏一屏只排得下两行。
private final class ToggleTileButton: UIControl {
    private let iconView = UIImageView()
    private let titleLabel = UILabel()
    private let newDot = UIView()
    private var isOn = false
    private var dimmed = false
    private var compact = false
    private var emphasized = false
    private var showsNewBadge = false

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    var isLinkHighlighted = false {
        didSet {
            if isLinkHighlighted != oldValue { updateColors() }
        }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 12
        layer.cornerCurve = .continuous
        isAccessibilityElement = true

        iconView.contentMode = .scaleAspectFit
        addSubview(iconView)

        titleLabel.textAlignment = .center
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.75
        titleLabel.numberOfLines = 1
        addSubview(titleLabel)

        newDot.backgroundColor = KeyboardTheme.accent
        newDot.layer.cornerRadius = 3
        newDot.isHidden = true
        newDot.isUserInteractionEnabled = false
        addSubview(newDot)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(
        icon: String,
        title: String,
        isOn: Bool,
        dimmed: Bool,
        compact: Bool,
        emphasized: Bool = false,
        showsNewBadge: Bool = false
    ) {
        self.isOn = isOn
        self.dimmed = dimmed
        self.compact = compact
        self.emphasized = emphasized
        self.showsNewBadge = showsNewBadge
        newDot.isHidden = !showsNewBadge

        let iconPt: CGFloat = compact ? 15 : 18
        iconView.image = UIImage(
            systemName: icon,
            withConfiguration: UIImage.SymbolConfiguration(pointSize: iconPt, weight: .medium))
        titleLabel.text = title
        titleLabel.font = .systemFont(ofSize: compact ? 11 : 12, weight: .medium)

        accessibilityLabel = title
        accessibilityValue = isOn ? "已开启" : "已关闭"
        accessibilityTraits = (isOn || emphasized) ? [.button, .selected] : [.button]
        updateColors()
        setNeedsLayout()
    }

    private func updateColors() {
        if isHighlighted || isLinkHighlighted {
            backgroundColor = KeyboardTheme.panelCardPressed
        } else if emphasized {
            backgroundColor = KeyboardTheme.panelAccentFill
        } else {
            backgroundColor = isOn ? KeyboardTheme.panelCardActive : KeyboardTheme.panelCard
        }
        layer.borderWidth = emphasized ? 1.2 : 0
        layer.borderColor = emphasized
            ? KeyboardTheme.panelAccentBorder.resolvedColor(with: traitCollection).cgColor
            : nil

        let active = (isOn || emphasized) && !dimmed
        titleLabel.textColor = (emphasized || active) ? KeyboardTheme.pinnedText : KeyboardTheme.keyText
        iconView.tintColor = active ? KeyboardTheme.pinnedText : KeyboardTheme.secondaryText
        // 不可用的项（设备不支持 Apple 智能、本地模型没下载、没开完全访问时的按键音）
        // 没有副标题可以写原因了，整格压暗来表达「现在按了也没用」
        alpha = dimmed ? 0.5 : 1
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let iconSize: CGFloat = compact ? 18 : 22
        let titleH: CGFloat = compact ? 15 : 17
        let gap: CGFloat = compact ? 4 : 5
        let total = iconSize + gap + titleH
        let top = max(0, floor((bounds.height - total) / 2))

        iconView.frame = CGRect(
            x: floor((bounds.width - iconSize) / 2), y: top, width: iconSize, height: iconSize)
        titleLabel.frame = CGRect(
            x: 4, y: iconView.frame.maxY + gap, width: max(0, bounds.width - 8), height: titleH)
        // 新功能提示小圆点：贴在磁贴右上角
        newDot.frame = CGRect(x: max(4, bounds.width - 13), y: 7, width: 6, height: 6)
    }
}

// MARK: - 顶部分类胶囊标签

/// 一行 5 个等宽分类胶囊：选中态用主题强调色点亮，未选中态是普通卡片底。
private final class CategoryTabButton: UIControl {
    private let titleLabel = UILabel()
    private var isSelectedCategory = false

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerCurve = .continuous
        isAccessibilityElement = true
        accessibilityTraits = .button

        titleLabel.textAlignment = .center
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.8
        titleLabel.numberOfLines = 1
        addSubview(titleLabel)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(title: String, isSelected: Bool, compact: Bool) {
        self.isSelectedCategory = isSelected
        titleLabel.text = title
        titleLabel.font = .systemFont(ofSize: compact ? 11 : 12,
                                      weight: isSelected ? .semibold : .medium)
        accessibilityLabel = title
        accessibilityTraits = isSelected ? [.button, .selected] : [.button]
        updateColors()
    }

    private func updateColors() {
        if isSelectedCategory {
            backgroundColor = KeyboardTheme.panelAccentFill
            layer.borderWidth = 1
            layer.borderColor = KeyboardTheme.panelAccentBorder.resolvedColor(with: traitCollection).cgColor
            titleLabel.textColor = KeyboardTheme.pinnedText
        } else {
            backgroundColor = isHighlighted ? KeyboardTheme.panelCardPressed : KeyboardTheme.panelCard
            layer.borderWidth = 0.5
            layer.borderColor = KeyboardTheme.separator.resolvedColor(with: traitCollection).cgColor
            titleLabel.textColor = KeyboardTheme.secondaryText
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        layer.cornerRadius = min(bounds.height / 2, 13)
        titleLabel.frame = bounds
    }
}
