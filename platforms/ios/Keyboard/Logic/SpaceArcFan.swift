import Foundation

/// 空格键弧形上滑的扇形菜单：纯几何与手势判定，不依赖 UIKit，方便直接对坐标序列做单元测试。
///
/// 借鉴水杉（msime）的 `SpaceArcFanMenu.swift`：两层同心环、每层五格、左右手镜像；
/// 圆心钉在键盘底角（横屏时跟随滑动起点偏移），外半径到键盘顶边；底行那一条水平带裁掉，
/// 不盖住底排按键。左右手靠「起点到当前点这条弦的横向偏离」判定，拇指绕掌根画弧，
/// 右手弦向右偏、左手向左偏；纯竖直滑动不弹菜单。
enum SpaceArcFanSide: Equatable {
  case left
  case right
}

/// 一格：ring 0 是内圈（靠圆心），ring 1 是外圈（靠键盘顶边）；index 从靠空格那格起算。
struct SpaceArcFanCell: Equatable {
  let ring: Int
  let index: Int
}

/// 扇形几何。命中判定用极坐标：先按半径分圈，再按角度分格。
struct SpaceArcFanGeometry: Equatable {
  /// 底排按钮占键盘高度的比例，扇形在这一条线以下裁断（只用于命中收口，不裁剪绘制）。
  static let bottomRowRatio: CGFloat = 0.16
  /// 每圈宽度。
  static let ringWidth: CGFloat = 60
  /// 横屏圆心跟随滑动起点时，扇面左沿落在起点左侧的比例（1 − leadingRatio 个半径）。
  static let leadingRatio: CGFloat = 0.25

  let leftCenter: CGPoint
  let rightCenter: CGPoint
  let innerRadius: CGFloat
  let outerRadius: CGFloat
  /// 右盘 index 0 起始角：中弧与底行裁剪线的交点方向；左盘镜像。
  let rightStart: CGFloat
  let leftStart: CGFloat

  func center(for side: SpaceArcFanSide) -> CGPoint {
    side == .right ? rightCenter : leftCenter
  }

  func startAngle(for side: SpaceArcFanSide) -> CGFloat {
    side == .right ? rightStart : leftStart
  }

  /// 底行上沿：落点在这条线以下不算命中。
  var clipY: CGFloat { rightCenter.y * (1 - Self.bottomRowRatio) }

  /// 每盘扫过角度：起始角到顶边（右盘递增到 270°，左盘镜像递减到 270°）。
  var sweep: CGFloat { 270 - rightStart }

  var cellSweep: CGFloat { sweep / CGFloat(SpaceArcFanLayout.cellsPerRing) }

  /// 两圈等宽：分界取内圈起点与外沿的中点。
  func radii() -> (inner: CGFloat, divider: CGFloat, outer: CGFloat) {
    (innerRadius, (innerRadius + outerRadius) / 2, outerRadius)
  }

  /// 按按键区宽高、顶部条高度和起手点构造几何；键盘太矮或比宽还高时不弹（扇面摆不开）。
  ///
  /// 圆心钉在按键区底角，外半径 = 按键区高度 + 顶部工具栏高度（`topInset`，不含常用语编辑栏），
  /// 扇面一直扫到工具栏的顶边；圈宽固定 60pt，内半径随之外移。
  static func make(viewWidth w: CGFloat, viewHeight h: CGFloat,
                   topInset: CGFloat = 0, start: CGPoint) -> SpaceArcFanGeometry? {
    let ringWidth = Self.ringWidth
    guard w > 0, h > 2 * ringWidth, w >= h else { return nil }
    let outer = h + max(0, topInset)
    let divider = outer - ringWidth
    // 中弧与底行上沿交点：从圆心看，水平向左偏下的角度。
    let bottomRow = h * Self.bottomRowRatio
    let inset = asin(min(1, bottomRow / divider)) * 180 / CGFloat.pi
    // 键盘宽不到两个半径（竖屏）时圆心贴底角；够宽（横屏）才随起点偏移。
    let followsStart = w >= 2 * h
    let offset = h * (1 - Self.leadingRatio)
    let rightX = followsStart ? min(w, max(h, start.x + offset)) : w
    let leftX = followsStart ? min(w - h, max(0, start.x - offset)) : 0
    return SpaceArcFanGeometry(
      leftCenter: CGPoint(x: leftX, y: h),
      rightCenter: CGPoint(x: rightX, y: h),
      innerRadius: outer - 2 * ringWidth,
      outerRadius: outer,
      rightStart: 180 + inset,
      leftStart: 360 - inset)
  }
}

enum SpaceArcFanLayout {
  static let cellsPerRing = 5

  /// 两圈等宽：分界取内圈起点与外沿的中点。
  static func radii(inner: CGFloat, outer: CGFloat) -> (inner: CGFloat, divider: CGFloat, outer: CGFloat) {
    (inner, (inner + outer) / 2, outer)
  }

  /// 格子角度区间。右盘从起始角递增，左盘从起始角递减，index 0 都靠空格。
  static func angleRange(side: SpaceArcFanSide, index: Int,
                         geometry: SpaceArcFanGeometry) -> (start: CGFloat, end: CGFloat) {
    let base = geometry.startAngle(for: side)
    let step = geometry.cellSweep
    if side == .right {
      let start = base + CGFloat(index) * step
      return (start, start + step)
    }
    let end = base - CGFloat(index) * step
    return (end - step, end)
  }

  /// 某个角度落在第几格；扇形以外返回 nil。
  static func index(at degrees: CGFloat, side: SpaceArcFanSide,
                    geometry: SpaceArcFanGeometry) -> Int? {
    let base = geometry.startAngle(for: side)
    let sweep = geometry.sweep
    let step = geometry.cellSweep
    let offset: CGFloat
    if side == .right {
      let normalized = degrees < base - 180 ? degrees + 360 : degrees
      guard normalized >= base, normalized <= base + sweep else { return nil }
      offset = normalized - base
    } else {
      let normalized = degrees > base + 180 ? degrees - 360 : degrees
      guard normalized >= base - sweep, normalized <= base else { return nil }
      offset = base - normalized
    }
    let index = min(Int(offset / step), cellsPerRing - 1)
    return (0..<cellsPerRing).contains(index) ? index : nil
  }

  /// 落点命中哪一格；扇形外、半径之外或被底行裁掉的区域返回 nil。
  static func cell(at point: CGPoint, side: SpaceArcFanSide,
                   geometry: SpaceArcFanGeometry) -> SpaceArcFanCell? {
    guard point.y <= geometry.clipY else { return nil }
    let center = geometry.center(for: side)
    let distance = hypot(point.x - center.x, point.y - center.y)
    let r = geometry.radii()
    guard distance >= r.inner, distance <= r.outer else { return nil }
    var degrees = atan2(point.y - center.y, point.x - center.x) * 180 / CGFloat.pi
    if degrees < 0 { degrees += 360 }
    guard let index = Self.index(at: degrees, side: side, geometry: geometry) else { return nil }
    return SpaceArcFanCell(ring: distance < r.divider ? 0 : 1, index: index)
  }

  /// 格子文字的半径：两圈等宽，都取环中线。
  static func labelRadius(of cell: SpaceArcFanCell,
                          radii r: (inner: CGFloat, divider: CGFloat, outer: CGFloat)) -> CGFloat {
    cell.ring == 0 ? (r.inner + r.divider) / 2 : (r.divider + r.outer) / 2
  }

  /// 格子的文字位置：半径取环中线，角度取格的中线。
  static func centerPoint(of cell: SpaceArcFanCell, side: SpaceArcFanSide,
                          geometry: SpaceArcFanGeometry) -> CGPoint {
    let center = geometry.center(for: side)
    let radius = Self.labelRadius(of: cell, radii: geometry.radii())
    let range = Self.angleRange(side: side, index: cell.index, geometry: geometry)
    let angle = (range.start + range.end) / 2 * CGFloat.pi / 180
    return CGPoint(x: center.x + radius * cos(angle), y: center.y + radius * sin(angle))
  }
}

/// 左右手判定向：连续同号帧确认，单帧抖动不算。
///
/// 弦的横向偏离比下限：实测左右手在 58pt 处约 0.24，纯竖直滑动约 0.03，留 2 倍余量。
/// 这里不用曲率：58pt 的弧太短，前后两段弦的转角只有约 2°，量不出来；同一位置的弦横向偏离已有 0.24。
struct SpaceArcFanResolver {
  private static let leanThreshold: CGFloat = 0.10
  private static let confirmFrames = 3

  private var pendingSide: SpaceArcFanSide?
  private var pendingFrames = 0

  /// 起手判向所需的最小位移由调用方按键盘高度传入（键盘高度的 20%）。
  /// 位移不够时方向未定，菜单不显示；返回非 nil 即方向已确认。
  mutating func resolve(start: CGPoint, current: CGPoint, activationDistance: CGFloat) -> SpaceArcFanSide? {
    let dx = current.x - start.x
    let dy = current.y - start.y
    let span = hypot(dx, dy)
    // 往下滑不进入判向；向上滑但还不够起手位移时只是「继续等」，
    // 别清零已攒的帧数（对齐水杉 resolveSide：越过阈值后短暂回退不丢计数）。
    guard dy < 0 else {
      pendingSide = nil
      pendingFrames = 0
      return nil
    }
    guard span >= activationDistance else { return nil }
    let lean = dx / span
    guard abs(lean) > Self.leanThreshold else {
      pendingSide = nil
      pendingFrames = 0
      return nil
    }
    // UIKit 的 x 向右：右手弧的弦向右偏、左手向左偏。
    let candidate: SpaceArcFanSide = lean > 0 ? .right : .left
    if candidate == pendingSide {
      pendingFrames += 1
    } else {
      pendingSide = candidate
      pendingFrames = 1
    }
    return pendingFrames >= Self.confirmFrames ? candidate : nil
  }

  /// 判向进行中（已有同号帧但还没确认）：这段位移先不算「滑出按键」，交给弧滑继续判。
  var isPending: Bool { pendingFrames > 0 }

  mutating func reset() {
    pendingSide = nil
    pendingFrames = 0
  }
}
