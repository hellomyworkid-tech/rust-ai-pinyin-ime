import XCTest

final class SyncEnvelopeTests: XCTestCase {
    func testSealOpenRoundTrip() throws {
        let plain = Data(#"{"version":1,"payload":{"hello":"同步加密"}}"#.utf8)
        let sealed = try SyncEnvelope.seal(plain, file: "common.json", passphrase: "correct horse battery staple")
        let text = String(data: sealed, encoding: .utf8)
        XCTAssertTrue(text?.hasPrefix(SyncEnvelope.prefix) == true)
        XCTAssertFalse(text?.contains("同步加密") == true)
        let opened = try SyncEnvelope.open(sealed, file: "common.json", passphrase: "correct horse battery staple")
        XCTAssertEqual(opened, plain)
    }

    func testRejectsWrongPassphraseAndWrongFile() throws {
        let sealed = try SyncEnvelope.seal(Data("payload".utf8), file: "phrases.json", passphrase: "pass-1")
        XCTAssertThrowsError(try SyncEnvelope.open(sealed, file: "phrases.json", passphrase: "pass-2"))
        XCTAssertThrowsError(try SyncEnvelope.open(sealed, file: "clipboard.json", passphrase: "pass-1"))
    }

    func testDetectsLegacyPlaintext() {
        XCTAssertFalse(SyncEnvelope.isEnvelope(Data(#"{"version":1}"#.utf8)))
    }

    /// Windows 端（Rust aes-gcm）生成并验证过的真实密文向量：固定 salt/nonce，
    /// 明文 {"version":1,"payload":{"hello":"同步加密"}}，口令 correct horse battery staple，
    /// 文件 common.json。iOS 必须能解开它——这是两端互通的关键回归测试。
    func testOpensWindowsGeneratedEnvelope() throws {
        let vector = "AIPINYIN-SYNC-ENC1:AAECAwQFBgcICQoLDA0ODwABAgMEBQYHCAkKC4XVlc2BDRlkhYgZXBYAPUBJiiwT6zjGvHLseasKbuN-oJaDxvz2oPxvD-NgDu86EHBVO1HQFOHm8kDQBwW-dY4"
        let opened = try SyncEnvelope.open(Data(vector.utf8), file: "common.json",
                                           passphrase: "correct horse battery staple")
        XCTAssertEqual(String(data: opened, encoding: .utf8),
                       #"{"version":1,"payload":{"hello":"同步加密"}}"#)
    }

    /// seal 出的信封 raw 结构必须是 salt[16] || nonce[12] || ciphertext || tag，nonce 只出现一次。
    /// 旧实现误用 CryptoKit 的 combined（自带 nonce）导致 nonce 重复，Windows 端解不开。
    func testSealedEnvelopeHasSingleNonce() throws {
        let sealed = try SyncEnvelope.seal(Data("payload".utf8), file: "common.json", passphrase: "pass")
        let text = String(data: sealed, encoding: .utf8)!
        let encoded = String(text.dropFirst(SyncEnvelope.prefix.count))
        var base64 = encoded.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        base64 += String(repeating: "=", count: (4 - base64.count % 4) % 4)
        let raw = Data(base64Encoded: base64)!
        // AES-GCM tag 16 字节 + 明文 7 字节 = token 23 字节；加上 salt16 + nonce12 = raw 51 字节。
        // 若 nonce 重复，raw 会是 63 字节（多出 12）。
        XCTAssertEqual(raw.count, 16 + 12 + 7 + 16)
        // 解包后正文能自洽解开，证明结构自洽
        let opened = try SyncEnvelope.open(sealed, file: "common.json", passphrase: "pass")
        XCTAssertEqual(opened, Data("payload".utf8))
    }
}
