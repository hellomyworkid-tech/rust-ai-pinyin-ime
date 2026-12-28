import XCTest

/// 添加词条录入栏的纯逻辑：编码规范化、大小写转换、保存前校验
final class UserWordDraftTests: XCTestCase {
    func testNormalizedCodeKeepsAlphanumericsLowercased() {
        XCTAssertEqual(UserWordDraft.normalizedCode("GitHub"), "github")
        XCTAssertEqual(UserWordDraft.normalizedCode("shu'ru'fa"), "shurufa")
        XCTAssertEqual(UserWordDraft.normalizedCode("  ni hao  "), "nihao")
        XCTAssertEqual(UserWordDraft.normalizedCode("中文"), "")
    }

    func testIsValidCode() {
        XCTAssertTrue(UserWordDraft.isValidCode("github"))
        XCTAssertTrue(UserWordDraft.isValidCode("shu'ru'fa"))
        XCTAssertTrue(UserWordDraft.isValidCode("abc123"))
        XCTAssertTrue(UserWordDraft.isValidCode("  github  "))
        XCTAssertFalse(UserWordDraft.isValidCode(""))
        XCTAssertFalse(UserWordDraft.isValidCode("   "))
        XCTAssertFalse(UserWordDraft.isValidCode("git hub"))
        XCTAssertFalse(UserWordDraft.isValidCode("git-hub"))
        XCTAssertFalse(UserWordDraft.isValidCode("中文"))
    }

    func testShowsCaseControlOnlyForAsciiWords() {
        XCTAssertTrue(UserWordDraft.showsCaseControl(for: ""), "空串也显示，让用户先选档位再打字")
        XCTAssertTrue(UserWordDraft.showsCaseControl(for: "github"))
        XCTAssertTrue(UserWordDraft.showsCaseControl(for: "GitHub"))
        XCTAssertTrue(UserWordDraft.showsCaseControl(for: "v2"))
        XCTAssertFalse(UserWordDraft.showsCaseControl(for: "输入法"))
        XCTAssertFalse(UserWordDraft.showsCaseControl(for: "AI选词"))
    }

    func testHasToggleableLetter() {
        XCTAssertTrue(UserWordDraft.hasToggleableLetter("github"))
        XCTAssertTrue(UserWordDraft.hasToggleableLetter("GitHub"))
        XCTAssertFalse(UserWordDraft.hasToggleableLetter(""))
        XCTAssertFalse(UserWordDraft.hasToggleableLetter("123"))
        XCTAssertFalse(UserWordDraft.hasToggleableLetter("输入法"))
    }

    func testApplyingCaseModes() {
        XCTAssertEqual(UserWordDraft.applying(.lower, to: "GitHub"), "github")
        XCTAssertEqual(UserWordDraft.applying(.capitalized, to: "github"), "Github")
        XCTAssertEqual(UserWordDraft.applying(.upper, to: "github"), "GITHUB")
        XCTAssertEqual(UserWordDraft.applying(.capitalized, to: ""), "")
        XCTAssertEqual(UserWordDraft.applying(.upper, to: "输入法"), "输入法", "中文词不受大小写档位影响")
    }

    func testTogglingSingleLetterCase() {
        XCTAssertEqual(UserWordDraft.togglingCase("github", at: 0), "Github")
        XCTAssertEqual(UserWordDraft.togglingCase("github", at: 3), "gitHub")
        XCTAssertEqual(UserWordDraft.togglingCase("GitHub", at: 3), "Github")
        XCTAssertEqual(UserWordDraft.togglingCase("ab1", at: 2), "ab1", "数字不能切大小写")
        XCTAssertEqual(UserWordDraft.togglingCase("github", at: 99), "github", "越界原样返回")
    }

    func testValidationError() {
        XCTAssertEqual(UserWordDraft.validationError(code: "", word: "GitHub"), "请先填写编码")
        XCTAssertEqual(UserWordDraft.validationError(code: "git hub", word: "GitHub"), "编码只能包含字母和数字")
        XCTAssertEqual(UserWordDraft.validationError(code: "github", word: ""), "请先填写词条")
        XCTAssertEqual(
            UserWordDraft.validationError(code: "github", word: "github"),
            "全小写英文直接输入即可，无需添加"
        )
        XCTAssertNil(UserWordDraft.validationError(code: "github", word: "GitHub"))
        XCTAssertNil(UserWordDraft.validationError(code: "github", word: "GitHub"))
        XCTAssertNil(UserWordDraft.validationError(code: "shurufa", word: "输入法"))
        XCTAssertNil(UserWordDraft.validationError(code: "gh", word: "github"), "词与编码不同的小写英文可以加")
        XCTAssertNil(UserWordDraft.validationError(code: "github", word: "github2"))
        XCTAssertNil(UserWordDraft.validationError(code: " shu'ru'fa ", word: "输入法"))
    }
}
