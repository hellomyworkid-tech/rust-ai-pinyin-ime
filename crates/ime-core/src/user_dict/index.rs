//! 个人词库的内存索引：按敲的字母直接找到记录，不必每敲一键就把整个词库扫一遍。
//!
//! 索引只用来缩小范围，要不要这条记录仍由查询的函数判断。不落盘，也不随快照克隆（见 [`Derived`]）

use super::{t9_code_of_record, UserDict, UserWordRecord, MAX_REST_LETTERS, MIN_BEGINNING_LETTERS};
use std::collections::HashMap;
use std::sync::OnceLock;

/// 从词库正文推出来的东西：第一次用到时建，之后跟着学习增补，大批删减后重建。
/// 克隆出来的是空的，要用时再建：交给写盘线程的快照只用来落盘，不该带着它
#[derive(Debug)]
pub(super) struct Derived<T>(OnceLock<T>);

impl<T> Default for Derived<T> {
    fn default() -> Self {
        Self(OnceLock::new())
    }
}

impl<T> Clone for Derived<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<T> Derived<T> {
    pub(super) fn get_or_build(&self, build: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(build)
    }

    /// 已经建好的索引；还没建的不用增补，建的时候自然是全的
    pub(super) fn built(&mut self) -> Option<&mut T> {
        self.0.get_mut()
    }

    pub(super) fn set(&mut self, value: T) {
        self.0 = OnceLock::from(value);
    }
}

/// 一批键，首尾相接存在一个字符串里，编号就是放进来的先后。两万条各存一个 `String` 要多占一倍
#[derive(Debug, Default)]
struct Keys {
    text: String,
    ends: Vec<u32>,
}

impl Keys {
    fn with_capacity<'a>(keys: impl ExactSizeIterator<Item = &'a String> + Clone) -> Self {
        Self {
            ends: Vec::with_capacity(keys.len()),
            text: String::with_capacity(keys.map(String::len).sum()),
        }
    }

    fn push(&mut self, key: &str) -> u32 {
        self.text.push_str(key);
        self.ends.push(self.text.len() as u32);
        self.ends.len() as u32 - 1
    }

    fn get(&self, id: u32) -> &str {
        let id = id as usize;
        let start = if id == 0 { 0 } else { self.ends[id - 1] as usize };
        &self.text[start..self.ends[id] as usize]
    }
}

/// 从小到大排好的一批数，用二分查找。查键的那几份里每一项是（编码的哈希或压成整数的声母, 键的编号）
#[derive(Debug)]
struct Sorted<T>(Vec<T>);

impl<T> Default for Sorted<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Copy + Ord> Sorted<T> {
    /// 从头建索引（`building`）时先全部放进来，最后 [`Self::finish`] 一次排好；平时插到该在的位置
    fn put(&mut self, item: T, building: bool) {
        if building {
            self.0.push(item);
        } else {
            let at = self.0.partition_point(|known| *known < item);
            self.0.insert(at, item);
        }
    }

    fn finish(&mut self) {
        self.0.sort_unstable();
        self.0.shrink_to_fit();
    }

    fn range(&self, first: T, last: T) -> &[T] {
        let start = self.0.partition_point(|item| *item < first);
        let len = self.0[start..].partition_point(|item| *item <= last);
        &self.0[start..start + len]
    }
}

/// FNV-1a：前缀的哈希可以边走边得到
struct Fnv(u32);

impl Fnv {
    fn new() -> Self {
        Self(0x811c_9dc5)
    }

    fn add(&mut self, byte: u8) {
        self.0 = (self.0 ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }

    fn of(bytes: impl Iterator<Item = u8>) -> u32 {
        let mut hash = Self::new();
        bytes.for_each(|b| hash.add(b));
        hash.0
    }
}

/// 键「甲 \t 乙」的哈希
fn key_hash(first: impl Iterator<Item = u8>, second: &str) -> u32 {
    Fnv::of(first.chain([b'\t']).chain(second.bytes()))
}

/// 最长 12 个小写字母的声母串压成一个整数，每个字母 5 位、靠左对齐：整数的大小顺序就是字典序，
/// 以同样字母开头的排在一起。超过 12 个字母是 `None`
fn pack_initials(initials: &str) -> Option<u64> {
    if initials.len() > UserDict::MAX_JIANPIN_LETTERS {
        return None;
    }
    initials.bytes().enumerate().try_fold(0u64, |packed, (i, b)| {
        b.is_ascii_lowercase().then(|| packed | u64::from(b - b'a' + 1) << (5 * (UserDict::MAX_JIANPIN_LETTERS - 1 - i)))
    })
}

fn packed_len(packed: u64) -> usize {
    UserDict::MAX_JIANPIN_LETTERS - packed.trailing_zeros() as usize / 5
}

/// `UserDict::records` 的索引，查出来的都是它的键
#[derive(Debug, Default)]
pub(super) struct RecordIndex {
    keys: Keys,
    /// 每个键的哈希：给每个候选查记录时先用它排除，不必都拼出键来
    hashes: Sorted<u32>,
    /// 编码在九宫格上的数字串
    by_digits: Sorted<(u32, u32)>,
    /// 末音节没敲完时可能敲到的每一种开头（见 `shortest_beginning`）
    by_beginning: Sorted<(u32, u32)>,
    /// 每个字的声母（见 [`UserDict::derive_jianpin_key`]）
    by_initials: Sorted<(u64, u32)>,
}

impl RecordIndex {
    pub(super) fn build(records: &HashMap<String, UserWordRecord>) -> Self {
        let mut index = Self { keys: Keys::with_capacity(records.keys()), ..Self::default() };
        for (key, record) in records {
            index.put(key, record, true);
        }
        index.hashes.finish();
        index.by_digits.finish();
        index.by_beginning.finish();
        index.by_initials.finish();
        index
    }

    /// 学到一条新记录
    pub(super) fn add(&mut self, key: &str, record: &UserWordRecord) {
        self.put(key, record, false);
    }

    fn put(&mut self, key: &str, record: &UserWordRecord, building: bool) {
        let id = self.keys.push(key);
        self.hashes.put(Fnv::of(key.bytes()), building);
        if let Some(digits) = t9_code_of_record(record) {
            self.by_digits.put((Fnv::of(digits.bytes()), id), building);
        }
        let packed = UserDict::derive_jianpin_key(&record.code_key, &record.text).and_then(|jp| pack_initials(&jp));
        if let Some(packed) = packed {
            self.by_initials.put((packed, id), building);
        }
        let code = UserDict::normalize_key(&record.code_key);
        if let Some(shortest) = super::shortest_beginning(&code, &record.text).filter(|_| !record.typed_word) {
            let shortest = shortest.max(MIN_BEGINNING_LETTERS).max(code.len().saturating_sub(MAX_REST_LETTERS));
            let mut hash = Fnv::new();
            for (i, byte) in code.bytes().enumerate().take(code.len().saturating_sub(1)) {
                hash.add(byte);
                if i + 1 >= shortest {
                    self.by_beginning.put((hash.0, id), building);
                }
            }
        }
    }

    /// 编码 `code_key`（没有规范化的也行）下的 `text` 可能有记录。说没有就一定没有
    pub(super) fn may_have(&self, code_key: &str, text: &str) -> bool {
        let code = code_key.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase());
        let hash = key_hash(code, text);
        self.hashes.0.binary_search(&hash).is_ok()
    }

    /// 编码的数字串是 `digits` 的记录，先学到的在前。可能混进哈希相同的别的编码
    pub(super) fn by_digits(&self, digits: &str) -> impl Iterator<Item = &str> {
        self.find(&self.by_digits, digits)
    }

    /// 敲到 `beginning`、末音节还没敲完的记录。可能混进哈希相同的别的编码
    pub(super) fn by_beginning(&self, beginning: &str) -> impl Iterator<Item = &str> {
        self.find(&self.by_beginning, beginning)
    }

    fn find<'a>(&'a self, entries: &'a Sorted<(u32, u32)>, code: &str) -> impl Iterator<Item = &'a str> {
        let hash = Fnv::of(code.bytes());
        entries.range((hash, 0), (hash, u32::MAX)).iter().map(|&(_, id)| self.keys.get(id))
    }

    /// 声母正好是 `initials` 的记录，和以它开头、至多长 `max_longer` 个字母的记录。第二项是声母的个数
    pub(super) fn by_initials(&self, initials: &str, max_longer: usize) -> impl Iterator<Item = (&str, usize)> {
        let range = pack_initials(initials).map_or(&[][..], |first| {
            // 后面的字母不管是什么，都落在空出来的低位里
            let last = if max_longer == 0 { first } else { first | ((1 << (5 * (UserDict::MAX_JIANPIN_LETTERS - initials.len()))) - 1) };
            self.by_initials.range((first, 0), (last, u32::MAX))
        });
        let max_len = initials.len() + max_longer;
        range.iter().map(|&(packed, id)| (self.keys.get(id), packed_len(packed))).filter(move |&(_, len)| len <= max_len)
    }
}

/// `UserDict::user_bigrams` 的索引：从前一个词找到搭配过的后一个词
#[derive(Debug, Default)]
pub(super) struct BigramIndex {
    keys: Keys,
    /// 每个键的哈希，用处同 [`RecordIndex::hashes`]
    hashes: Sorted<u32>,
    by_prev: Sorted<(u32, u32)>,
}

impl BigramIndex {
    pub(super) fn build(bigrams: &HashMap<String, f32>) -> Self {
        let mut index = Self { keys: Keys::with_capacity(bigrams.keys()), ..Self::default() };
        for key in bigrams.keys() {
            index.put(key, true);
        }
        index.hashes.finish();
        index.by_prev.finish();
        index
    }

    pub(super) fn add(&mut self, key: &str) {
        self.put(key, false);
    }

    fn put(&mut self, key: &str, building: bool) {
        self.hashes.put(Fnv::of(key.bytes()), building);
        if let Some((prev, _)) = key.split_once('\t') {
            let id = self.keys.push(key);
            self.by_prev.put((Fnv::of(prev.bytes()), id), building);
        }
    }

    /// `prev` 之后可能搭配过 `next`。说没有就一定没有
    pub(super) fn may_have(&self, prev: &str, next: &str) -> bool {
        self.hashes.0.binary_search(&key_hash(prev.bytes(), next)).is_ok()
    }

    /// 前一个词是 `prev` 的搭配：（`user_bigrams` 的键, 后一个词）
    pub(super) fn followers<'a, 'b>(&'a self, prev: &'b str) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a, 'b> {
        let hash = Fnv::of(prev.bytes());
        self.by_prev.range((hash, 0), (hash, u32::MAX)).iter().filter_map(move |&(_, id)| {
            let key = self.keys.get(id);
            let (key_prev, next) = key.split_once('\t')?;
            (key_prev == prev).then_some((key, next))
        })
    }
}
