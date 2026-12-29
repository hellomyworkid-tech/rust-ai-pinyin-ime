import Foundation
import CryptoKit
import CommonCrypto
import Security

/// Windows / iOS 共用的同步信封协议。
///
/// `AIPINYIN-SYNC-ENC1:` + base64url(salt[16] || nonce[12] || AES-256-GCM 密文)
/// 密钥由同步加密口令经 PBKDF2-HMAC-SHA256 派生，口令只保存在本机，不上传 WebDAV。
enum SyncEnvelope {
    static let prefix = "AIPINYIN-SYNC-ENC1:"
    private static let saltLength = 16
    private static let nonceLength = 12
    private static let iterations: UInt32 = 120_000

    static func isEnvelope(_ data: Data) -> Bool {
        guard let text = String(bytes: data.prefix(prefix.utf8.count), encoding: .utf8) else { return false }
        return text == prefix
    }

    static func seal(_ plaintext: Data, file: String, passphrase: String) throws -> Data {
        guard !passphrase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw SyncError.message("请先设置同步加密口令")
        }
        let salt = try randomBytes(saltLength)
        let nonceData = try randomBytes(nonceLength)
        let key = try deriveKey(passphrase: passphrase, salt: salt)
        let nonce = try AES.GCM.Nonce(data: nonceData)
        let sealed = try AES.GCM.seal(
            plaintext,
            using: key,
            nonce: nonce,
            authenticating: aad(file: file)
        )
        var raw = Data()
        raw.append(salt)
        raw.append(nonceData)
        // 协议是 salt[16] || nonce[12] || ciphertext || tag，nonce 只出现一次。
        // CryptoKit 的 sealed.combined 自带 nonce（nonce||ciphertext||tag），
        // 这里若用 combined 会让 nonce 重复，Windows 端按协议解析就解不开。
        raw.append(sealed.ciphertext)
        raw.append(sealed.tag)
        return Data((prefix + base64URLEncode(raw)).utf8)
    }

    static func open(_ data: Data, file: String, passphrase: String) throws -> Data {
        guard !passphrase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw SyncError.message("请先设置同步加密口令")
        }
        guard let text = String(data: data, encoding: .utf8), text.hasPrefix(prefix) else {
            throw SyncError.message("网盘上的 \(file) 不是有效的同步密文")
        }
        let encoded = String(text.dropFirst(prefix.count))
        let raw = try base64URLDecode(encoded)
        guard raw.count >= saltLength + nonceLength + 16 else {
            throw SyncError.message("网盘上的 \(file) 同步密文不完整")
        }
        let salt = raw.subdata(in: 0..<saltLength)
        let nonceData = raw.subdata(in: saltLength..<(saltLength + nonceLength))
        let token = raw.subdata(in: (saltLength + nonceLength)..<raw.count)
        let key = try deriveKey(passphrase: passphrase, salt: salt)
        let nonce = try AES.GCM.Nonce(data: nonceData)
        let auth = aad(file: file)
        do {
            // 新协议（与 Windows 一致）：token = ciphertext || tag（末尾 16 字节是 tag）
            let ciphertext = token.subdata(in: 0..<(token.count - 16))
            let tag = token.subdata(in: (token.count - 16)..<token.count)
            let box = try AES.GCM.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
            return try AES.GCM.open(box, using: key, authenticating: auth)
        } catch {
            // 兼容旧版 iOS 自己 seal 的密文：token = nonce(12) || ciphertext || tag
            // （旧 seal 误用了 combined，导致 nonce 重复）。老数据仍可读，下次同步会重写为新格式。
            if let legacy = try? AES.GCM.SealedBox(combined: token),
               let plain = try? AES.GCM.open(legacy, using: key, authenticating: auth) {
                return plain
            }
            throw SyncError.message("\(file) 解密失败，请确认两端使用了相同的同步加密口令")
        }
    }

    private static func aad(file: String) -> Data {
        Data("aipinyin-sync-v1:\(file)".utf8)
    }

    private static func randomBytes(_ count: Int) throws -> Data {
        var bytes = [UInt8](repeating: 0, count: count)
        let status = bytes.withUnsafeMutableBytes { buffer in
            guard let base = buffer.baseAddress else { return errSecParam }
            return SecRandomCopyBytes(kSecRandomDefault, count, base)
        }
        guard status == errSecSuccess else {
            throw SyncError.message("生成同步加密随机数失败")
        }
        return Data(bytes)
    }

    private static func deriveKey(passphrase: String, salt: Data) throws -> SymmetricKey {
        let passwordBytes = Array(passphrase.utf8)
        var keyBytes = [UInt8](repeating: 0, count: 32)
        let status = passwordBytes.withUnsafeBytes { passwordBuffer in
            salt.withUnsafeBytes { saltBuffer in
                CCKeyDerivationPBKDF(
                    CCPBKDFAlgorithm(kCCPBKDF2),
                    passwordBuffer.baseAddress?.assumingMemoryBound(to: CChar.self),
                    passwordBytes.count,
                    saltBuffer.baseAddress?.assumingMemoryBound(to: UInt8.self),
                    salt.count,
                    CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA256),
                    iterations,
                    &keyBytes,
                    keyBytes.count
                )
            }
        }
        guard status == kCCSuccess else {
            throw SyncError.message("同步加密口令派生失败")
        }
        return SymmetricKey(data: Data(keyBytes))
    }

    private static func base64URLEncode(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    private static func base64URLDecode(_ value: String) throws -> Data {
        var base64 = value
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        let padding = (4 - base64.count % 4) % 4
        if padding > 0 { base64 += String(repeating: "=", count: padding) }
        guard let data = Data(base64Encoded: base64) else {
            throw SyncError.message("同步密文格式错误")
        }
        return data
    }
}
