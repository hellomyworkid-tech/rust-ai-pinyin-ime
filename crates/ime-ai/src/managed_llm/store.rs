//! 本机上的引擎和模型文件：下载、核对、处理旧版本留下的文件。
//!
//! 规矩只有一条：没有核对过的文件不用。启动引擎必须拿着 [`VerifiedEngine`] 和 [`VerifiedModel`]，
//! 它们只有在大小和 SHA-256 都对得上时才拿得到。

use super::published::{EngineFile, Published};
use super::sha256;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const ENGINE_EXE: &str = "llama-server.exe";

/// 一个下载地址，和从这个地址应该得到的文件
#[derive(Debug, Clone, Copy)]
pub struct DownloadSource {
    pub url: &'static str,
    pub file: Published,
}

/// 和系统打交道的几件事，测试里换成假的
pub trait System {
    /// 把一个地址上的文件下载到 `to`。`name` 是给用户看的名字
    fn fetch(&self, source: &DownloadSource, to: &Path, name: &str) -> Result<(), FetchError>;
    fn unpack(&self, archive: &Path, dir: &Path) -> Result<(), String>;
    fn stop_server(&self);
    /// 给用户看的进度
    fn report(&self, text: &str);
}

/// 从一个地址下载失败的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// 连不上、中途断开、服务器报错
    Unreachable,
    /// 下到的内容和官方发布的不一致
    WrongFile,
    /// 本机的问题（没有 curl.exe、写不进磁盘），换地址也没用
    Local(String),
}

/// 每个地址都没下成的原因
#[derive(Debug, PartialEq, Eq)]
pub enum DownloadError {
    /// 全部连不上
    Unreachable,
    /// 下到的都没通过校验
    Rejected { others_unreachable: bool },
    Local(String),
}

impl DownloadError {
    pub fn message(&self, name: &str) -> String {
        let name = in_chinese_text(name);
        match self {
            Self::Unreachable => format!("下载{name}失败，请检查网络连接"),
            Self::Rejected { others_unreachable: false } => {
                format!("下载的{name}未通过校验，已删除，请稍后重试")
            }
            Self::Rejected { others_unreachable: true } => {
                format!("下载的{name}未通过校验，已删除；其他下载源无法连接，请检查网络连接")
            }
            Self::Local(reason) => reason.clone(),
        }
    }
}

/// 西文名夹在中文里，两边要留空格
pub fn in_chinese_text(name: &str) -> String {
    if name.is_ascii() {
        format!(" {name} ")
    } else {
        name.to_string()
    }
}

/// 依次试各个地址：下完先核对大小和 SHA-256，对得上才改名成 `dest`；对不上就删掉，换下一个
pub fn download(
    sources: &[DownloadSource],
    dest: &Path,
    name: &str,
    system: &dyn System,
) -> Result<(), DownloadError> {
    let part = dest.with_extension("part");
    let mut unreachable = false;
    let mut rejected = false;
    for source in sources {
        // 上次中断留下的半截文件不能算进来
        let _ = fs::remove_file(&part);
        let result = system.fetch(source, &part, name).and_then(|()| {
            system.report(&format!("正在校验{}…", in_chinese_text(name).trim_end()));
            match source.file.matches(&part) {
                Ok(true) => Ok(()),
                Ok(false) => Err(FetchError::WrongFile),
                Err(e) => Err(FetchError::Local(format!("读取下载的文件失败：{e}"))),
            }
        });
        let result = result.and_then(|()| {
            fs::rename(&part, dest).map_err(|e| FetchError::Local(format!("保存下载的文件失败：{e}")))
        });
        let Err(error) = result else { return Ok(()) };
        let _ = fs::remove_file(&part);
        match error {
            FetchError::Unreachable => unreachable = true,
            FetchError::WrongFile => rejected = true,
            FetchError::Local(reason) => return Err(DownloadError::Local(reason)),
        }
    }
    Err(if rejected {
        DownloadError::Rejected { others_unreachable: unreachable }
    } else {
        DownloadError::Unreachable
    })
}

/// 核对过的引擎：`engine\` 里它要用的每个文件都和官方发布的一致
#[derive(Debug)]
pub struct VerifiedEngine {
    dir: PathBuf,
}

impl VerifiedEngine {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn exe(&self) -> PathBuf {
        self.dir.join(ENGINE_EXE)
    }
}

/// 核对过的模型文件
#[derive(Debug)]
pub struct VerifiedModel {
    path: PathBuf,
}

impl VerifiedModel {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 存放引擎和模型的目录
///
/// ```text
/// engine\       引擎，只从这里运行
/// models\       模型；核对过的旁边有一个 <文件名>.sha256
/// *.exe、*.dll  0.2.0 及更早的版本把引擎直接解压在根目录，没有核对过，不从这里运行
/// ```
pub struct LlmStore {
    root: PathBuf,
}

impl LlmStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn engine_dir(&self) -> PathBuf {
        self.root.join("engine")
    }

    pub fn model_path(&self, filename: &str) -> PathBuf {
        self.root.join("models").join(filename)
    }

    /// 本机有没有引擎，不管核对过没有。只看文件在不在，界面绘制时也能调用
    pub fn has_engine(&self) -> bool {
        self.engine_dir().join(ENGINE_EXE).exists() || self.root.join(ENGINE_EXE).exists()
    }

    /// 核对本机已有的引擎，不联网。没有或对不上时返回 `None`
    pub fn local_engine(&self, files: &[EngineFile]) -> Option<VerifiedEngine> {
        self.check_engine(files).or_else(|| self.adopt_old_engine(files))
    }

    /// 拿到核对过的引擎：本机已有的对得上就直接用，否则下载
    pub fn obtain_engine(
        &self,
        sources: &[DownloadSource],
        files: &[EngineFile],
        system: &dyn System,
    ) -> Result<VerifiedEngine, String> {
        const NAME: &str = "推理引擎";
        if self.has_engine() {
            system.report("正在校验推理引擎…");
            if let Some(engine) = self.local_engine(files) {
                return Ok(engine);
            }
        }

        system.report("正在下载推理引擎 llama.cpp（约 37 MB）…");
        let archive = self.root.join("llama-engine.zip");
        download(sources, &archive, NAME, system).map_err(|e| e.message(NAME))?;

        system.report("正在解压推理引擎…");
        // 正在运行的引擎占着 engine\ 里的文件，不先停掉就清不空
        system.stop_server();
        let dir = self.engine_dir();
        let unpacked = recreate_dir(&dir)
            .map_err(|e| format!("无法写入推理引擎目录：{e}"))
            .and_then(|()| system.unpack(&archive, &dir))
            .and_then(|()| {
                self.check_engine(files)
                    .ok_or_else(|| "推理引擎解压后不完整，请检查磁盘空间，以及是否被安全软件拦截".to_string())
            });
        let _ = fs::remove_file(&archive);
        if unpacked.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        unpacked
    }

    fn check_engine(&self, files: &[EngineFile]) -> Option<VerifiedEngine> {
        let dir = self.engine_dir();
        let all_match = files.iter().all(|f| {
            let path = dir.join(f.name);
            (f.optional && !path.exists()) || f.file.matches(&path).unwrap_or(false)
        });
        all_match.then_some(VerifiedEngine { dir })
    }

    /// 接手旧版本解压在根目录的引擎：把清单里的文件复制到 `engine\`，再核对复制出来的这一份。
    /// 对得上就用，用户不必重新下载；对不上就不用，原来的文件不动。
    ///
    /// 不在原处核对、原处运行：引擎会加载自己目录里所有名为 `ggml-*-*.dll` 的文件，
    /// 旧压缩包里要是多带了一个，只核对清单里的文件发现不了。
    fn adopt_old_engine(&self, files: &[EngineFile]) -> Option<VerifiedEngine> {
        let mut found = Vec::new();
        for f in files {
            let old = self.root.join(f.name);
            match old.metadata() {
                Ok(meta) if meta.len() == f.file.bytes => found.push((old, f.name)),
                Err(e) if f.optional && e.kind() == io::ErrorKind::NotFound => {}
                // 缺文件或大小不对，不用再往下看
                _ => return None,
            }
        }

        let dir = self.engine_dir();
        let copied = recreate_dir(&dir)
            .and_then(|()| found.iter().try_for_each(|(old, name)| fs::copy(old, dir.join(name)).map(drop)));
        let engine = copied.ok().and_then(|()| self.check_engine(files));
        if engine.is_some() {
            for (old, _) in &found {
                let _ = fs::remove_file(old);
            }
        } else {
            let _ = fs::remove_dir_all(&dir);
        }
        engine
    }

    /// 核对本机已有的模型，不联网。没有或对不上时返回 `None`。
    ///
    /// 模型有几百 MB，核对过一次就记下来，文件没有变过的话以后不再读一遍。
    pub fn local_model(&self, filename: &str, expected: &Published) -> Option<VerifiedModel> {
        let path = self.model_path(filename);
        if path.metadata().ok()?.len() != expected.bytes {
            return None;
        }
        if !was_checked(&path, expected) {
            if !expected.matches(&path).unwrap_or(false) {
                return None;
            }
            remember_checked(&path, expected);
        }
        Some(VerifiedModel { path })
    }

    /// 拿到核对过的模型：本机已有的对得上就直接用，否则下载。`urls` 里都是同一个文件
    pub fn obtain_model(
        &self,
        filename: &str,
        name: &str,
        expected: &Published,
        urls: &[&'static str],
        system: &dyn System,
    ) -> Result<VerifiedModel, String> {
        let path = self.model_path(filename);
        if path.exists() {
            system.report(&format!("正在校验 {name}…"));
            if let Some(model) = self.local_model(filename, expected) {
                return Ok(model);
            }
        }

        let sources: Vec<_> = urls.iter().map(|&url| DownloadSource { url, file: *expected }).collect();
        download(&sources, &path, name, system).map_err(|e| e.message(name))?;
        remember_checked(&path, expected);
        Ok(VerifiedModel { path })
    }
}

/// 模型核对通过的记录：放在 `<模型文件名>.sha256`，内容是 SHA-256 和模型文件当时的修改时间。
/// 文件换过，修改时间就对不上，要重新核对
fn checked_note(model: &Path, expected: &Published) -> Option<(PathBuf, String)> {
    let modified = model.metadata().ok()?.modified().ok()?;
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let mut path = model.as_os_str().to_owned();
    path.push(".sha256");
    Some((path.into(), format!("{} {nanos}", sha256::to_hex(&expected.sha256))))
}

fn was_checked(model: &Path, expected: &Published) -> bool {
    checked_note(model, expected).is_some_and(|(path, text)| fs::read_to_string(path).is_ok_and(|t| t == text))
}

fn remember_checked(model: &Path, expected: &Published) {
    if let Some((path, text)) = checked_note(model, expected) {
        // 没记下来也不要紧，下次再核对一遍
        let _ = fs::write(path, text);
    }
}

fn recreate_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::create_dir_all(dir)
}
