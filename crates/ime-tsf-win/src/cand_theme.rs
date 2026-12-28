//! 候选栏主题 token（配色表）。
//!
//! 服务浮窗和宿主进程内候选窗共用同一份主题：服务解析一次，随
//! `OverlayAppearance.theme` 推给 DLL，两边用同一套 token 绘制。
//! 用户可以在配置目录（`%LOCALAPPDATA%\RustAiPinyinIME\ime_theme.json`）
//! 放一份同结构 JSON 覆盖任意字段（颜色写成 `"#RRGGBB"`）。

use serde::{Deserialize, Serialize};

/// `#RRGGBB` ↔ Windows COLORREF（0x00BBGGRR）
mod hex_color {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(color: &u32, s: S) -> Result<S::Ok, S::Error> {
        let c = *color;
        s.serialize_str(&format!(
            "#{:02X}{:02X}{:02X}",
            c & 0xFF,
            (c >> 8) & 0xFF,
            (c >> 16) & 0xFF
        ))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
        let s = String::deserialize(d)?;
        let t = s.trim().trim_start_matches('#');
        if t.len() != 6 {
            return Err(D::Error::custom(format!(
                "无效颜色 {s:?}，应为 #RRGGBB"
            )));
        }
        let r = u8::from_str_radix(&t[0..2], 16).map_err(D::Error::custom)?;
        let g = u8::from_str_radix(&t[2..4], 16).map_err(D::Error::custom)?;
        let b = u8::from_str_radix(&t[4..6], 16).map_err(D::Error::custom)?;
        Ok((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// 候选窗视觉 token。字段名与界面语义一一对应：
/// bg 面板底、text 主文字、text_dim 次要文字（整句未选中/序号/按钮）、
/// muted 提示文字、disabled 禁用翻页箭头、accent 蓝色强调、
/// accent_bg 活跃音节浅蓝底、hover 悬停底、selected 横排选中底、
/// divider 分隔线、border 面板描边、pinned/pinned_bg 锁定词绿字/绿底、
/// vert_sel_bg 竖排选中绿底、ai_dot AI 标记圆点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CandTheme {
    #[serde(with = "hex_color")]
    pub bg: u32,
    #[serde(with = "hex_color")]
    pub text: u32,
    #[serde(with = "hex_color")]
    pub text_dim: u32,
    #[serde(with = "hex_color")]
    pub muted: u32,
    #[serde(with = "hex_color")]
    pub disabled: u32,
    #[serde(with = "hex_color")]
    pub accent: u32,
    #[serde(with = "hex_color")]
    pub accent_bg: u32,
    #[serde(with = "hex_color")]
    pub hover: u32,
    #[serde(with = "hex_color")]
    pub selected: u32,
    #[serde(with = "hex_color")]
    pub divider: u32,
    #[serde(with = "hex_color")]
    pub border: u32,
    #[serde(with = "hex_color")]
    pub pinned: u32,
    #[serde(with = "hex_color")]
    pub pinned_bg: u32,
    #[serde(with = "hex_color")]
    pub vert_sel_bg: u32,
    #[serde(with = "hex_color")]
    pub ai_dot: u32,
    /// 星语原色：蓝（普通）、紫（词频被模型推翻）、橙（模型拿不准）、绿（用户选过）、黄（焦点）。
    #[serde(with = "hex_color")]
    pub nova_blue: u32,
    #[serde(with = "hex_color")]
    pub nova_purple: u32,
    #[serde(with = "hex_color")]
    pub nova_orange: u32,
    #[serde(with = "hex_color")]
    pub nova_green: u32,
    #[serde(with = "hex_color")]
    pub nova_focus: u32,
    /// 星语整句面板：词块上的字（白）。
    #[serde(with = "hex_color")]
    pub nova_chip_text: u32,
    /// 星语整句面板：焦点词块上的字（黑）。
    #[serde(with = "hex_color")]
    pub nova_focus_text: u32,
    /// 星语整句面板：字母行底色 + 备选格底色（浅灰）。
    #[serde(with = "hex_color")]
    pub nova_alt_fill: u32,
    /// 星语整句面板：词频份额 / 次要文字（灰）。
    #[serde(with = "hex_color")]
    pub nova_share: u32,
    /// 星语整句面板：备选分支连线（灰）。
    #[serde(with = "hex_color")]
    pub nova_branch: u32,
    /// 星语整句面板：字母行底色（深色，白字压在上面）。
    #[serde(with = "hex_color")]
    pub nova_letter_bg: u32,
    /// 星语整句面板：字母行文字（白 / 暗灰区分是否覆盖）。
    #[serde(with = "hex_color")]
    pub nova_letter_text: u32,
    /// 星语整句面板：未被词块覆盖的字母（暗灰）。
    #[serde(with = "hex_color")]
    pub nova_letter_dim: u32,
    /// 星语主题 `font/size`（点）：整句面板正文字号。`0` 表示跟随候选词字号设置。
    pub nova_font_size: f32,
    /// 星语主题 `shape/chip_radius`（点）：词块、备选格、字母行底板的圆角。
    pub nova_chip_radius: f32,
    /// 星语主题 `shape/edge`（点）：面板四周留白。
    pub nova_edge: f32,
    /// 星语主题 `shape/chip_padding`（点）：词块左右留白。
    pub nova_chip_padding: f32,
    /// 星语主题 `shape/column_gap`（点）：词块间距。
    pub nova_column_gap: f32,
    /// 星语主题 `shape/row_height`：行高是字号的几倍。
    pub nova_row_height: f32,
    /// 星语主题 `shape/chip_height`：词块高是字号的几倍。
    pub nova_chip_height: f32,
    /// 是否在词块和展开备选格右侧显示模型概率（share）。
    /// 关闭后 share 不占位，整句面板更紧凑。旧主题文件缺省为开启。
    pub show_share: bool,
}

impl Default for CandTheme {
    fn default() -> Self {
        Self {
            // 与 ime_global_service.rs 原有 UI_* 常量严格一致（Win11 微软拼音风格）
            bg: rgb(255, 255, 255),
            text: rgb(26, 26, 26),
            text_dim: rgb(96, 96, 96),
            muted: rgb(150, 150, 150),
            disabled: rgb(205, 205, 205),
            accent: rgb(0, 103, 192),
            accent_bg: rgb(230, 240, 251),
            hover: rgb(243, 243, 243),
            selected: rgb(237, 241, 247),
            divider: rgb(236, 236, 236),
            border: rgb(214, 214, 214),
            pinned: rgb(16, 124, 65),
            pinned_bg: rgb(231, 245, 236),
            vert_sel_bg: rgb(35, 133, 84),
            ai_dot: rgb(124, 58, 237),
            // 与星语 nova-ui/src/model.cc 的默认色一致（#RRGGBB）。
            nova_blue: rgb(0x2f, 0x6f, 0xde),
            nova_purple: rgb(0x7b, 0x48, 0xd8),
            nova_orange: rgb(0xd2, 0x66, 0x24),
            nova_green: rgb(0x1f, 0x9d, 0x6b),
            nova_focus: rgb(0xf5, 0xc5, 0x18),
            // 与星语 nova-ui 默认深色主题（model.cc nova_ui_default_color / dark.yaml）一致。
            nova_chip_text: rgb(0xff, 0xff, 0xff), // chip_text 白
            // 视觉上是黑，但不用纯黑 #000000：整句面板用「黑色=透明」的逐像素
            // alpha 通道呈现，纯黑文字会在透明底上被抠出洞。
            nova_focus_text: rgb(0x01, 0x01, 0x01), // focus_text 黑（避开透明键色）
            nova_alt_fill: rgb(0x29, 0x29, 0x29),   // alt_fill #292929 深灰（备选格 + 字母行底）
            nova_share: rgb(0x80, 0x80, 0x80),      // share #808080
            nova_branch: rgb(0x8c, 0x8c, 0x8c),     // branch #8c8c8c
            nova_letter_bg: rgb(0x29, 0x29, 0x29),  // 字母行底同 alt_fill
            nova_letter_text: rgb(0xff, 0xff, 0xff),// primary 白
            nova_letter_dim: rgb(0x9e, 0x9e, 0x9e), // dim #9e9e9e 未覆盖字母
            // 星语主题默认（nova-ui/src/theme.cc NovaUITheme 构造 / themes/dark.yaml）：
            // font/size = 15 点（96 DPI 下 20px，与候选词默认字号 17px 对应）；0 = 自动。
            nova_font_size: 0.0,
            nova_chip_radius: 6.0,  // shape/chip_radius
            nova_edge: 10.0,        // shape/edge
            nova_chip_padding: 8.0, // shape/chip_padding
            nova_column_gap: 12.0,  // shape/column_gap
            nova_row_height: 1.5,   // shape/row_height
            nova_chip_height: 1.6,  // shape/chip_height
            show_share: true,
        }
    }
}

/// 星语主题 `theme.cc` 的数值字段范围（编辑器/校验共用，照搬 kFields）。
/// `(标签, 最小, 最大, 步长, 单位)`，顺序与 `CandTheme::nova_style_value` / `set_nova_style_value` 一致。
pub const NOVA_STYLE_FIELDS: [(&str, f32, f32, f32, &str); 7] = [
    ("字号", 10.0, 40.0, 1.0, "点"),
    ("词块圆角", 0.0, 16.0, 1.0, "点"),
    ("四周留白", 2.0, 30.0, 1.0, "点"),
    ("词块左右留白", 2.0, 24.0, 1.0, "点"),
    ("词块间距", 0.0, 40.0, 1.0, "点"),
    ("行高", 1.1, 2.5, 0.05, "倍"),
    ("词块高度", 1.1, 2.5, 0.05, "倍"),
];

/// 整句面板可编辑的颜色字段（照星语 `colors/*` 字段表，另含本输入法独立的字母行底色）。
/// 顺序与 `CandTheme::nova_color_at` / `set_nova_color_at` 一致。
pub const NOVA_COLOR_FIELDS: [(&str, &str); 13] = [
    ("普通词块", "普通词块"),
    ("改过的词", "Nova 结合上下文改过的词"),
    ("拿不准的词", "多在打错键时出现"),
    ("选过的词", "用户选过的词"),
    ("词块上的字", "词块上的文字"),
    ("焦点词块", "也是字母行光标的颜色"),
    ("焦点上的字", "焦点词块上的文字"),
    ("备选格", "备选格的底色"),
    ("字母行底色", "原始字母行的底色"),
    ("文字", "备选、字母行里的字"),
    ("次要文字", "序号、没盖到的字母"),
    ("词频比例", "词块下面的百分数"),
    ("分支线", "备选分支连线"),
];

impl CandTheme {
    /// 从 JSON 文本解析主题；缺失字段回落到默认值。
    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str::<Self>(text).map_err(|e| e.to_string())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// 把形状/字号参数钳到星语主题允许的范围，非法值回落默认。
    pub fn sanitize_nova_style(&mut self) {
        let d = Self::default();
        let fix = |v: f32, min: f32, max: f32, fallback: f32| -> f32 {
            if !v.is_finite() {
                fallback
            } else {
                v.clamp(min, max)
            }
        };
        // 字号 0 = 跟随候选词字号；其余按星语范围 10..40 点。
        self.nova_font_size = if !self.nova_font_size.is_finite() {
            0.0
        } else if self.nova_font_size <= 0.0 {
            0.0
        } else {
            self.nova_font_size.clamp(10.0, 40.0)
        };
        self.nova_chip_radius = fix(self.nova_chip_radius, 0.0, 16.0, d.nova_chip_radius);
        self.nova_edge = fix(self.nova_edge, 2.0, 30.0, d.nova_edge);
        self.nova_chip_padding =
            fix(self.nova_chip_padding, 2.0, 24.0, d.nova_chip_padding);
        self.nova_column_gap = fix(self.nova_column_gap, 0.0, 40.0, d.nova_column_gap);
        self.nova_row_height = fix(self.nova_row_height, 1.1, 2.5, d.nova_row_height);
        self.nova_chip_height = fix(self.nova_chip_height, 1.1, 2.5, d.nova_chip_height);
    }

    /// 读取第 `idx` 个可编辑形状/字号参数（0..NOVA_STYLE_FIELDS.len()）。
    /// 字号为 `0`（跟随候选词字号）时返回由 `candidate_font_size` 推导出的等效点数。
    pub fn nova_style_value(&self, idx: usize, candidate_font_size: i32) -> f32 {
        match idx {
            0 => {
                if self.nova_font_size > 0.0 {
                    self.nova_font_size
                } else {
                    let fs = if candidate_font_size > 0 { candidate_font_size } else { 17 };
                    let body_px = ((fs * 20 + 8) / 17).max(12) as f32;
                    (body_px * 3.0 / 4.0).round()
                }
            }
            1 => self.nova_chip_radius,
            2 => self.nova_edge,
            3 => self.nova_chip_padding,
            4 => self.nova_column_gap,
            5 => self.nova_row_height,
            _ => self.nova_chip_height,
        }
    }

    /// 写回第 `idx` 个形状/字号参数，按星语字段范围钳制。
    pub fn set_nova_style_value(&mut self, idx: usize, value: f32) {
        if !value.is_finite() {
            return;
        }
        let Some((_, min, max, _, _)) = NOVA_STYLE_FIELDS.get(idx).copied() else {
            return;
        };
        let v = value.clamp(min, max);
        match idx {
            0 => self.nova_font_size = v,
            1 => self.nova_chip_radius = v,
            2 => self.nova_edge = v,
            3 => self.nova_chip_padding = v,
            4 => self.nova_column_gap = v,
            5 => self.nova_row_height = v,
            6 => self.nova_chip_height = v,
            _ => {}
        }
    }

    /// 读取第 `idx` 个可编辑颜色（0..NOVA_COLOR_FIELDS.len()）。
    pub fn nova_color_at(&self, idx: usize) -> u32 {
        match idx {
            0 => self.nova_blue,
            1 => self.nova_purple,
            2 => self.nova_orange,
            3 => self.nova_green,
            4 => self.nova_chip_text,
            5 => self.nova_focus,
            6 => self.nova_focus_text,
            7 => self.nova_alt_fill,
            8 => self.nova_letter_bg,
            9 => self.nova_letter_text,
            10 => self.nova_letter_dim,
            11 => self.nova_share,
            _ => self.nova_branch,
        }
    }

    /// 写回第 `idx` 个可编辑颜色（`color` 为 Windows COLORREF 0x00BBGGRR）。
    pub fn set_nova_color_at(&mut self, idx: usize, color: u32) {
        let c = color & 0x00FF_FFFF;
        match idx {
            0 => self.nova_blue = c,
            1 => self.nova_purple = c,
            2 => self.nova_orange = c,
            3 => self.nova_green = c,
            4 => self.nova_chip_text = c,
            5 => self.nova_focus = c,
            6 => self.nova_focus_text = c,
            7 => self.nova_alt_fill = c,
            8 => self.nova_letter_bg = c,
            9 => self.nova_letter_text = c,
            10 => self.nova_letter_dim = c,
            11 => self.nova_share = c,
            12 => self.nova_branch = c,
            _ => {}
        }
    }

    /// `#RRGGBB` 文本（供编辑器显示）。
    pub fn color_hex(color: u32) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            color & 0xFF,
            (color >> 8) & 0xFF,
            (color >> 16) & 0xFF
        )
    }

    /// 把整句面板的字号/形状参数与 13 个颜色恢复为星语默认主题值（通用 token 不动）。
    pub fn reset_nova_style_and_colors(&mut self) {
        let d = Self::default();
        self.nova_blue = d.nova_blue;
        self.nova_purple = d.nova_purple;
        self.nova_orange = d.nova_orange;
        self.nova_green = d.nova_green;
        self.nova_focus = d.nova_focus;
        self.nova_chip_text = d.nova_chip_text;
        self.nova_focus_text = d.nova_focus_text;
        self.nova_alt_fill = d.nova_alt_fill;
        self.nova_share = d.nova_share;
        self.nova_branch = d.nova_branch;
        self.nova_letter_bg = d.nova_letter_bg;
        self.nova_letter_text = d.nova_letter_text;
        self.nova_letter_dim = d.nova_letter_dim;
        self.nova_font_size = d.nova_font_size;
        self.nova_chip_radius = d.nova_chip_radius;
        self.nova_edge = d.nova_edge;
        self.nova_chip_padding = d.nova_chip_padding;
        self.nova_column_gap = d.nova_column_gap;
        self.nova_row_height = d.nova_row_height;
        self.nova_chip_height = d.nova_chip_height;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip_and_partial_override() {
        let t = CandTheme::default();
        let json = t.to_json();
        assert!(json.contains("#0067C0") || json.contains("#0067c0"), "{json}");
        let back = CandTheme::from_json(&json).unwrap();
        assert_eq!(back, t);
        // 只覆盖一个字段，其余保持默认
        let partial = CandTheme::from_json(r##"{"accent":"#FF0000"}"##).unwrap();
        assert_eq!(partial.accent, 0x0000FF);
        assert_eq!(partial.bg, t.bg);
        assert_eq!(partial.text, t.text);
    }

    #[test]
    fn bad_hex_is_rejected() {
        assert!(CandTheme::from_json(r#"{"bg":"red"}"#).is_err());
    }

    #[test]
    fn star_theme_shape_fields_default_and_roundtrip() {
        let t = CandTheme::default();
        // 星语 theme.cc 默认值（themes/dark.yaml）
        assert_eq!(t.nova_chip_radius, 6.0);
        assert_eq!(t.nova_edge, 10.0);
        assert_eq!(t.nova_chip_padding, 8.0);
        assert_eq!(t.nova_column_gap, 12.0);
        assert_eq!(t.nova_row_height, 1.5);
        assert_eq!(t.nova_chip_height, 1.6);
        let mut edited = t.clone();
        edited.nova_chip_radius = 10.0;
        edited.nova_edge = 14.0;
        edited.nova_font_size = 18.0;
        let back = CandTheme::from_json(&edited.to_json()).unwrap();
        assert_eq!(back, edited);
        // 旧主题文件（只有颜色）仍能解析，新字段取默认
        let old = CandTheme::from_json(r##"{"nova_blue":"#112233"}"##).unwrap();
        assert_eq!(old.nova_edge, t.nova_edge);
        assert_eq!(old.nova_blue, 0x332211);
    }

    #[test]
    fn star_style_value_setters_clamp_and_font_size_auto() {
        let mut t = CandTheme::default();
        // 字号 0 = 跟随候选词字号：17px → 正文 20px → 15 点
        assert_eq!(t.nova_style_value(0, 17), 15.0);
        assert_eq!(t.nova_style_value(0, 24), 21.0);
        t.set_nova_style_value(0, 99.0);
        assert_eq!(t.nova_font_size, 40.0);
        t.set_nova_style_value(1, 99.0);
        assert_eq!(t.nova_chip_radius, 16.0);
        t.set_nova_style_value(5, 0.1);
        assert_eq!(t.nova_row_height, 1.1);
        t.sanitize_nova_style();
        assert_eq!(t.nova_chip_height, 1.6);
        // 颜色读写
        t.set_nova_color_at(12, 0x112233);
        assert_eq!(t.nova_branch, 0x112233);
        assert_eq!(t.nova_color_at(12), 0x112233);
        assert_eq!(CandTheme::color_hex(0x332211), "#112233");
    }

    #[test]
    fn reset_nova_style_and_colors_keeps_general_tokens() {
        let mut t = CandTheme::default();
        t.accent = 0x0011_2233;
        t.nova_blue = 0x0000_FF00;
        t.nova_branch = 0x00FF_0000;
        t.nova_edge = 25.0;
        t.nova_font_size = 22.0;
        t.reset_nova_style_and_colors();
        let d = CandTheme::default();
        assert_eq!(t.nova_blue, d.nova_blue);
        assert_eq!(t.nova_branch, d.nova_branch);
        assert_eq!(t.nova_edge, d.nova_edge);
        assert_eq!(t.nova_font_size, d.nova_font_size);
        assert_eq!(t.accent, 0x0011_2233, "通用 token 不受重置影响");
    }
}
