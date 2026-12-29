import XCTest

final class PunctuationMapTests: XCTestCase {
    private func chinese(_ ascii: String, after context: String? = nil) -> String {
        PunctuationMap.output(for: ascii, chineseMode: true, contextBefore: context)
    }

    func testChineseModeMapsToFullWidth() {
        let expected: [String: String] = [
            ",": "，", ".": "。", "?": "？", "!": "！", ":": "：", ";": "；",
            "(": "（", ")": "）", "[": "【", "]": "】", "<": "《", ">": "》",
            "\\": "、", "^": "……", "_": "——", "~": "～", "$": "￥", "`": "·",
        ]
        for (ascii, full) in expected {
            XCTAssertEqual(chinese(ascii), full, ascii)
        }
    }

    func testDigitsAndPlainSymbolsAreUnchanged() {
        for s in ["0", "7", "#", "%", "+", "=", "@", "&", "*", "/", "-", "|"] {
            XCTAssertEqual(chinese(s), s)
        }
    }

    func testEnglishModeIsAscii() {
        for s in [",", ".", "?", "\"", "'", "\\", "^"] {
            XCTAssertEqual(PunctuationMap.output(for: s, chineseMode: false, contextBefore: nil), s)
            XCTAssertEqual(PunctuationMap.label(for: s, chineseMode: false), s)
        }
    }

    func testQuotesPairWithContext() {
        XCTAssertEqual(chinese("\""), "“")
        XCTAssertEqual(chinese("\"", after: "他说：“你好"), "”")
        XCTAssertEqual(chinese("\"", after: "“你好”，然后"), "“")
        XCTAssertEqual(chinese("'", after: "‘甲"), "’")
        XCTAssertEqual(chinese("'", after: "“甲"), "‘", "单双引号各自配对")
    }

    func testLabels() {
        XCTAssertEqual(PunctuationMap.label(for: ",", chineseMode: true), "，")
        XCTAssertEqual(PunctuationMap.label(for: "\"", chineseMode: true), "“”")
        XCTAssertEqual(PunctuationMap.label(for: "1", chineseMode: true), "1")
        XCTAssertEqual(PunctuationMap.label(for: "...", chineseMode: true), "……")
        XCTAssertEqual(PunctuationMap.label(for: "...", chineseMode: false), "...")
        XCTAssertEqual(PunctuationMap.output(for: "“", chineseMode: true, contextBefore: "“甲"), "“", "独立左引号键固定输出左引号")
        XCTAssertEqual(PunctuationMap.output(for: "”", chineseMode: true, contextBefore: nil), "”", "独立右引号键固定输出右引号")
        XCTAssertEqual(PunctuationMap.output(for: "“", chineseMode: false, contextBefore: nil), "\"")
        XCTAssertEqual(PunctuationMap.output(for: "”", chineseMode: false, contextBefore: nil), "'")
        XCTAssertEqual(PunctuationMap.subLabel(for: ".", chineseMode: true), "。")
        XCTAssertEqual(PunctuationMap.subLabel(for: "\\", chineseMode: true), "、")
        XCTAssertEqual(PunctuationMap.subLabel(for: "?", chineseMode: true), "?")
        XCTAssertEqual(PunctuationMap.subLabel(for: "”", chineseMode: false), "'")
    }

    func testSmartColonAndDotForTimeDecimalIPAndHostPort() {
        // 时间与比例：12:00 / 23:59:59 / 16:9
        XCTAssertEqual(chinese(":", after: "12"), ":")
        XCTAssertEqual(chinese(":", after: "现在是12"), ":")
        XCTAssertEqual(chinese(":", after: "23:59"), ":")
        // 主机端口、协议、命名空间：localhost:8080 / https:// / std::
        XCTAssertEqual(chinese(":", after: "localhost"), ":")
        XCTAssertEqual(chinese(":", after: "访问localhost"), ":")
        XCTAssertEqual(chinese(":", after: "https"), ":")
        XCTAssertEqual(chinese(":", after: "std:"), ":")
        // 普通中文后保持全角冒号
        XCTAssertEqual(chinese(":", after: "注意"), "：")
        XCTAssertEqual(chinese(":", after: "localhost "), "：")

        // 小数、IP、版本号：3.14 / 192.168.1.1 / v1.0.2
        XCTAssertEqual(chinese(".", after: "3"), ".")
        XCTAssertEqual(chinese(".", after: "圆周率3"), ".")
        XCTAssertEqual(chinese(".", after: "192.168.1"), ".")
        XCTAssertEqual(chinese(".", after: "版本v1"), ".")
        // 域名、邮箱、路径与纯 ASCII 输入
        XCTAssertEqual(chinese(".", after: "github"), ".")
        XCTAssertEqual(chinese(".", after: "打开www"), ".")
        XCTAssertEqual(chinese(".", after: "打开https://github"), ".")
        XCTAssertEqual(chinese(".", after: "发到user@gmail"), ".")
        XCTAssertEqual(chinese(".", after: "编辑src/main"), ".")
        // 中文句末英文名词 / 整点时间默认保持中文句号，避免误伤「我买了iPhone。」「现在12:00。」
        XCTAssertEqual(chinese(".", after: "我买了iPhone"), "。")
        XCTAssertEqual(chinese(".", after: "现在12:00"), "。")
        XCTAssertTrue(PunctuationMap.canRetroactivelyConvertDot(contextBefore: "打开GitHub"))
        XCTAssertTrue(PunctuationMap.canRetroactivelyConvertDot(contextBefore: "现在12:00"))
        XCTAssertTrue(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "com"))
        XCTAssertTrue(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "500"))
        XCTAssertTrue(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "AI"))
        XCTAssertTrue(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "MD"))
        XCTAssertFalse(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "Apple"))
        XCTAssertFalse(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "太好用了"))
        XCTAssertFalse(PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: "iPad也不错"))
    }

    func testSmartURLQueryBracketsQuotesAndIdentifiersWithoutHurtingChineseProse() {
        // 活跃 URL 查询串保持半角 ? / , / ;，空格断开后立即恢复中文标点
        XCTAssertEqual(chinese("?", after: "访问https://github.com/a/b"), "?")
        XCTAssertEqual(chinese("?", after: "请求localhost:8080/api"), "?")
        XCTAssertEqual(chinese("?", after: "访问https://github.com/a/b "), "？")
        // 普通中文夹数字 / 日期 / 路径后的逗号和问号绝不误转半角
        XCTAssertEqual(chinese(",", after: "买了3"), "，")
        XCTAssertEqual(chinese(",", after: "圆周率是3.14"), "，")
        XCTAssertEqual(chinese(",", after: "今天是11/29"), "，")
        XCTAssertEqual(chinese("?", after: "今天是11/29"), "？")
        XCTAssertEqual(chinese(",", after: "编辑src/main.rs"), "，")
        XCTAssertEqual(chinese("?", after: "打开github.com"), "？")

        // 英文缩写撇号与下划线标识符
        XCTAssertEqual(chinese("'", after: "don"), "'")
        XCTAssertEqual(chinese("'", after: "Swift"), "'")
        XCTAssertEqual(chinese("_", after: "user"), "_")
        XCTAssertEqual(chinese("_", after: "你好"), "——")

        // 括号智能配对与函数调用参数逗号（含中文注释的半角括号内仍保持中文逗号）
        XCTAssertEqual(chinese("(", after: "print"), "(")
        XCTAssertEqual(chinese("(", after: "调用console.log"), "(")
        XCTAssertEqual(chinese("(", after: "我买了iPhone"), "（")
        XCTAssertEqual(chinese(",", after: "print(1"), ",")
        XCTAssertEqual(chinese(",", after: "(注：买了3"), "，")
        XCTAssertEqual(chinese(")", after: "print(1, 2"), ")")
        XCTAssertEqual(chinese(")", after: "(中文"), ")")
        XCTAssertEqual(chinese(")", after: "（abc"), "）")
        XCTAssertEqual(chinese("]", after: "[1, 2"), "]")
        XCTAssertEqual(chinese("]", after: "【标题"), "】")
        XCTAssertEqual(chinese(">", after: "Vec<u8"), ">")
        XCTAssertEqual(chinese(">", after: "《三体"), "》")

        // 代码双引号配对不影响中文引号（含前文孤立英寸引号 27" 不污染后续中文引号）
        XCTAssertEqual(chinese("\"", after: "id="), "\"")
        XCTAssertEqual(chinese("\"", after: "id=\"123"), "\"")
        XCTAssertEqual(chinese("\"", after: "买了27\"显示器，他说"), "“")
    }
}
