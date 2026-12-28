//! 跨设备 WebDAV 同步（设置 / 常用语 / 剪贴板 / 用户词）。
//!
//! 与 iOS 键盘使用同一套远端 JSON 协议，同步目录固定为用户填写的 WebDAV 地址下的
//! `aipinyin-sync/`：
//! - `common.json`：跨平台公共设置（双拼方案 + 模糊音，iOS 与 Windows 都读写）
//! - `settings-pc.json`：Windows 输入设置（双拼、模糊音、候选排列/模式/外观，不含 API Key）
//! - `settings-ios.json`：iOS 键盘设置（由 iOS 端维护，Windows 不读不写）
//! - `phrases.json` / `clipboard.json` / `userwords.json`：条目集合（LWW + 删除墓碑）
//!
//! 本机状态文件 `sync_state.json` 保存上次成功同步的基线，用于字段级 / 条目级三方合并与删除传播；
//! 配置文件 `sync_config.json` 保存地址、账号、密码、同步加密口令、勾选项与上次同步结果。
//! 远端文件使用 AES-256-GCM 信封加密，WebDAV 服务端只见到密文；旧版明文文件可读，下次同步强制迁移为密文。
//! 仅支持 https://，自动同步或手动同步都会先检查配置是否填写了加密口令。

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use pbkdf2::pbkdf2_hmac_array;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ime_core::{FuzzyPinyinConfig, ShuangpinScheme};
use ime_session::{CandidateAppearance, CandidateLayout, CandidateMode, ImePersistentConfig};

const DEVICE_NAME: &str = "Windows";
const SETTINGS_PC_FILE: &str = "settings-pc.json";
const COMMON_FILE: &str = "common.json";
const PHRASES_FILE: &str = "phrases.json";
const CLIPBOARD_FILE: &str = "clipboard.json";
const USER_WORDS_FILE: &str = "userwords.json";

const MAX_PHRASES: usize = 200;
const MAX_CLIPBOARD: usize = 60;
const MAX_CLIPBOARD_TEXT: usize = 4000;
const TOMBSTONE_KEEP_MS: i64 = 30 * 24 * 3600 * 1000;
const MAX_TOMBSTONES: usize = 400;

/// 远端密文信封前缀。云端只看到这个前缀和 base64url 密文，不再看到 JSON 明文。
const ENVELOPE_PREFIX: &str = "AIPINYIN-SYNC-ENC1:";
const ENVELOPE_SALT_LEN: usize = 16;
const ENVELOPE_NONCE_LEN: usize = 12;
const PBKDF2_ITERATIONS: u32 = 120_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 同步加密信封（Windows / iOS 共用协议）
//
// 文件内容：`AIPINYIN-SYNC-ENC1:` + base64url(salt[16] || nonce[12] || AES-256-GCM 密文)
// 密钥：PBKDF2-HMAC-SHA256(同步加密口令, salt, 120000) -> 32 字节
// AAD：`aipinyin-sync-v1:<文件名>`，防止把 A 文件的密文重放到 B 文件。
// 同步加密口令只保存在本机，不上传 WebDAV；WebDAV 端始终只见密文。
// ---------------------------------------------------------------------------

fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let bits = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((bits >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((bits >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((bits >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(bits & 0x3F) as usize] as char);
        }
    }
    out
}

fn base64url_decode(input: &str) -> Result<Vec<u8>, String> {
    fn value(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for c in input.bytes() {
        if c == b'=' {
            break;
        }
        let v = value(c).ok_or_else(|| "同步密文包含非法字符".to_string())?;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= if bits == 0 { 0 } else { (1u32 << bits) - 1 };
        }
    }
    if bits >= 6 || acc != 0 {
        return Err("同步密文长度不合法".to_string());
    }
    Ok(out)
}

fn envelope_aad(file: &str) -> Vec<u8> {
    format!("aipinyin-sync-v1:{file}").into_bytes()
}

fn derive_envelope_key(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    pbkdf2_hmac_array::<Sha256, 32>(passphrase.as_bytes(), salt, PBKDF2_ITERATIONS)
}

fn encrypt_envelope(plaintext: &[u8], file: &str, passphrase: &str) -> Result<Vec<u8>, String> {
    if passphrase.trim().is_empty() {
        return Err("请先设置同步加密口令".to_string());
    }
    let mut salt = [0u8; ENVELOPE_SALT_LEN];
    let mut nonce = [0u8; ENVELOPE_NONCE_LEN];
    getrandom::getrandom(&mut salt).map_err(|e| format!("生成同步加密盐失败：{e}"))?;
    getrandom::getrandom(&mut nonce).map_err(|e| format!("生成同步加密随机数失败：{e}"))?;
    let key = derive_envelope_key(passphrase, &salt);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| "初始化同步加密失败".to_string())?;
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &envelope_aad(file),
            },
        )
        .map_err(|_| "同步数据加密失败".to_string())?;
    let mut raw = Vec::with_capacity(salt.len() + nonce.len() + ciphertext.len());
    raw.extend_from_slice(&salt);
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&ciphertext);
    let mut out = ENVELOPE_PREFIX.as_bytes().to_vec();
    out.extend_from_slice(base64url_encode(&raw).as_bytes());
    Ok(out)
}

fn decrypt_envelope(data: &[u8], file: &str, passphrase: &str) -> Result<Vec<u8>, String> {
    if passphrase.trim().is_empty() {
        return Err("请先设置同步加密口令".to_string());
    }
    let text = std::str::from_utf8(data)
        .map_err(|_| format!("网盘上的 {file} 不是有效的同步密文"))?;
    let encoded = text
        .strip_prefix(ENVELOPE_PREFIX)
        .ok_or_else(|| format!("网盘上的 {file} 不是有效的同步密文"))?;
    let raw = base64url_decode(encoded)
        .map_err(|_| format!("网盘上的 {file} 同步密文格式错误"))?;
    if raw.len() < ENVELOPE_SALT_LEN + ENVELOPE_NONCE_LEN + 16 {
        return Err(format!("网盘上的 {file} 同步密文不完整"));
    }
    let salt = &raw[..ENVELOPE_SALT_LEN];
    let nonce = &raw[ENVELOPE_SALT_LEN..ENVELOPE_SALT_LEN + ENVELOPE_NONCE_LEN];
    let token = &raw[ENVELOPE_SALT_LEN + ENVELOPE_NONCE_LEN..];
    let key = derive_envelope_key(passphrase, salt);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| "初始化同步解密失败".to_string())?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: token,
                aad: &envelope_aad(file),
            },
        )
        .map_err(|_| format!("{file} 解密失败，请确认两端使用了相同的同步加密口令"))
}

fn read_remote_bytes(client: &WebDavClient, file: &str) -> Result<Option<(Vec<u8>, bool)>, String> {
    let Some(data) = client.get(file)? else {
        return Ok(None);
    };
    if data.is_empty() {
        return Ok(None);
    }
    if data.starts_with(ENVELOPE_PREFIX.as_bytes()) {
        let plain = decrypt_envelope(&data, file, &client.passphrase)?;
        Ok(Some((plain, false)))
    } else {
        // 旧版明文文件仍可读，下一次同步会强制写成密文。
        Ok(Some((data, true)))
    }
}

fn write_remote_bytes(client: &WebDavClient, file: &str, plaintext: &[u8]) -> Result<(), String> {
    let data = encrypt_envelope(plaintext, file, &client.passphrase)?;
    client.put(file, &data)
}

pub fn data_dir() -> PathBuf {
    ImePersistentConfig::default_config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn config_path() -> PathBuf {
    data_dir().join("sync_config.json")
}

fn state_path() -> PathBuf {
    data_dir().join("sync_state.json")
}

fn phrases_path() -> PathBuf {
    data_dir().join("phrases.json")
}

fn clipboard_path() -> PathBuf {
    data_dir().join("clipboard.json")
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(value) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

// ---------------------------------------------------------------------------
// 本机同步配置
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    pub url: String,
    pub username: String,
    pub password: String,
    /// 同步加密口令：只保存在本机，不上传 WebDAV；两端必须一致才能解密。
    pub encryption_passphrase: String,
    pub sync_settings: bool,
    pub sync_phrases: bool,
    pub sync_clipboard: bool,
    pub sync_user_words: bool,
    /// 是否自动同步（后台静默执行；数据变化后延迟同步，并定期检查远端）
    pub auto_sync: bool,
    /// 上次成功同步的时间（Unix 毫秒）
    pub last_sync_at: i64,
    pub last_result: String,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            username: String::new(),
            password: String::new(),
            encryption_passphrase: String::new(),
            sync_settings: true,
            sync_phrases: true,
            sync_clipboard: true,
            sync_user_words: true,
            auto_sync: true,
            last_sync_at: 0,
            last_result: String::new(),
        }
    }
}

impl SyncConfig {
    pub fn load() -> Self {
        std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = config_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let path = config_path();
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, bytes).map_err(|e| format!("写入同步配置失败：{e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("写入同步配置失败：{e}"))
    }

    pub fn normalized_url(&self) -> String {
        self.url.trim().trim_end_matches('/').to_string()
    }

    pub fn is_valid(&self) -> bool {
        let base = self.normalized_url();
        let rest = base.strip_prefix("https://").unwrap_or("");
        let host = rest.split('/').next().unwrap_or("");
        !host.is_empty()
            && !self.username.trim().is_empty()
            && !self.encryption_passphrase.trim().is_empty()
    }

    pub fn has_any_category(&self) -> bool {
        self.sync_settings || self.sync_phrases || self.sync_clipboard || self.sync_user_words
    }
}

// ---------------------------------------------------------------------------
// 本机数据文件（常用语 / 剪贴板）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PcPhrase {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PcClipboardEntry {
    pub id: String,
    pub text: String,
    /// 记录时间（Unix 毫秒）
    #[serde(default)]
    pub date: i64,
    #[serde(default)]
    pub pinned: bool,
    /// 来自哪台设备（Windows / iOS）；本机新增为空，面板不显示本机标识
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

pub fn load_phrases() -> Vec<PcPhrase> {
    let mut items: Vec<PcPhrase> = std::fs::read_to_string(phrases_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<PcPhrase>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.text.trim().is_empty())
        .collect();
    if migrate_ids(&mut items, |p| &mut p.id) {
        save_phrases(&items);
    }
    items
}

fn save_phrases(items: &[PcPhrase]) {
    write_json_atomic(&phrases_path(), &items);
}

pub fn load_clipboard() -> Vec<PcClipboardEntry> {
    let mut items: Vec<PcClipboardEntry> = std::fs::read_to_string(clipboard_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<PcClipboardEntry>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.text.trim().is_empty())
        .collect();
    if migrate_ids(&mut items, |e| &mut e.id) {
        save_clipboard(&items);
    }
    items
}

fn save_clipboard(items: &[PcClipboardEntry]) {
    write_json_atomic(&clipboard_path(), &items);
}

// ---------------------------------------------------------------------------
// 本机常用语 / 剪贴板的增删改（面板与设置共用，落盘文件与同步共用）
// ---------------------------------------------------------------------------

static NEXT_LOCAL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 生成 UUID v4（大写、带连字符）。
///
/// 同步条目的 `key` 必须用 UUID：iOS 端 `Phrase.id` / `ClipboardEntry.id` 是 `UUID`，
/// 非 UUID 的 key（旧版 Windows 的 `phrase-<ms>-<seq>` / `clip-<ms>-<seq>`）会被 iOS
/// 在重建本地列表时丢弃，下一次同步就会把远端条目当成本机删除写成墓碑，
/// 导致 Windows 新增的常用语 / 剪贴板在 iOS 同步后被清掉。
fn new_uuid() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        // 随机源不可用时退回时间戳 + 序列 + 进程号混合，仍保持合法 UUID 形状
        let seq = NEXT_LOCAL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u128;
        let mixed = ((now_ms() as u128) << 32) ^ (seq << 8) ^ (std::process::id() as u128);
        bytes.copy_from_slice(&mixed.to_be_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_uuid(&bytes)
}

fn format_uuid(bytes: &[u8; 16]) -> String {
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn fnv1a64(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = seed;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// 旧版非 UUID 本地 ID（`phrase-<ms>-<seq>` / `clip-<ms>-<seq>`）→ 确定性 UUID。
/// 与 iOS `SyncEngine.legacyKeyUUID` 使用同一算法（FNV-1a 64 双种子 + 大端拼接），
/// 两端各自迁移同一个旧 key 会得到同一个 UUID，不会产生重复条目。
fn legacy_uuid(id: &str) -> String {
    let bytes = id.as_bytes();
    let high = fnv1a64(bytes, 0xcbf2_9ce4_8422_2325);
    let low = fnv1a64(bytes, 0x8422_2325_cbf2_9ce4);
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&high.to_be_bytes());
    raw[8..].copy_from_slice(&low.to_be_bytes());
    raw[6] = (raw[6] & 0x0f) | 0x50;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    format_uuid(&raw)
}

/// 是否为标准 8-4-4-4-12 十六进制 UUID 字符串（大小写均可）
fn is_uuid_string(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, b) in bytes.iter().enumerate() {
        let ok = match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        };
        if !ok {
            return false;
        }
    }
    true
}

/// 把历史遗留的非 UUID / 重复 / 空 ID 迁移成 UUID，返回是否有改动。
/// 旧版 Windows 用 `phrase-<ms>-<seq>` / `clip-<ms>-<seq>`，与 iOS 同步会丢数据；
/// 非 UUID 的旧 ID 按确定性映射（`legacy_uuid`）迁移，保证与 iOS 换算结果一致，
/// 重复 / 空 ID 只能用新的随机 UUID。
fn migrate_ids<T, F>(items: &mut [T], mut id_of: F) -> bool
where
    F: FnMut(&mut T) -> &mut String,
{
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut changed = false;
    for item in items.iter_mut() {
        let id = id_of(item);
        if !is_uuid_string(id) {
            let derived = if id.trim().is_empty() {
                new_uuid()
            } else {
                legacy_uuid(id)
            };
            let next = if seen.contains(&derived) {
                new_uuid()
            } else {
                derived
            };
            *id = next;
            seen.insert(id.clone());
            changed = true;
        } else if !seen.insert(id.clone()) {
            *id = new_uuid();
            seen.insert(id.clone());
            changed = true;
        }
    }
    changed
}

/// 清掉首尾空白后过长的剪贴板文本截到上限（按字符计，避免截断 UTF-8）
fn cap_clipboard_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() > MAX_CLIPBOARD_TEXT {
        trimmed.chars().take(MAX_CLIPBOARD_TEXT).collect()
    } else {
        trimmed.to_string()
    }
}

/// 超过条数上限时从最旧的未锁定项开始挤掉；全锁定时才按最旧硬挤（与 iOS ClipboardStore 一致）
fn evict_clipboard_overflow(entries: &mut Vec<PcClipboardEntry>) {
    let mut overflow = entries.len().saturating_sub(MAX_CLIPBOARD);
    let mut i = entries.len();
    while overflow > 0 && i > 0 {
        i -= 1;
        if !entries[i].pinned {
            entries.remove(i);
            overflow -= 1;
        }
    }
    while entries.len() > MAX_CLIPBOARD {
        entries.pop();
    }
}

/// 把一条文本并进剪贴板历史：相同内容提到最前并保留锁定状态，首条相同则不动
fn merge_clipboard_text(entries: &mut Vec<PcClipboardEntry>, text: &str, now: i64) -> bool {
    let capped = cap_clipboard_text(text);
    if capped.is_empty() {
        return false;
    }
    if entries.first().map(|e| e.text == capped).unwrap_or(false) {
        return false;
    }
    let pinned = entries
        .iter()
        .find(|e| e.text == capped)
        .map(|e| e.pinned)
        .unwrap_or(false);
    entries.retain(|e| e.text != capped);
    entries.insert(
        0,
        PcClipboardEntry {
            id: new_uuid(),
            text: capped,
            date: now,
            pinned,
            source: Some(DEVICE_NAME.to_string()),
        },
    );
    evict_clipboard_overflow(entries);
    true
}

/// 记录一段剪贴板文本（监听 WM_CLIPBOARDUPDATE 时调用）。返回历史是否有变化
pub fn add_clipboard_text(text: &str) -> bool {
    let mut entries = load_clipboard();
    if merge_clipboard_text(&mut entries, text, now_ms()) {
        save_clipboard(&entries);
        true
    } else {
        false
    }
}

pub fn delete_clipboard(id: &str) -> bool {
    let mut entries = load_clipboard();
    let before = entries.len();
    entries.retain(|e| e.id != id);
    if entries.len() == before {
        return false;
    }
    save_clipboard(&entries);
    true
}

/// 切换一条剪贴板记录的锁定状态；返回新的锁定状态，条目不存在返回 None
pub fn toggle_clipboard_pin(id: &str) -> Option<bool> {
    let mut entries = load_clipboard();
    let entry = entries.iter_mut().find(|e| e.id == id)?;
    entry.pinned = !entry.pinned;
    let pinned = entry.pinned;
    save_clipboard(&entries);
    Some(pinned)
}

/// 清空剪贴板：只清未锁定项，锁定项保留（与 iOS「清空」语义一致）
pub fn clear_clipboard_unpinned() -> bool {
    let mut entries = load_clipboard();
    let before = entries.len();
    entries.retain(|e| e.pinned);
    if entries.len() == before {
        return false;
    }
    save_clipboard(&entries);
    true
}

fn clean_alias(alias: Option<&str>) -> Option<String> {
    alias
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
}

/// 新增常用语；正文为空或已达上限时返回 None
pub fn add_phrase(text: &str, alias: Option<&str>) -> Option<PcPhrase> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut items = load_phrases();
    if items.len() >= MAX_PHRASES {
        return None;
    }
    let phrase = PcPhrase {
        id: new_uuid(),
        text: trimmed.to_string(),
        alias: clean_alias(alias),
    };
    items.push(phrase.clone());
    save_phrases(&items);
    Some(phrase)
}

/// 修改一条常用语；正文为空或找不到该条目时返回 false
pub fn update_phrase(id: &str, text: &str, alias: Option<&str>) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut items = load_phrases();
    let Some(item) = items.iter_mut().find(|p| p.id == id) else {
        return false;
    };
    item.text = trimmed.to_string();
    item.alias = clean_alias(alias);
    save_phrases(&items);
    true
}

pub fn delete_phrase(id: &str) -> bool {
    let mut items = load_phrases();
    let before = items.len();
    items.retain(|p| p.id != id);
    if items.len() == before {
        return false;
    }
    save_phrases(&items);
    true
}

// ---------------------------------------------------------------------------
// 同步设置载荷
// ---------------------------------------------------------------------------

/// Windows 端参与同步的输入设置（不含 AI 模型 / API Key 等凭据）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PcSyncSettings {
    pub shuangpin: ShuangpinScheme,
    pub fuzzy_config: FuzzyPinyinConfig,
    pub candidate_layout: CandidateLayout,
    pub candidate_mode: CandidateMode,
    pub candidate_appearance: CandidateAppearance,
}

impl Default for PcSyncSettings {
    fn default() -> Self {
        Self {
            shuangpin: ShuangpinScheme::None,
            fuzzy_config: FuzzyPinyinConfig::default(),
            candidate_layout: CandidateLayout::Horizontal,
            candidate_mode: CandidateMode::Traditional,
            candidate_appearance: CandidateAppearance::default(),
        }
    }
}

impl PcSyncSettings {
    pub fn from_config(cfg: &ImePersistentConfig) -> Self {
        Self {
            shuangpin: cfg.shuangpin,
            fuzzy_config: cfg.fuzzy_config.clone(),
            candidate_layout: cfg.candidate_layout,
            candidate_mode: cfg.candidate_mode,
            candidate_appearance: cfg.candidate_appearance.clone(),
        }
    }

    pub fn apply_to(&self, cfg: &mut ImePersistentConfig) {
        cfg.shuangpin = self.shuangpin;
        cfg.fuzzy_config = self.fuzzy_config.clone();
        cfg.candidate_layout = self.candidate_layout;
        cfg.candidate_mode = self.candidate_mode;
        cfg.candidate_appearance = self.candidate_appearance.clone();
        cfg.candidate_appearance.clamp();
    }
}

/// 跨平台公共设置（字段名与 iOS 的 IMESettings.Fuzzy 编码一致）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct CommonSettings {
    shuangpin: String,
    fuzzy: CommonFuzzy,
}

impl Default for CommonSettings {
    fn default() -> Self {
        Self {
            shuangpin: "none".to_string(),
            fuzzy: CommonFuzzy::default(),
        }
    }
}

impl CommonSettings {
    fn from_fuzzy(fuzzy: &FuzzyPinyinConfig, shuangpin: &str) -> Self {
        Self {
            shuangpin: shuangpin.to_string(),
            fuzzy: CommonFuzzy {
                z_zh: fuzzy.z_zh,
                c_ch: fuzzy.c_ch,
                s_sh: fuzzy.s_sh,
                n_l: fuzzy.n_l,
                f_h: fuzzy.f_h,
                in_ing: fuzzy.in_ing,
                en_eng: fuzzy.en_eng,
                an_ang: fuzzy.an_ang,
                typo_correction: fuzzy.typo_correction,
            },
        }
    }

    fn to_fuzzy(&self) -> FuzzyPinyinConfig {
        FuzzyPinyinConfig {
            z_zh: self.fuzzy.z_zh,
            c_ch: self.fuzzy.c_ch,
            s_sh: self.fuzzy.s_sh,
            n_l: self.fuzzy.n_l,
            f_h: self.fuzzy.f_h,
            in_ing: self.fuzzy.in_ing,
            en_eng: self.fuzzy.en_eng,
            an_ang: self.fuzzy.an_ang,
            typo_correction: self.fuzzy.typo_correction,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct CommonFuzzy {
    #[serde(rename = "zZh")]
    z_zh: bool,
    #[serde(rename = "cCh")]
    c_ch: bool,
    #[serde(rename = "sSh")]
    s_sh: bool,
    #[serde(rename = "nL")]
    n_l: bool,
    #[serde(rename = "fH")]
    f_h: bool,
    #[serde(rename = "inIng")]
    in_ing: bool,
    #[serde(rename = "enEng")]
    en_eng: bool,
    #[serde(rename = "anAng")]
    an_ang: bool,
    #[serde(rename = "typoCorrection")]
    typo_correction: bool,
}

impl Default for CommonFuzzy {
    fn default() -> Self {
        Self {
            z_zh: true,
            c_ch: true,
            s_sh: true,
            n_l: false,
            f_h: false,
            in_ing: true,
            en_eng: true,
            an_ang: true,
            typo_correction: true,
        }
    }
}

fn shuangpin_key(scheme: ShuangpinScheme) -> &'static str {
    match scheme {
        ShuangpinScheme::None => "none",
        ShuangpinScheme::Xiaohe => "xiaohe",
        ShuangpinScheme::Ziranma => "ziranma",
        ShuangpinScheme::MsPy => "mspy",
        ShuangpinScheme::Sogou => "sogou",
        ShuangpinScheme::Ziguang => "ziguang",
        ShuangpinScheme::Abc => "abc",
        ShuangpinScheme::Pyjj => "pyjj",
        ShuangpinScheme::Gb => "gb",
    }
}

fn shuangpin_from_key(key: &str) -> Option<ShuangpinScheme> {
    match key.to_ascii_lowercase().as_str() {
        "none" => Some(ShuangpinScheme::None),
        "xiaohe" => Some(ShuangpinScheme::Xiaohe),
        "ziranma" => Some(ShuangpinScheme::Ziranma),
        "mspy" => Some(ShuangpinScheme::MsPy),
        "sogou" => Some(ShuangpinScheme::Sogou),
        "ziguang" => Some(ShuangpinScheme::Ziguang),
        "abc" => Some(ShuangpinScheme::Abc),
        "pyjj" => Some(ShuangpinScheme::Pyjj),
        "gb" => Some(ShuangpinScheme::Gb),
        _ => None,
    }
}

fn common_supports(scheme: &str) -> bool {
    matches!(scheme.to_ascii_lowercase().as_str(), "none" | "xiaohe" | "ziranma" | "mspy" | "sogou" | "ziguang" | "abc" | "pyjj" | "gb")
}

// ---------------------------------------------------------------------------
// 集合条目与合并
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SyncItem {
    key: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: i64,
    #[serde(default)]
    deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// 来源设备（Windows / iOS）：只标记剪贴板条目的出处，不参与内容比较
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

impl SyncItem {
    fn same_content(&self, other: &SyncItem) -> bool {
        self.text == other.text
            && self.alias == other.alias
            && self.date == other.date
            && self.pinned == other.pinned
            && self.code == other.code
    }

    fn tombstone(key: &str, now: i64) -> Self {
        Self {
            key: key.to_string(),
            updated_at: now,
            deleted: true,
            text: None,
            alias: None,
            date: None,
            pinned: None,
            code: None,
            source: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CollectionDoc {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(rename = "updatedAt")]
    updated_at: i64,
    #[serde(default)]
    device: String,
    #[serde(default)]
    items: Vec<SyncItem>,
}

fn default_version() -> u32 {
    1
}

struct CollectionMergeResult {
    items: Vec<SyncItem>,
    local_changed: bool,
    remote_changed: bool,
}

fn item_map(items: &[SyncItem]) -> BTreeMap<String, SyncItem> {
    let mut map = BTreeMap::new();
    for item in items {
        map.insert(item.key.clone(), item.clone());
    }
    map
}

fn merge_collection(
    base: &[SyncItem],
    local: &[SyncItem],
    remote: &[SyncItem],
    now: i64,
    max_items: Option<usize>,
    remote_missing: bool,
) -> CollectionMergeResult {
    let base_map = item_map(base);
    let local_map = item_map(local);
    let remote_map = item_map(remote);
    let mut keys: BTreeSet<String> = BTreeSet::new();
    keys.extend(base_map.keys().cloned());
    keys.extend(local_map.keys().cloned());
    keys.extend(remote_map.keys().cloned());

    let mut merged: BTreeMap<String, SyncItem> = BTreeMap::new();
    for key in keys {
        let b = base_map.get(&key);
        let l = local_map.get(&key);
        let r = remote_map.get(&key);
        let base_present = b.map(|item| !item.deleted).unwrap_or(false);
        let local_changed_here = match l {
            Some(item) => match b {
                Some(base_item) if !base_item.deleted => !item.same_content(base_item),
                _ => true,
            },
            None => base_present,
        };
        let remote_changed_here = match b {
            Some(base_item) => r.map(|item| item != base_item).unwrap_or(false),
            None => r.is_some(),
        };
        let local_result = |now: i64| -> SyncItem {
            match l {
                Some(item) => {
                    let mut changed = item.clone();
                    changed.updated_at = now;
                    changed.deleted = false;
                    changed
                }
                None => SyncItem::tombstone(&key, now),
            }
        };
        let result = if !local_changed_here && !remote_changed_here {
            b.cloned()
        } else if !local_changed_here {
            r.cloned().or_else(|| b.cloned())
        } else if !remote_changed_here {
            Some(local_result(now))
        } else if let Some(remote_item) = r {
            if remote_item.updated_at > now {
                Some(remote_item.clone())
            } else {
                Some(local_result(now))
            }
        } else {
            Some(local_result(now))
        };
        if let Some(item) = result {
            merged.insert(key, item);
        }
    }

    let cutoff = now - TOMBSTONE_KEEP_MS;
    let mut live: Vec<SyncItem> = merged.values().filter(|i| !i.deleted).cloned().collect();
    let mut tombstones: Vec<SyncItem> = merged
        .values()
        .filter(|i| i.deleted && i.updated_at >= cutoff)
        .cloned()
        .collect();
    tombstones.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    tombstones.truncate(MAX_TOMBSTONES);

    live.sort_by(|a, b| {
        let ap = if a.pinned == Some(true) { 1 } else { 0 };
        let bp = if b.pinned == Some(true) { 1 } else { 0 };
        if ap != bp {
            return bp.cmp(&ap);
        }
        let ad = a.date.unwrap_or(a.updated_at);
        let bd = b.date.unwrap_or(b.updated_at);
        if ad != bd {
            return bd.cmp(&ad);
        }
        a.key.cmp(&b.key)
    });
    if let Some(max) = max_items {
        live.truncate(max);
    }
    let mut items = live.clone();
    items.extend(tombstones);

    let mut local_changed = live.len() != local_map.len();
    if !local_changed {
        for item in &live {
            match local_map.get(&item.key) {
                Some(local_item) if local_item.same_content(item) => {}
                _ => {
                    local_changed = true;
                    break;
                }
            }
        }
    }
    let mut remote_changed = remote_missing;
    if !remote_changed {
        if items.len() != remote_map.len() {
            remote_changed = true;
        } else {
            for item in &items {
                match remote_map.get(&item.key) {
                    Some(remote_item) if remote_item == item => {}
                    _ => {
                        remote_changed = true;
                        break;
                    }
                }
            }
        }
    }
    CollectionMergeResult {
        items,
        local_changed,
        remote_changed,
    }
}

// ---------------------------------------------------------------------------
// JSON 字段级三方合并
// ---------------------------------------------------------------------------

fn json_eq(a: &Value, b: &Value) -> bool {
    a == b
}

fn json_opt_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => json_eq(x, y),
        _ => false,
    }
}

fn merge_values(base: &Value, local: &Value, remote: &Value) -> Value {
    if let (Value::Object(b), Value::Object(l), Value::Object(r)) = (base, local, remote) {
        let mut keys: BTreeSet<String> = BTreeSet::new();
        keys.extend(b.keys().cloned());
        keys.extend(l.keys().cloned());
        keys.extend(r.keys().cloned());
        let mut out = serde_json::Map::new();
        for key in keys {
            let bv = b.get(&key);
            let lv = l.get(&key);
            let rv = r.get(&key);
            let result: Option<Value> = if json_opt_eq(lv, bv) {
                rv.cloned()
            } else if json_opt_eq(rv, bv) {
                lv.cloned()
            } else if json_opt_eq(lv, rv) {
                lv.cloned()
            } else if let (Some(bv), Some(lv), Some(rv)) = (bv, lv, rv) {
                if matches!((bv, lv, rv), (Value::Object(_), Value::Object(_), Value::Object(_))) {
                    Some(merge_values(bv, lv, rv))
                } else {
                    Some(lv.clone())
                }
            } else {
                lv.cloned()
            };
            if let Some(value) = result {
                out.insert(key, value);
            }
        }
        Value::Object(out)
    } else {
        local.clone()
    }
}

// ---------------------------------------------------------------------------
// 本机同步基线
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SyncState {
    #[serde(default)]
    version: u32,
    #[serde(rename = "settingsPC", default)]
    settings_pc: Option<Value>,
    #[serde(default)]
    common: Option<Value>,
    #[serde(default)]
    phrases: Vec<SyncItem>,
    #[serde(default)]
    clipboard: Vec<SyncItem>,
    #[serde(rename = "userWords", default)]
    user_words: Vec<SyncItem>,
}

impl SyncState {
    fn load() -> Self {
        std::fs::read_to_string(state_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        write_json_atomic(&state_path(), self);
    }
}

// ---------------------------------------------------------------------------
// WebDAV（WinHTTP）
// ---------------------------------------------------------------------------

struct WebDavClient {
    base: String,
    auth: String,
    passphrase: String,
}

impl WebDavClient {
    fn new(config: &SyncConfig) -> Result<Self, String> {
        let base = config.normalized_url();
        if !base.starts_with("https://") {
            return Err("WebDAV 地址必须以 https:// 开头，避免账号密码明文传输".to_string());
        }
        if config.encryption_passphrase.trim().is_empty() {
            return Err("请先设置同步加密口令".to_string());
        }
        let token = base64_encode(format!("{}:{}", config.username, config.password).as_bytes());
        Ok(Self {
            base,
            auth: format!("Basic {token}"),
            passphrase: config.encryption_passphrase.clone(),
        })
    }

    fn folder(&self) -> String {
        format!("{}/aipinyin-sync", self.base)
    }

    fn file(&self, name: &str) -> String {
        format!("{}/{}", self.folder(), name)
    }

    fn ensure_folder(&self) -> Result<(), String> {
        let (status, _) = self.request("MKCOL", &self.folder(), None)?;
        match status {
            200 | 201 | 204 | 405 | 301 | 302 | 307 | 308 => Ok(()),
            401 | 403 => Err("网盘拒绝了这个账号或应用密码".to_string()),
            409 => Err("网盘地址不正确：找不到上级目录，请填写已有的 WebDAV 目录".to_string()),
            _ => Err(format!("网盘返回异常状态（HTTP {status}）")),
        }
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let (status, body) = self.request("GET", &self.file(name), None)?;
        match status {
            200 => Ok(Some(body)),
            404 => Ok(None),
            401 | 403 => Err("网盘拒绝了这个账号或应用密码".to_string()),
            _ => Err(format!("读取 {name} 失败（HTTP {status}）")),
        }
    }

    fn put(&self, name: &str, body: &[u8]) -> Result<(), String> {
        let (status, _) = self.request("PUT", &self.file(name), Some(body))?;
        match status {
            200 | 201 | 204 => Ok(()),
            401 | 403 => Err("网盘拒绝了这个账号或应用密码".to_string()),
            _ => Err(format!("上传 {name} 失败（HTTP {status}）")),
        }
    }

    fn request(&self, method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>), String> {
        winhttp_request(method, url, &self.auth, body, 15_000)
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b'/' | b'%' | b':' | b'@' | b'!' | b'$' | b'&'
                    | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn winhttp_request(
    method: &str,
    url: &str,
    auth: &str,
    body: Option<&[u8]>,
    timeout_ms: u64,
) -> Result<(u16, Vec<u8>), String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    type HInternet = *mut c_void;
    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(
            psz_agent_w: *const u16,
            dw_access_type: u32,
            psz_proxy_w: *const u16,
            psz_proxy_bypass_w: *const u16,
            dw_flags: u32,
        ) -> HInternet;
        fn WinHttpSetTimeouts(
            h_internet: HInternet,
            n_resolve_timeout: i32,
            n_connect_timeout: i32,
            n_send_timeout: i32,
            n_receive_timeout: i32,
        ) -> i32;
        fn WinHttpConnect(
            h_session: HInternet,
            pswz_server_name: *const u16,
            n_server_port: u16,
            dw_reserved: u32,
        ) -> HInternet;
        fn WinHttpOpenRequest(
            h_connect: HInternet,
            pwsz_verb: *const u16,
            pwsz_object_name: *const u16,
            pwsz_version: *const u16,
            pwsz_referrer: *const u16,
            ppwsz_accept_types: *const *const u16,
            dw_flags: u32,
        ) -> HInternet;
        fn WinHttpSendRequest(
            h_request: HInternet,
            lpsz_headers: *const u16,
            dw_headers_length: u32,
            lp_optional: *const c_void,
            dw_optional_length: u32,
            dw_total_length: u32,
            dw_context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(h_request: HInternet, lp_reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            h_request: HInternet,
            dw_info_level: u32,
            pwsz_name: *const u16,
            lp_buffer: *mut c_void,
            lpdw_buffer_length: *mut u32,
            lpdw_index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            h_request: HInternet,
            lp_buffer: *mut u8,
            dw_number_of_bytes_to_read: u32,
            lpdw_number_of_bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(h_internet: HInternet) -> i32;
    }

    struct HandleGuard(HInternet);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("URL 必须以 https:// 或 http:// 开头: {url}"));
    };
    let (host_port, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some((h, p_str)) = host_port.rsplit_once(':') {
        let p = p_str.parse::<u16>().unwrap_or(if is_https { 443 } else { 80 });
        (h, p)
    } else {
        (host_port, if is_https { 443 } else { 80 })
    };
    let path_encoded = percent_encode_path(path_and_query);
    let t_ms = timeout_ms.clamp(300, 30_000) as i32;

    unsafe {
        let agent = to_wide("RustAIPinyinIME/1.0");
        let h_session = HandleGuard(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            null(),
            null(),
            0,
        ));
        if h_session.0.is_null() {
            return Err("WinHttpOpen 初始化失败".to_string());
        }
        WinHttpSetTimeouts(h_session.0, t_ms, t_ms, t_ms, t_ms);

        let host_w = to_wide(host);
        let h_connect = HandleGuard(WinHttpConnect(h_session.0, host_w.as_ptr(), port, 0));
        if h_connect.0.is_null() {
            return Err(format!("无法连接主机: {host}:{port}"));
        }

        let verb_w = to_wide(method);
        let path_w = to_wide(&path_encoded);
        let flags = if is_https { WINHTTP_FLAG_SECURE } else { 0 };
        let h_request = HandleGuard(WinHttpOpenRequest(
            h_connect.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        ));
        if h_request.0.is_null() {
            return Err("创建请求失败".to_string());
        }

        let headers = format!(
            "Authorization: {auth}\r\nContent-Type: application/json; charset=utf-8\r\nUser-Agent: RustAIPinyin/1.0\r\n"
        );
        let header_w = to_wide(&headers);
        let header_len = header_w.len().saturating_sub(1) as u32;
        let sent = match body {
            Some(bytes) => WinHttpSendRequest(
                h_request.0,
                header_w.as_ptr(),
                header_len,
                bytes.as_ptr() as *const c_void,
                bytes.len() as u32,
                bytes.len() as u32,
                0,
            ),
            None => WinHttpSendRequest(
                h_request.0,
                header_w.as_ptr(),
                header_len,
                null(),
                0,
                0,
                0,
            ),
        };
        if sent == 0 {
            return Err(format!("请求发送失败 ({host}:{port})，请检查网络或 WebDAV 地址"));
        }
        if WinHttpReceiveResponse(h_request.0, null_mut()) == 0 {
            return Err(format!("等待 {host} 响应超时或被拒绝"));
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            h_request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut status as *mut u32 as *mut c_void,
            &mut status_len,
            null_mut(),
        );

        let mut response = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut read = 0u32;
            let ok = WinHttpReadData(
                h_request.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
            );
            if ok == 0 || read == 0 {
                break;
            }
            response.extend_from_slice(&buf[..read as usize]);
        }
        Ok((status as u16, response))
    }
}

#[cfg(not(target_os = "windows"))]
fn winhttp_request(
    _method: &str,
    _url: &str,
    _auth: &str,
    _body: Option<&[u8]>,
    _timeout_ms: u64,
) -> Result<(u16, Vec<u8>), String> {
    Err("WebDAV 同步仅支持 Windows".to_string())
}

// ---------------------------------------------------------------------------
// 远端文档读写
// ---------------------------------------------------------------------------

fn load_payload(client: &WebDavClient, file: &str) -> Result<Option<(Value, bool)>, String> {
    let Some((data, legacy_plaintext)) = read_remote_bytes(client, file)? else {
        return Ok(None);
    };
    let doc: Value = serde_json::from_slice(&data)
        .map_err(|_| format!("网盘上的 {file} 格式无法识别"))?;
    Ok(doc.get("payload").cloned().map(|p| (p, legacy_plaintext)))
}

fn put_payload(client: &WebDavClient, file: &str, payload: &Value, now: i64) -> Result<(), String> {
    let doc = json!({
        "version": 1,
        "updatedAt": now,
        "device": DEVICE_NAME,
        "payload": payload,
    });
    let bytes = serde_json::to_vec(&doc).map_err(|e| e.to_string())?;
    write_remote_bytes(client, file, &bytes)
}

fn load_collection(client: &WebDavClient, file: &str) -> Result<Option<(CollectionDoc, bool)>, String> {
    let Some((data, legacy_plaintext)) = read_remote_bytes(client, file)? else {
        return Ok(None);
    };
    serde_json::from_slice(&data)
        .map(|d| Some((d, legacy_plaintext)))
        .map_err(|_| format!("网盘上的 {file} 格式无法识别"))
}

fn put_collection(
    client: &WebDavClient,
    file: &str,
    items: &[SyncItem],
    now: i64,
) -> Result<(), String> {
    let doc = CollectionDoc {
        version: 1,
        updated_at: now,
        device: DEVICE_NAME.to_string(),
        items: items.to_vec(),
    };
    let bytes = serde_json::to_vec(&doc).map_err(|e| e.to_string())?;
    write_remote_bytes(client, file, &bytes)
}

// ---------------------------------------------------------------------------
// 对外入口
// ---------------------------------------------------------------------------

pub struct SyncOutcome {
    pub settings: Option<PcSyncSettings>,
    pub phrases: Option<Vec<PcPhrase>>,
    pub clipboard: Option<Vec<PcClipboardEntry>>,
    pub user_words_add: Vec<(String, String)>,
    pub user_words_remove: Vec<(String, String)>,
    pub summary: String,
}

/// 测试 WebDAV 连接（保证同步目录存在并读一次公共设置文件，404 也算成功）
pub fn test_connection(config: &SyncConfig) -> Result<(), String> {
    if !config.is_valid() {
        return Err("请填写 https WebDAV 地址、账号和同步加密口令".to_string());
    }
    let client = WebDavClient::new(config)?;
    client.ensure_folder()?;
    // 真正读一次并尝试解密，确保两端口令一致、远端文件不是无法解析的密文。
    let _ = load_payload(&client, COMMON_FILE)?;
    Ok(())
}

/// 执行一次同步：按勾选项读取远端、与基线三方合并、写回远端与本机。
/// 本机设置与用户词的写回由调用方在主线程 / 持有全局状态锁时完成（见返回值）。
pub fn sync(
    config: &SyncConfig,
    current_cfg: &ImePersistentConfig,
    user_words: &[(String, String)],
) -> Result<SyncOutcome, String> {
    if !config.is_valid() {
        return Err("请填写 https WebDAV 地址、账号和同步加密口令".to_string());
    }
    if !config.has_any_category() {
        return Err("请至少勾选一项要同步的数据".to_string());
    }
    let client = WebDavClient::new(config)?;
    client.ensure_folder()?;
    let now = now_ms();
    let state = SyncState::load();
    let mut new_state = state.clone();
    let mut parts: Vec<&str> = Vec::new();
    let mut merged_settings: Option<PcSyncSettings> = None;
    let mut merged_phrases: Option<Vec<PcPhrase>> = None;
    let mut merged_clipboard: Option<Vec<PcClipboardEntry>> = None;
    let mut add_words: Vec<(String, String)> = Vec::new();
    let mut remove_words: Vec<(String, String)> = Vec::new();

    if config.sync_settings {
        let local_pc = PcSyncSettings::from_config(current_cfg);
        let original_pc_value = serde_json::to_value(&local_pc).map_err(|e| e.to_string())?;
        let default_pc_value = serde_json::to_value(PcSyncSettings::default()).map_err(|e| e.to_string())?;

        // 1) 跨平台公共设置（双拼 + 模糊音）
        let base_common = state
            .common
            .clone()
            .and_then(|v| serde_json::from_value::<CommonSettings>(v).ok())
            .unwrap_or_default();
        let mut local_common =
            CommonSettings::from_fuzzy(&current_cfg.fuzzy_config, shuangpin_key(current_cfg.shuangpin));
        if !common_supports(&base_common.shuangpin) && current_cfg.shuangpin == ShuangpinScheme::None {
            local_common.shuangpin = base_common.shuangpin.clone();
        }
        let base_common_value = serde_json::to_value(&base_common).map_err(|e| e.to_string())?;
        let local_common_value = serde_json::to_value(&local_common).map_err(|e| e.to_string())?;
        let (remote_common, remote_common_legacy) =
            load_payload(&client, COMMON_FILE)?.unwrap_or((Value::Null, false));
        let remote_common = if remote_common.is_null() { None } else { Some(remote_common) };
        let remote_common_merge = remote_common.clone().unwrap_or_else(|| base_common_value.clone());
        let merged_common_value =
            merge_values(&base_common_value, &local_common_value, &remote_common_merge);
        let merged_common: CommonSettings = serde_json::from_value(merged_common_value.clone())
            .map_err(|_| "公共设置格式不兼容".to_string())?;
        if remote_common_legacy
            || !json_opt_eq(Some(&merged_common_value), remote_common.as_ref())
        {
            put_payload(&client, COMMON_FILE, &merged_common_value, now)?;
        }
        new_state.common = Some(merged_common_value);

        // 2) 把公共设置合进本机设置，再做 Windows 设置的字段级三方合并
        let mut local_pc_value = original_pc_value.clone();
        if let Some(obj) = local_pc_value.as_object_mut() {
            if let Some(scheme) = shuangpin_from_key(&merged_common.shuangpin) {
                if let Ok(value) = serde_json::to_value(scheme) {
                    obj.insert("shuangpin".to_string(), value);
                }
            }
            if let Ok(value) = serde_json::to_value(merged_common.to_fuzzy()) {
                obj.insert("fuzzy_config".to_string(), value);
            }
        }
        let base_pc_value = state.settings_pc.clone().unwrap_or_else(|| default_pc_value.clone());
        let (remote_pc, remote_pc_legacy) =
            load_payload(&client, SETTINGS_PC_FILE)?.unwrap_or((Value::Null, false));
        let remote_pc = if remote_pc.is_null() { None } else { Some(remote_pc) };
        let merged_pc_value = match remote_pc.as_ref() {
            Some(remote) => merge_values(&base_pc_value, &local_pc_value, remote),
            None => local_pc_value.clone(),
        };
        if remote_pc_legacy || !json_opt_eq(Some(&merged_pc_value), remote_pc.as_ref()) {
            put_payload(&client, SETTINGS_PC_FILE, &merged_pc_value, now)?;
        }
        new_state.settings_pc = Some(merged_pc_value.clone());
        if !json_eq(&merged_pc_value, &original_pc_value) {
            let parsed: PcSyncSettings =
                serde_json::from_value(merged_pc_value).map_err(|_| "设置格式不兼容".to_string())?;
            merged_settings = Some(parsed);
        }
        parts.push("设置");
    }

    if config.sync_phrases {
        let existing = load_phrases();
        let local_items: Vec<SyncItem> = existing
            .iter()
            .map(|p| SyncItem {
                key: p.id.clone(),
                updated_at: 0,
                deleted: false,
                text: Some(p.text.clone()),
                alias: p.alias.clone().filter(|a| !a.trim().is_empty()),
                date: None,
                pinned: None,
                code: None,
                source: None,
            })
            .collect();
        let (remote_doc, remote_doc_legacy) = match load_collection(&client, PHRASES_FILE)? {
            Some((doc, legacy)) => (Some(doc), legacy),
            None => (None, false),
        };
        let remote_items = remote_doc.as_ref().map(|d| d.items.clone()).unwrap_or_default();
        let merge = merge_collection(
            &state.phrases,
            &local_items,
            &remote_items,
            now,
            Some(MAX_PHRASES),
            remote_doc.is_none(),
        );
        if merge.remote_changed || remote_doc_legacy {
            put_collection(&client, PHRASES_FILE, &merge.items, now)?;
        }
        new_state.phrases = merge.items.clone();
        if merge.local_changed {
            let live: Vec<&SyncItem> = merge.items.iter().filter(|i| !i.deleted).collect();
            let mut result: Vec<PcPhrase> = Vec::new();
            let mut used: BTreeSet<String> = BTreeSet::new();
            for p in &existing {
                if used.contains(&p.id) {
                    continue;
                }
                if let Some(item) = live.iter().find(|i| i.key == p.id) {
                    let text = item.text.clone().unwrap_or_default().trim().to_string();
                    if text.is_empty() {
                        continue;
                    }
                    result.push(PcPhrase {
                        id: p.id.clone(),
                        text,
                        alias: item.alias.clone().filter(|a| !a.trim().is_empty()),
                    });
                    used.insert(p.id.clone());
                }
            }
            for item in &live {
                if used.contains(&item.key) {
                    continue;
                }
                let text = item.text.clone().unwrap_or_default().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                result.push(PcPhrase {
                    id: item.key.clone(),
                    text,
                    alias: item.alias.clone().filter(|a| !a.trim().is_empty()),
                });
                used.insert(item.key.clone());
            }
            result.truncate(MAX_PHRASES);
            save_phrases(&result);
            merged_phrases = Some(result);
        }
        parts.push("常用语");
    }

    if config.sync_clipboard {
        let existing = load_clipboard();
        let local_items: Vec<SyncItem> = existing
            .iter()
            .map(|e| SyncItem {
                key: e.id.clone(),
                updated_at: 0,
                deleted: false,
                text: Some(e.text.clone()),
                alias: None,
                date: Some(e.date),
                pinned: Some(e.pinned),
                code: None,
                source: Some(e.source.clone().unwrap_or_else(|| DEVICE_NAME.to_string())),
            })
            .collect();
        let (remote_doc, remote_doc_legacy) = match load_collection(&client, CLIPBOARD_FILE)? {
            Some((doc, legacy)) => (Some(doc), legacy),
            None => (None, false),
        };
        // 旧版远端条目没有逐条来源时，用文档级 device 补上（PC 上传的就是 Windows）
        let remote_items = remote_doc
            .as_ref()
            .map(|d| {
                d.items
                    .iter()
                    .map(|item| {
                        let mut item = item.clone();
                        if item.source.is_none() && !d.device.is_empty() {
                            item.source = Some(d.device.clone());
                        }
                        item
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let merge = merge_collection(
            &state.clipboard,
            &local_items,
            &remote_items,
            now,
            Some(MAX_CLIPBOARD),
            remote_doc.is_none(),
        );
        if merge.remote_changed || remote_doc_legacy {
            put_collection(&client, CLIPBOARD_FILE, &merge.items, now)?;
        }
        new_state.clipboard = merge.items.clone();
        if merge.local_changed {
            let mut live: Vec<&SyncItem> = merge.items.iter().filter(|i| !i.deleted).collect();
            live.sort_by(|a, b| {
                let ad = a.date.unwrap_or(a.updated_at);
                let bd = b.date.unwrap_or(b.updated_at);
                bd.cmp(&ad)
            });
            let mut result: Vec<PcClipboardEntry> = Vec::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for item in live {
                let text = item.text.clone().unwrap_or_default().trim().to_string();
                if text.is_empty() || seen.contains(&text) {
                    continue;
                }
                seen.insert(text.clone());
                result.push(PcClipboardEntry {
                    id: item.key.clone(),
                    text: text.chars().take(MAX_CLIPBOARD_TEXT).collect(),
                    date: item.date.unwrap_or(item.updated_at),
                    pinned: item.pinned.unwrap_or(false),
                    source: item.source.clone(),
                });
                if result.len() >= MAX_CLIPBOARD {
                    break;
                }
            }
            save_clipboard(&result);
            merged_clipboard = Some(result);
        }
        parts.push("剪贴板");
    }

    if config.sync_user_words {
        let local_items: Vec<SyncItem> = user_words
            .iter()
            .map(|(code, text)| SyncItem {
                key: format!("{code}\t{text}"),
                updated_at: 0,
                deleted: false,
                text: Some(text.clone()),
                alias: None,
                date: None,
                pinned: None,
                code: Some(code.clone()),
                source: None,
            })
            .collect();
        let (remote_doc, remote_doc_legacy) = match load_collection(&client, USER_WORDS_FILE)? {
            Some((doc, legacy)) => (Some(doc), legacy),
            None => (None, false),
        };
        let remote_items = remote_doc.as_ref().map(|d| d.items.clone()).unwrap_or_default();
        let merge = merge_collection(
            &state.user_words,
            &local_items,
            &remote_items,
            now,
            None,
            remote_doc.is_none(),
        );
        if merge.remote_changed || remote_doc_legacy {
            put_collection(&client, USER_WORDS_FILE, &merge.items, now)?;
        }
        new_state.user_words = merge.items.clone();
        let live: Vec<&SyncItem> = merge.items.iter().filter(|i| !i.deleted).collect();
        let local_keys: BTreeSet<&str> = local_items.iter().map(|i| i.key.as_str()).collect();
        let merged_keys: BTreeSet<&str> = live.iter().map(|i| i.key.as_str()).collect();
        for item in &live {
            if local_keys.contains(item.key.as_str()) {
                continue;
            }
            if let (Some(code), Some(text)) = (item.code.clone(), item.text.clone()) {
                if !code.is_empty() && !text.is_empty() {
                    add_words.push((code, text));
                }
            }
        }
        for item in &local_items {
            if merged_keys.contains(item.key.as_str()) {
                continue;
            }
            remove_words.push((
                item.code.clone().unwrap_or_default(),
                item.text.clone().unwrap_or_default(),
            ));
        }
        parts.push("用户词");
    }

    new_state.save();
    let summary = if parts.is_empty() {
        "未勾选要同步的数据".to_string()
    } else {
        format!("已同步：{}", parts.join("、"))
    };
    Ok(SyncOutcome {
        settings: merged_settings,
        phrases: merged_phrases,
        clipboard: merged_clipboard,
        user_words_add: add_words,
        user_words_remove: remove_words,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live_item(key: &str, text: &str, updated_at: i64) -> SyncItem {
        SyncItem {
            key: key.to_string(),
            updated_at,
            deleted: false,
            text: Some(text.to_string()),
            alias: None,
            date: None,
            pinned: None,
            code: None,
            source: None,
        }
    }

    fn tombstone_item(key: &str, updated_at: i64) -> SyncItem {
        SyncItem {
            key: key.to_string(),
            updated_at,
            deleted: true,
            text: None,
            alias: None,
            date: None,
            pinned: None,
            code: None,
            source: None,
        }
    }

    #[test]
    fn collection_merge_keeps_local_edit_and_marks_remote_changed() {
        let base = vec![live_item("a", "A", 1), live_item("b", "B", 1)];
        let local = vec![live_item("a", "A2", 0), live_item("b", "B", 1)];
        let remote = vec![live_item("a", "A", 1), live_item("b", "B", 1)];
        let merge = merge_collection(&base, &local, &remote, 1000, Some(200), false);
        let a = merge.items.iter().find(|i| i.key == "a").expect("a");
        assert_eq!(a.text.as_deref(), Some("A2"));
        assert_eq!(a.updated_at, 1000);
        assert!(merge.remote_changed);
        assert!(!merge.local_changed);
    }

    #[test]
    fn collection_merge_propagates_remote_delete_to_local() {
        let base = vec![live_item("a", "A", 1)];
        let local = vec![live_item("a", "A", 1)];
        let remote = vec![tombstone_item("a", 2)];
        let merge = merge_collection(&base, &local, &remote, 1000, Some(200), false);
        assert!(merge.local_changed);
        assert!(!merge.remote_changed);
        let a = merge.items.iter().find(|i| i.key == "a").expect("a");
        assert!(a.deleted);
    }

    #[test]
    fn collection_merge_creates_tombstone_for_local_delete() {
        let base = vec![live_item("a", "A", 1)];
        let local: Vec<SyncItem> = Vec::new();
        let remote = vec![live_item("a", "A", 1)];
        let merge = merge_collection(&base, &local, &remote, 1000, Some(200), false);
        assert!(merge.remote_changed);
        let a = merge.items.iter().find(|i| i.key == "a").expect("a");
        assert!(a.deleted);
        assert_eq!(a.updated_at, 1000);
    }

    #[test]
    fn json_merge_is_field_level_with_local_priority() {
        let base = json!({"a": 1, "b": 2, "c": {"x": 1, "y": 1}});
        let local = json!({"a": 1, "b": 20, "c": {"x": 1, "y": 2}});
        let remote = json!({"a": 10, "b": 2, "c": {"x": 5, "y": 1}});
        let merged = merge_values(&base, &local, &remote);
        assert_eq!(merged, json!({"a": 10, "b": 20, "c": {"x": 5, "y": 2}}));

        // 两边改同一字段时本机优先
        let base = json!({"a": 1});
        let local = json!({"a": 2});
        let remote = json!({"a": 3});
        assert_eq!(merge_values(&base, &local, &remote), json!({"a": 2}));
    }

    #[test]
    fn base64_and_percent_encoding() {
        assert_eq!(base64_encode(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(percent_encode_path("/dav/a b.json"), "/dav/a%20b.json");
        assert_eq!(percent_encode_path("/dav/中文.json"), "/dav/%E4%B8%AD%E6%96%87.json");
    }

    #[test]
    fn sync_envelope_roundtrip() {
        let plain = r#"{"version":1,"payload":{"hello":"同步加密"}}"#;
        let encrypted = encrypt_envelope(plain.as_bytes(), COMMON_FILE, "correct horse battery staple").expect("encrypt");
        let text = std::str::from_utf8(&encrypted).expect("utf8");
        assert!(text.starts_with(ENVELOPE_PREFIX));
        assert!(!text.contains("同步加密"));
        let decrypted = decrypt_envelope(&encrypted, COMMON_FILE, "correct horse battery staple").expect("decrypt");
        assert_eq!(decrypted, plain.as_bytes());
    }

    #[test]
    fn sync_envelope_rejects_wrong_passphrase_and_wrong_file() {
        let encrypted = encrypt_envelope(b"payload", PHRASES_FILE, "pass-1").expect("encrypt");
        assert!(decrypt_envelope(&encrypted, PHRASES_FILE, "pass-2").is_err());
        assert!(decrypt_envelope(&encrypted, CLIPBOARD_FILE, "pass-1").is_err());
    }

    #[test]
    fn base64url_roundtrip() {
        let raw = b"hello\x00\xff\x80sync";
        let encoded = base64url_encode(raw);
        assert!(!encoded.contains('='));
        assert_eq!(base64url_decode(&encoded).expect("decode"), raw);
    }

    #[test]
    fn clipboard_merge_dedupes_keeps_pin_and_caps_length() {
        let mut entries: Vec<PcClipboardEntry> = Vec::new();
        assert!(merge_clipboard_text(&mut entries, "first", 1));
        assert!(!merge_clipboard_text(&mut entries, "first", 2));
        assert!(merge_clipboard_text(&mut entries, "second", 3));
        assert_eq!(entries.first().map(|e| e.text.as_str()), Some("second"));
        // 重新复制旧内容：提到最前且不重复
        assert!(merge_clipboard_text(&mut entries, "first", 4));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text, "first");
        // 锁定状态在重新复制后保留
        entries[0].pinned = true;
        assert!(merge_clipboard_text(&mut entries, "second", 5));
        assert!(merge_clipboard_text(&mut entries, "first", 6));
        assert!(entries[0].pinned);
        // 超长截断到 4000 字符
        let long: String = "字".repeat(MAX_CLIPBOARD_TEXT + 20);
        assert!(merge_clipboard_text(&mut entries, &long, 7));
        assert_eq!(entries[0].text.chars().count(), MAX_CLIPBOARD_TEXT);
        // 空白忽略
        assert!(!merge_clipboard_text(&mut entries, "   ", 8));
    }

    #[test]
    fn clipboard_evicts_oldest_unpinned_only() {
        let mut entries: Vec<PcClipboardEntry> = Vec::new();
        for i in 0..MAX_CLIPBOARD {
            entries.push(PcClipboardEntry {
                id: format!("id-{i}"),
                text: format!("text-{i}"),
                date: i as i64,
                pinned: i == MAX_CLIPBOARD - 1,
                source: None,
            });
        }
        assert!(merge_clipboard_text(&mut entries, "newest", 100));
        assert_eq!(entries.len(), MAX_CLIPBOARD);
        // 最旧的一条被锁定，于是挤掉倒数第二条未锁定项
        assert!(entries.iter().any(|e| e.text == "text-59" && e.pinned));
        assert!(!entries.iter().any(|e| e.text == "text-58"));
    }

    #[test]
    fn legacy_sync_config_defaults_auto_sync_on() {
        let cfg: SyncConfig = serde_json::from_str(
            r#"{"url":"https://dav.example.com","username":"u","sync_settings":true}"#,
        )
        .expect("旧版配置应能解析");
        assert!(cfg.auto_sync);
        assert!(cfg.sync_phrases);
        assert!(cfg.encryption_passphrase.is_empty());
        assert!(!cfg.is_valid()); // 旧配置缺加密口令时必须要求用户补齐
    }

    #[test]
    fn clipboard_entry_carries_source_device() {
        let mut entries: Vec<PcClipboardEntry> = Vec::new();
        assert!(merge_clipboard_text(&mut entries, "from pc", 1));
        assert_eq!(entries[0].source.as_deref(), Some("Windows"));
    }

    /// 回归：PC 新增条目必须用 UUID 作为同步 key。旧版用 `phrase-<ms>-<seq>`，
    /// iOS 端 `Phrase.id` 是 UUID 解析失败会丢弃该条，下次 iOS 同步就把它写成墓碑删掉。
    #[test]
    fn new_sync_ids_are_ios_parseable_uuids() {
        let id = new_uuid();
        assert_eq!(id.len(), 36);
        assert!(is_uuid_string(&id));
        assert!(id.bytes().all(|b| !b.is_ascii_lowercase()));
        // UUID v4：版本位 4，变体位 8/9/A/B
        let b = id.as_bytes();
        assert_eq!(b[14], b'4');
        assert!(matches!(b[19], b'8' | b'9' | b'A' | b'B'));
        assert_ne!(new_uuid(), id);

        let mut entries: Vec<PcClipboardEntry> = Vec::new();
        assert!(merge_clipboard_text(&mut entries, "new clip", 1));
        assert!(is_uuid_string(&entries[0].id));
    }

    /// 回归：旧版 `phrase-...` / `clip-...` 或重复 ID 读取时迁移成 UUID，合法 UUID 保持不变。
    #[test]
    fn migrate_ids_replaces_legacy_and_duplicate_ids() {
        let keep = "A657ED69-718A-4F1B-AE31-63ED6998DA49".to_string();
        let mut items = vec![
            PcPhrase {
                id: keep.clone(),
                text: "a".into(),
                alias: None,
            },
            PcPhrase {
                id: "phrase-1797833408515-2".into(),
                text: "b".into(),
                alias: None,
            },
            PcPhrase {
                id: keep.clone(),
                text: "c".into(),
                alias: None,
            },
        ];
        assert!(migrate_ids(&mut items, |p| &mut p.id));
        assert_eq!(items[0].id, keep);
        assert!(is_uuid_string(&items[1].id));
        assert!(is_uuid_string(&items[2].id));
        assert_ne!(items[2].id, keep);
        assert_ne!(items[1].id, items[2].id);
        // 旧版 `phrase-...` 走确定性映射，与 iOS `SyncEngine.legacyKeyUUID` 的基准值一致
        assert_eq!(items[1].id, "63876945-27BF-54E5-83EF-EE44BA4CE158");
        // 再次迁移应无改动（幂等）
        assert!(!migrate_ids(&mut items, |p| &mut p.id));
    }

    /// 基准值：iOS `SyncEngine.legacyKeyUUID` 必须算出完全相同的 UUID（见 Swift 侧同名常量）。
    #[test]
    fn legacy_id_maps_to_stable_uuid() {
        assert_eq!(
            legacy_uuid("phrase-1797833408515-2"),
            "63876945-27BF-54E5-83EF-EE44BA4CE158"
        );
        assert_eq!(
            legacy_uuid("clip-1797834666556-4"),
            "E6EBA210-1307-57DA-977B-B8F99D9B8F3F"
        );
        assert!(is_uuid_string(&legacy_uuid("clip-1797834666556-4")));
    }

    /// 回归：PC 旧数据（`phrase-...`）迁移后与 iOS 规范化后的远端条目对齐，既不丢也不重复。
    #[test]
    fn migrated_legacy_phrase_aligns_with_ios_normalized_remote() {
        let old_id = "phrase-1797833408515-2";
        let uuid = legacy_uuid(old_id);
        let mut local_phrases = vec![PcPhrase {
            id: old_id.to_string(),
            text: "你好".into(),
            alias: None,
        }];
        assert!(migrate_ids(&mut local_phrases, |p| &mut p.id));
        assert_eq!(local_phrases[0].id, uuid);
        let item = |key: &str, updated_at: i64| SyncItem {
            key: key.to_string(),
            updated_at,
            deleted: false,
            text: Some("你好".into()),
            alias: None,
            date: None,
            pinned: None,
            code: None,
            source: None,
        };
        // PC 基线仍是旧 key，远端已被 iOS 规范化成 UUID
        let base = vec![item(old_id, 100)];
        let local = vec![item(&uuid, 0)];
        let remote = vec![item(&uuid, 150)];
        let merge = merge_collection(&base, &local, &remote, 200, Some(MAX_PHRASES), false);
        let live: Vec<&SyncItem> = merge.items.iter().filter(|i| !i.deleted).collect();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].key, uuid);
        assert_eq!(live[0].text.as_deref(), Some("你好"));
        // 旧 key 只剩一条墓碑，不会再被其他设备当成正常条目
        assert!(merge
            .items
            .iter()
            .any(|i| i.key == old_id && i.deleted));
    }
}
