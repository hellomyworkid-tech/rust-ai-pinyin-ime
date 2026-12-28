import UIKit

/// 空格弧滑扇形菜单的绘制层：只画扇环、文字与高亮，不接触摸。
/// 手势判定在 `KeyboardTouchTracker` + `SpaceArcFanResolver`，命中结果由控制器传进来。
final class SpaceArcFanMenuView: UIView {
  /// 菜单弹出时压在键盘上的黑色遮罩强度；扇环自己再按偏好画底色。
  static let dimAlpha: CGFloat = 0.15

  /// 遮罩单独一层 view，交给 layer 合成：UIView 默认 isOpaque=true，
  /// 直接在 draw 里铺半透明黑会被当成不透明层画成纯黑，.clear 混合也会失效。
  static func makeDimView() -> UIView {
    let view = UIView()
    view.backgroundColor = UIColor.black.withAlphaComponent(dimAlpha)
    view.isOpaque = false
    view.isUserInteractionEnabled = false
    view.isHidden = true
    return view
  }

  override init(frame: CGRect) {
    super.init(frame: frame)
    isOpaque = false
    backgroundColor = .clear
    isUserInteractionEnabled = false
  }

  required init?(coder: NSCoder) {
    super.init(coder: coder)
    isOpaque = false
    backgroundColor = .clear
    isUserInteractionEnabled = false
  }

  private var side: SpaceArcFanSide = .right
  private var geometry: SpaceArcFanGeometry?
  private var titles: [String] = []
  private var backgroundAlpha: CGFloat = 0.8
  private var highlighted: SpaceArcFanCell?

  func configure(side: SpaceArcFanSide, geometry: SpaceArcFanGeometry,
                 titles: [String], backgroundAlpha: CGFloat,
                 highlighted: SpaceArcFanCell? = nil) {
    let changed = side != self.side || geometry != self.geometry
      || titles != self.titles || backgroundAlpha != self.backgroundAlpha
    self.side = side
    self.geometry = geometry
    self.titles = titles
    self.backgroundAlpha = backgroundAlpha
    self.highlighted = highlighted
    if changed || highlighted != nil { setNeedsDisplay() }
  }

  func highlight(_ cell: SpaceArcFanCell?) {
    guard highlighted != cell else { return }
    highlighted = cell
    setNeedsDisplay()
  }

  override func draw(_ rect: CGRect) {
    // 每次重绘先把旧内容清掉：左右手切换时两个盘会叠在一起、旧高亮也会残留。
    UIRectFillUsingBlendMode(rect, .clear)
    guard let geometry, geometry.outerRadius > 0 else { return }
    let center = geometry.center(for: side)
    let r = geometry.radii()
    for ring in 0..<2 {
      let inner = ring == 0 ? r.inner : r.divider
      let outer = ring == 0 ? r.divider : r.outer
      for index in 0..<SpaceArcFanLayout.cellsPerRing {
        let range = SpaceArcFanLayout.angleRange(side: side, index: index, geometry: geometry)
        let start = range.start * CGFloat.pi / 180
        let end = range.end * CGFloat.pi / 180
        let path = UIBezierPath()
        path.addArc(withCenter: center, radius: outer, startAngle: start, endAngle: end, clockwise: true)
        path.addArc(withCenter: center, radius: inner, startAngle: end, endAngle: start, clockwise: false)
        path.close()
        let cell = SpaceArcFanCell(ring: ring, index: index)
        let selected = highlighted == cell
        let slot = ring * SpaceArcFanLayout.cellsPerRing + index
        // 浅色模式：未选中格是带白色调的半透明底，高亮格是明显蓝色；深色模式维持深灰半透明
        let fill = selected
          ? KeyboardTheme.accent.withAlphaComponent(backgroundAlpha)
          : KeyboardTheme.arcFanCell.withAlphaComponent(backgroundAlpha)
        let foreground = selected ? KeyboardTheme.accentText : KeyboardTheme.keyText
        fill.setFill()
        path.fill()
        path.lineWidth = 1
        KeyboardTheme.separator.setStroke()
        path.stroke()
        guard slot < titles.count, !titles[slot].isEmpty else { continue }
        let textCenter = SpaceArcFanLayout.centerPoint(of: cell, side: side, geometry: geometry)
        let radius = SpaceArcFanLayout.labelRadius(of: cell, radii: r)
        let chord = 2 * radius * sin(geometry.cellSweep / 2 * CGFloat.pi / 180)
        let title = NSString(string: titles[slot])
        let font = Self.labelFont(for: title, fitting: chord * 0.86)
        let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: foreground]
        let size = title.size(withAttributes: attributes)
        title.draw(at: CGPoint(x: textCenter.x - size.width / 2, y: textCenter.y - size.height / 2),
                   withAttributes: attributes)
      }
    }
  }

  /// 标题字号：从 13pt 起按这一格的弦长往下收，最小 10pt。
  private static func labelFont(for title: NSString, fitting width: CGFloat) -> UIFont {
    var size: CGFloat = 13
    while size > 10 {
      let font = UIFont.systemFont(ofSize: size, weight: .medium)
      if title.size(withAttributes: [.font: font]).width <= width { return font }
      size -= 0.5
    }
    return UIFont.systemFont(ofSize: 10, weight: .medium)
  }
}
