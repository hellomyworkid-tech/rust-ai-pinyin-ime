//! 个人词库文件的读取、备份和清空。
//!
//! 学习记录丢了找不回来，所以读不出来的文件绝不直接覆盖：暂时读不了的先不写，坏掉的先另存再写。
//! 词库文件 `user_dict.json` 旁边可能有：
//! - `user_dict.json.bak`：备份，至多比词库旧一天（见 [`keep_spare`]）；
//! - `user_dict.json.damaged-<毫秒>`：坏掉的旧文件，至多 [`MAX_DAMAGED`] 份；
//! - `user_dict.json.<进程号>.<计数>.tmp`：正在写的临时文件。
//!
//! 它们都有用户敲过的字，清空时一并删除（见 [`remove_all`]）

use super::{unique_tmp_path, FileStamp, UserDict};
use std::ffi::OsString;
use std::fs::{self, DirEntry};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// 备份隔多久换一次，也就是词库坏了最多丢多久的学习
const SPARE_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// 坏掉的旧文件留几份
const MAX_DAMAGED: usize = 3;
const DAMAGED: &str = "damaged-";

/// 词库文件现在是什么情况
pub(crate) enum Stored {
    /// 没有这个文件：新用户，或者清空过
    Missing,
    /// 读出来了。`cleaned` 表示清掉了历史残片，要写回去
    Read { dict: UserDict, cleaned: bool, stamp: FileStamp },
    /// 现在读不了（没有权限、I/O 错误），内容多半是好的：不能写，以后再试
    Unreadable(io::Error),
    /// 内容坏了。`kept` 是另存的结果，没能另存时同样不能写
    Damaged { error: io::Error, kept: io::Result<()> },
}

pub(crate) fn read(path: &Path) -> Stored {
    // 先取文件的修改时间与长度再读内容：两步之间文件若被换掉，下次检查会发现不一致并重读，不会漏掉
    let stamp = match FileStamp::probe(path) {
        Ok(Some(stamp)) => stamp,
        Ok(None) => return Stored::Missing,
        Err(error) => return Stored::Unreadable(error),
    };
    let json = match fs::read(path) {
        Ok(json) => json,
        Err(error) if error.kind() == ErrorKind::NotFound => return Stored::Missing,
        Err(error) => return Stored::Unreadable(error),
    };
    match UserDict::from_json_bytes(&json) {
        Ok((dict, cleaned)) => Stored::Read { dict, cleaned, stamp },
        // 空文件里没有可留的，也别让它挤掉真有内容的
        Err(error) if json.is_empty() => Stored::Damaged { error, kept: Ok(()) },
        Err(error) => Stored::Damaged { error, kept: set_aside(path, stamp) },
    }
}

/// 备份里的词库；没有备份或者备份也坏了时是 `None`
pub(crate) fn read_spare(path: &Path) -> Option<UserDict> {
    let json = fs::read(companion(path, "bak")).ok()?;
    UserDict::from_json_bytes(&json).ok().map(|(dict, _)| dict)
}

/// 写新版本之前调用：备份没有、或者旧到该换了，就把现在的词库文件留作备份。
///
/// `known` 是本引擎读入或写出的那一份：只备份确知是好的版本，否则坏文件会顶掉好备份。
/// 备份是同一份数据的硬链接，不多写一遍；平时每次上屏的写入都不强制落盘（那要唤醒闪存，很费电），
/// 断电可能弄坏最近几次写的文件，所以只在换备份时让它真正落盘，一天一次
pub(crate) fn keep_spare(path: &Path, known: Option<FileStamp>) -> io::Result<()> {
    let spare = companion(path, "bak");
    let Some(current) = FileStamp::probe(path)? else {
        // 词库文件被删了，就是要清空：不能让旧备份以后又把它带回来
        return remove_companions(path, is_copy);
    };
    if known != Some(current) {
        return Ok(());
    }
    // 修改时间在将来（调过系统时间）的也换掉，否则可能很久都不再备份
    let is_recent = FileStamp::probe(&spare)?
        .and_then(|stamp| stamp.modified?.elapsed().ok())
        .is_some_and(|age| age < SPARE_MAX_AGE);
    if is_recent {
        return Ok(());
    }
    duplicate(path, &spare, true)
}

/// 清空：删掉词库文件和旁边所有带着学习记录的文件。先删词库文件，万一中途被打断，剩下的也不会再被读入。
/// 一个删不掉也接着删别的，最后报告第一个错误
pub(crate) fn remove_all(path: &Path) -> io::Result<()> {
    // 不带进程号的 `.tmp` 是旧版本用的名字
    remove_if_present(path).and(remove_companions(path, |rest| is_copy(rest) || is_tmp(rest) || rest == "tmp"))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn remove_companions(path: &Path, is_ours: fn(&str) -> bool) -> io::Result<()> {
    companions(path)
        .iter()
        .filter(|(rest, _)| is_ours(rest))
        .fold(Ok(()), |removed, (_, entry)| removed.and(remove_if_present(&entry.path())))
}

/// 把坏掉的词库文件另存在旁边。名字取自文件自己的修改时间，几个键盘进程同时发现也只留一份
fn set_aside(path: &Path, stamp: FileStamp) -> io::Result<()> {
    let millis = stamp.modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis());
    let target = companion(path, &format!("{DAMAGED}{millis}"));
    if !target.exists() {
        duplicate(path, &target, false)?;
    }
    let mut kept: Vec<u128> = companions(path).iter().filter_map(|(rest, _)| damaged_at(rest)).collect();
    kept.sort_unstable_by(|a, b| b.cmp(a));
    for old in kept.into_iter().skip(MAX_DAMAGED) {
        let _ = fs::remove_file(companion(path, &format!("{DAMAGED}{old}")));
    }
    Ok(())
}

/// 让 `target` 也指向 `path` 现在的内容，`path` 不动。不支持硬链接的地方复制一份
fn duplicate(path: &Path, target: &Path, flush_to_disk: bool) -> io::Result<()> {
    let tmp = unique_tmp_path(path);
    let made = fs::hard_link(path, &tmp)
        .or_else(|_| fs::copy(path, &tmp).map(drop))
        .and_then(|()| {
            if flush_to_disk {
                // Windows 上要有写权限才能落盘
                fs::OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
            }
            fs::rename(&tmp, target)
        });
    // 两个名字已经是同一个文件时，改名什么也不做，临时名字还在
    let _ = fs::remove_file(&tmp);
    made
}

/// `path` 旁边的 `<文件名>.<rest>`
fn companion(path: &Path, rest: &str) -> PathBuf {
    let mut name: OsString = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(rest);
    path.with_file_name(name)
}

/// `path` 旁边所有叫 `<文件名>.<某某>` 的文件，第一项是「某某」
pub(super) fn companions(path: &Path) -> Vec<(String, DirEntry)> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let prefix = format!("{name}.");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let rest = entry.file_name().to_str()?.strip_prefix(&prefix)?.to_string();
            Some((rest, entry))
        })
        .collect()
}

/// `<进程号>.<计数>.tmp`
pub(super) fn is_tmp(rest: &str) -> bool {
    let is_number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    rest.strip_suffix(".tmp")
        .and_then(|middle| middle.split_once('.'))
        .is_some_and(|(pid, n)| is_number(pid) && is_number(n))
}

/// 备份和坏掉的旧文件
fn is_copy(rest: &str) -> bool {
    rest == "bak" || damaged_at(rest).is_some()
}

fn damaged_at(rest: &str) -> Option<u128> {
    rest.strip_prefix(DAMAGED)?.parse().ok()
}
