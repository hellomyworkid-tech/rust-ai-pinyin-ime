import XCTest

/// 空格弧滑扇形菜单的纯逻辑测试：几何、极坐标命中、左右手判向、动作表校验。
/// 不依赖 UIKit，坐标直接喂给逻辑模块。
final class SpaceArcFanTests: XCTestCase {

    // MARK: - 几何

    private func portrait() -> SpaceArcFanGeometry {
        // 390 × 216 的竖屏按键区
        SpaceArcFanGeometry.make(viewWidth: 390, viewHeight: 216,
                                 start: CGPoint(x: 195, y: 216))!
    }

    func testGeometryMakeRejectsTooSmallOrPortraitTooNarrow() {
        XCTAssertNil(SpaceArcFanGeometry.make(viewWidth: 390, viewHeight: 100,
                                              start: .zero)) // 不到两圈宽
        XCTAssertNil(SpaceArcFanGeometry.make(viewWidth: 200, viewHeight: 300,
                                              start: .zero)) // 比宽还高
    }

    func testGeometryCentersAndRadii() {
        let g = portrait()
        XCTAssertEqual(g.leftCenter, CGPoint(x: 0, y: 216))
        XCTAssertEqual(g.rightCenter, CGPoint(x: 390, y: 216))
        XCTAssertEqual(g.innerRadius, 96)   // 216 − 2×60
        XCTAssertEqual(g.outerRadius, 216)
        let r = g.radii()
        XCTAssertEqual(r.divider, 156)      // (96 + 216) / 2
    }

    /// 外半径 = 按键区高度 + 顶部条高度：扇面扫到整个键盘（含工具栏）的顶边
    func testGeometryOuterRadiusIncludesTopBar() {
        let g = SpaceArcFanGeometry.make(
            viewWidth: 390, viewHeight: 216, topInset: 56,
            start: CGPoint(x: 195, y: 216))!
        XCTAssertEqual(g.rightCenter, CGPoint(x: 390, y: 216))   // 圆心仍在按键区底角
        XCTAssertEqual(g.outerRadius, 272)                       // 216 + 56
        XCTAssertEqual(g.innerRadius, 152)                       // 272 − 2×60
        XCTAssertEqual(g.radii().divider, 212)                   // (152 + 272) / 2
        XCTAssertEqual(g.clipY, 216 * (1 - SpaceArcFanGeometry.bottomRowRatio), accuracy: 0.001)
        // 外圈最顶到 y = 216 − 272 = −56：正好是顶部条上沿
        XCTAssertEqual(g.rightCenter.y - g.outerRadius, -56, accuracy: 0.001)
        // 外圈靠顶那格（index 4）的格心已经落在按键区上方（工具栏区域），命中仍有效
        let cell = SpaceArcFanCell(ring: 1, index: 4)
        let p = SpaceArcFanLayout.centerPoint(of: cell, side: .right, geometry: g)
        XCTAssertLessThan(p.y, 0)
        XCTAssertEqual(SpaceArcFanLayout.cell(at: p, side: .right, geometry: g), cell)
    }

    /// 横屏圆心随起点偏移，且 clamp 在「扇面完整落在键盘内」的范围
    func testLandscapeCentersFollowStartAndClamp() {
        let g = SpaceArcFanGeometry.make(viewWidth: 844, viewHeight: 180,
                                         start: CGPoint(x: 400, y: 180))!
        // 180×0.75=135，起点 400 → 右圆心 535，左圆心 265
        XCTAssertEqual(g.rightCenter.x, 535)
        XCTAssertEqual(g.leftCenter.x, 265)
        let edge = SpaceArcFanGeometry.make(viewWidth: 844, viewHeight: 180,
                                            start: CGPoint(x: 20, y: 180))!
        XCTAssertEqual(edge.leftCenter.x, 0)   // clamp 到键盘左沿
        XCTAssertEqual(edge.rightCenter.x, 180) // 至少留一个半径
    }

    // MARK: - 命中判定

    /// 右盘：从靠空格（index 0）扫到顶边（index 4），每格中线都能命中自己
    func testRightRingCellHits() {
        let g = portrait()
        for ring in 0..<2 {
            for index in 0..<5 {
                let cell = SpaceArcFanCell(ring: ring, index: index)
                let p = SpaceArcFanLayout.centerPoint(of: cell, side: .right, geometry: g)
                XCTAssertEqual(SpaceArcFanLayout.cell(at: p, side: .right, geometry: g), cell,
                               "右盘 ring \(ring) index \(index) 命中失败")
            }
        }
    }

    /// 左盘镜像：同样的 index 也能命中
    func testLeftRingCellHits() {
        let g = portrait()
        for ring in 0..<2 {
            for index in 0..<5 {
                let cell = SpaceArcFanCell(ring: ring, index: index)
                let p = SpaceArcFanLayout.centerPoint(of: cell, side: .left, geometry: g)
                XCTAssertEqual(SpaceArcFanLayout.cell(at: p, side: .left, geometry: g), cell,
                               "左盘 ring \(ring) index \(index) 命中失败")
            }
        }
    }

    /// 底行、半径之外、角度之外都不算命中
    func testCellRejectsOutside() {
        let g = portrait()
        let center = g.rightCenter
        XCTAssertNil(SpaceArcFanLayout.cell(
            at: CGPoint(x: center.x - 20, y: center.y - 5), side: .right, geometry: g)) // 底行带内
        XCTAssertNil(SpaceArcFanLayout.cell(
            at: CGPoint(x: center.x - 300, y: center.y - 100), side: .right, geometry: g)) // 超出外半径
        XCTAssertNil(SpaceArcFanLayout.cell(
            at: CGPoint(x: center.x - 50, y: center.y - 10), side: .right, geometry: g)) // 小于内半径
    }

    // MARK: - 左右手判向

    /// 右手弧：弦向右偏，连续三帧同号才确认
    func testResolverRightHandNeedsThreeFrames() {
        var r = SpaceArcFanResolver()
        let start = CGPoint(x: 195, y: 216)
        XCTAssertNil(r.resolve(start: start, current: CGPoint(x: 205, y: 200),
                               activationDistance: 44)) // 位移不够（span≈17）

        // 下面三帧位移都够、弦都向右偏，第三帧确认
        XCTAssertNil(r.resolve(start: start, current: CGPoint(x: 210, y: 150),
                               activationDistance: 44)) // 第一帧
        XCTAssertNil(r.resolve(start: start, current: CGPoint(x: 230, y: 150),
                               activationDistance: 44)) // 第二帧
        XCTAssertEqual(r.resolve(start: start, current: CGPoint(x: 250, y: 150),
                                 activationDistance: 44), .right) // 第三帧
    }

    /// 左手弧：弦向左偏
    func testResolverLeftHand() {
        var r = SpaceArcFanResolver()
        let start = CGPoint(x: 195, y: 216)
        for x in [180, 160, 140, 120] {
            if let side = r.resolve(start: start, current: CGPoint(x: x, y: 150),
                                    activationDistance: 44) {
                XCTAssertEqual(side, .left)
                return
            }
        }
        XCTFail("左手弧没判出方向")
    }

    /// 纯竖直上滑不弹菜单：横向偏离不够
    func testResolverRejectsStraightUp() {
        var r = SpaceArcFanResolver()
        let start = CGPoint(x: 195, y: 216)
        for _ in 0..<5 {
            XCTAssertNil(r.resolve(start: start, current: CGPoint(x: 196, y: 120),
                                   activationDistance: 44))
        }
    }

    /// 往下划不进入判向
    func testResolverRejectsDownward() {
        var r = SpaceArcFanResolver()
        XCTAssertNil(r.resolve(start: CGPoint(x: 195, y: 100),
                               current: CGPoint(x: 240, y: 180),
                               activationDistance: 44))
    }

    // MARK: - 动作表校验

    func testDefaultFanActions() {
        let d = IMESettings.SwipeAction.defaultFanActions
        XCTAssertEqual(d.count, 10)
        XCTAssertTrue(d.allSatisfy { IMESettings.SwipeAction.fanOptions.contains($0) })
    }

    func testNormalizedFanActionsRejectsBadTable() {
        let good = IMESettings.SwipeAction.defaultFanActions.map(\.rawValue)
        XCTAssertEqual(IMESettings.SwipeAction.normalizedFanActions(good),
                       IMESettings.SwipeAction.defaultFanActions)
        XCTAssertNil(IMESettings.SwipeAction.normalizedFanActions(Array(good.dropLast())))
        var bad = good
        bad[0] = "none" // 扇形里没有落点
        XCTAssertNil(IMESettings.SwipeAction.normalizedFanActions(bad))
        bad[0] = "notAnAction"
        XCTAssertNil(IMESettings.SwipeAction.normalizedFanActions(bad))
    }

    /// 旧版 settings.json 没有扇形字段时用出厂值
    func testSettingsDefaults() {
        let s = IMESettings()
        XCTAssertTrue(s.spaceArcFanEnabled)
        XCTAssertEqual(s.spaceArcFanActions, IMESettings.SwipeAction.defaultFanActions)
        XCTAssertEqual(s.spaceArcFanBackgroundPercent, 80)
    }

    /// 扇形设置页保存的底色不透明度：坏值钳到 0–100，坏类型回退默认，往返保持
    func testFanBackgroundPercentClampAndRoundTrip() throws {
        XCTAssertEqual(IMESettings.spaceArcFanBackgroundRange, 0...100)
        let high = try JSONDecoder().decode(IMESettings.self,
            from: Data("{\"spaceArcFanBackgroundPercent\":200}".utf8))
        XCTAssertEqual(high.spaceArcFanBackgroundPercent, 100)
        let low = try JSONDecoder().decode(IMESettings.self,
            from: Data("{\"spaceArcFanBackgroundPercent\":-7}".utf8))
        XCTAssertEqual(low.spaceArcFanBackgroundPercent, 0)
        let badType = try JSONDecoder().decode(IMESettings.self,
            from: Data("{\"spaceArcFanBackgroundPercent\":\"很淡\"}".utf8))
        XCTAssertEqual(badType.spaceArcFanBackgroundPercent,
                       IMESettings.defaultSpaceArcFanBackgroundPercent)

        var custom = IMESettings()
        custom.spaceArcFanActions = [.cut, .copy, .paste, .selectAll, .quickSettings,
                                     .commitFirstCandidate, .phrases, .clipboard,
                                     .symbolPage, .toggleLanguage]
        custom.spaceArcFanBackgroundPercent = 35
        let back = try JSONDecoder().decode(IMESettings.self,
                                            from: try JSONEncoder().encode(custom))
        XCTAssertEqual(back.spaceArcFanActions, custom.spaceArcFanActions)
        XCTAssertEqual(back.spaceArcFanBackgroundPercent, 35)
    }
}
