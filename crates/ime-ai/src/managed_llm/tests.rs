//! 下载核对和旧文件处理的测试。
//!
//! 下载和解压换成假的，文件只有几个字节，SHA-256 是真算的。最后一组用真的 `curl` 和本机上的小服务器，
//! 检查命令行参数和退出码；要用官方压缩包的那条默认跳过，见它的说明。

use super::published::{EngineFile, Published, ENGINE_CPU_ZIP, ENGINE_FILES, ENGINE_VULKAN_ZIP};
use super::sha256::{self, Sha256};
use super::store::{download, DownloadError, DownloadSource, FetchError, LlmStore, System, ENGINE_EXE};
use super::{BuiltinModelTier, WindowsSystem, CURL, ENGINE_SOURCES};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ime-managed-llm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("models")).unwrap();
        Self(dir)
    }

    fn store(&self) -> LlmStore {
        LlmStore::new(self.0.clone())
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn published(data: &[u8]) -> Published {
    let mut hasher = Sha256::new();
    hasher.update(data);
    Published { bytes: data.len() as u64, sha256: hasher.finish() }
}

fn names_in(dir: &Path) -> BTreeSet<String> {
    let Ok(entries) = fs::read_dir(dir) else { return BTreeSet::new() };
    entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
}

/// 假的系统：每个地址给什么、压缩包里有什么，都由测试定。没有写明的地址都连不上
#[derive(Default)]
struct FakeSystem {
    served: HashMap<&'static str, Result<Vec<u8>, FetchError>>,
    archive: Vec<(&'static str, &'static [u8])>,
    /// 依次做了什么：下载的地址、"unpack"、"stop"
    done: RefCell<Vec<String>>,
}

impl FakeSystem {
    fn serve(mut self, url: &'static str, data: &[u8]) -> Self {
        self.served.insert(url, Ok(data.to_vec()));
        self
    }

    fn done(&self) -> Vec<String> {
        self.done.take()
    }
}

impl System for FakeSystem {
    fn fetch(&self, source: &DownloadSource, to: &Path, _name: &str) -> Result<(), FetchError> {
        self.done.borrow_mut().push(source.url.to_string());
        let data = self.served.get(source.url).cloned().unwrap_or(Err(FetchError::Unreachable))?;
        fs::write(to, data).unwrap();
        Ok(())
    }

    fn unpack(&self, _archive: &Path, dir: &Path) -> Result<(), String> {
        self.done.borrow_mut().push("unpack".to_string());
        for (name, data) in &self.archive {
            fs::write(dir.join(name), data).unwrap();
        }
        Ok(())
    }

    fn stop_server(&self) {
        self.done.borrow_mut().push("stop".to_string());
    }

    fn report(&self, _text: &str) {}
}

// ---------------------------------------------------------------------------------------------
// 下载：核对大小和 SHA-256，不对就换下一个地址
// ---------------------------------------------------------------------------------------------

const GOOD: &[u8] = b"official file";

fn two_sources() -> [DownloadSource; 2] {
    ["mirror", "github"].map(|url| DownloadSource { url, file: published(GOOD) })
}

#[test]
fn a_matching_download_is_installed() {
    let dir = TempDir::new("match");
    let dest = dir.join("file.zip");
    let system = FakeSystem::default().serve("mirror", GOOD);

    download(&two_sources(), &dest, "推理引擎", &system).unwrap();

    assert_eq!(fs::read(&dest).unwrap(), GOOD);
    assert_eq!(system.done(), ["mirror"], "第一个地址就对，不用再下");
    assert!(!dir.join("file.part").exists());
}

#[test]
fn wrong_size_and_wrong_content_are_rejected() {
    let dir = TempDir::new("reject");
    let dest = dir.join("file.zip");
    let cases: [(&str, &[u8]); 4] = [
        ("偏小", b"official fil"),
        ("偏大", b"official file!"),
        ("空的", b""),
        ("大小相同、内容不同", b"Official file"),
    ];
    for (what, data) in cases {
        let system = FakeSystem::default().serve("mirror", data).serve("github", data);
        let error = download(&two_sources(), &dest, "推理引擎", &system).unwrap_err();
        assert_eq!(error, DownloadError::Rejected { others_unreachable: false }, "{what}");
        assert_eq!(system.done(), ["mirror", "github"], "{what}");
        assert!(!dest.exists(), "{what}：没通过校验的文件不能变成正式文件");
        assert!(!dir.join("file.part").exists(), "{what}：临时文件要删掉");
    }
}

#[test]
fn a_wrong_file_falls_through_to_the_next_source() {
    let dir = TempDir::new("next");
    let dest = dir.join("file.zip");
    let system = FakeSystem::default().serve("mirror", b"replaced file").serve("github", GOOD);

    download(&two_sources(), &dest, "推理引擎", &system).unwrap();

    assert_eq!(system.done(), ["mirror", "github"]);
    assert_eq!(fs::read(&dest).unwrap(), GOOD);
}

/// 各个地址的文件可以不同（Vulkan 版和 CPU 版），要按各自的来核对
#[test]
fn each_source_is_checked_against_its_own_file() {
    let dir = TempDir::new("own");
    let dest = dir.join("file.zip");
    let sources = [
        DownloadSource { url: "vulkan", file: published(b"vulkan build") },
        DownloadSource { url: "cpu", file: published(b"cpu build") },
    ];

    let system = FakeSystem::default().serve("cpu", b"cpu build");
    download(&sources, &dest, "推理引擎", &system).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"cpu build");

    fs::remove_file(&dest).unwrap();
    let swapped = FakeSystem::default().serve("vulkan", b"cpu build").serve("cpu", b"vulkan build");
    assert!(download(&sources, &dest, "推理引擎", &swapped).is_err());
    assert!(!dest.exists());
}

#[test]
fn messages_tell_verification_from_network_failure() {
    let dir = TempDir::new("messages");
    let dest = dir.join("file.zip");
    let message = |system: FakeSystem, name: &str| {
        download(&two_sources(), &dest, name, &system).unwrap_err().message(name)
    };

    assert_eq!(message(FakeSystem::default(), "推理引擎"), "下载推理引擎失败，请检查网络连接");
    assert_eq!(message(FakeSystem::default(), "Qwen2.5-0.5B"), "下载 Qwen2.5-0.5B 失败，请检查网络连接");
    assert_eq!(
        message(FakeSystem::default().serve("mirror", b"x").serve("github", b"y"), "推理引擎"),
        "下载的推理引擎未通过校验，已删除，请稍后重试"
    );
    assert_eq!(
        message(FakeSystem::default().serve("mirror", b"x"), "Qwen2.5-0.5B"),
        "下载的 Qwen2.5-0.5B 未通过校验，已删除；其他下载源无法连接，请检查网络连接"
    );
}

#[test]
fn a_local_failure_does_not_try_other_sources() {
    let dir = TempDir::new("local");
    let mut system = FakeSystem::default().serve("github", GOOD);
    system.served.insert("mirror", Err(FetchError::Local("磁盘已满".to_string())));

    let error = download(&two_sources(), &dir.join("file.zip"), "推理引擎", &system).unwrap_err();

    assert_eq!(error, DownloadError::Local("磁盘已满".to_string()));
    assert_eq!(system.done(), ["mirror"]);
}

#[test]
fn a_failed_download_leaves_the_existing_file_alone() {
    let dir = TempDir::new("keep");
    let dest = dir.join("file.zip");
    fs::write(&dest, "earlier file").unwrap();
    // 上次中断留下的临时文件，内容碰巧是对的，也不能当成这次下好的
    fs::write(dir.join("file.part"), GOOD).unwrap();

    assert!(download(&two_sources(), &dest, "推理引擎", &FakeSystem::default()).is_err());

    assert_eq!(fs::read(&dest).unwrap(), b"earlier file");
    assert!(!dir.join("file.part").exists());
}

// ---------------------------------------------------------------------------------------------
// 引擎：没有核对过的不解压、不运行；旧版本留下的对得上就接着用
// ---------------------------------------------------------------------------------------------

const ARCHIVE: &[u8] = b"engine archive";
const VULKAN_BUILD: [(&str, &[u8]); 3] =
    [(ENGINE_EXE, b"server"), ("ggml-cpu-x64.dll", b"cpu backend"), ("ggml-vulkan.dll", b"vulkan backend")];

fn engine_files() -> Vec<EngineFile> {
    VULKAN_BUILD
        .iter()
        .map(|&(name, data)| EngineFile { name, file: published(data), optional: name == "ggml-vulkan.dll" })
        .collect()
}

fn engine_sources() -> [DownloadSource; 1] {
    [DownloadSource { url: "github", file: published(ARCHIVE) }]
}

/// 0.2.0 及更早的版本留下的样子：引擎解压在根目录
fn write_old_engine(dir: &Path, files: &[(&str, &[u8])]) {
    for (name, data) in files {
        fs::write(dir.join(name), data).unwrap();
    }
}

#[test]
fn a_new_engine_runs_from_its_own_directory() {
    let dir = TempDir::new("engine-new");
    let mut system = FakeSystem::default().serve("github", ARCHIVE);
    system.archive = VULKAN_BUILD.to_vec();

    let engine = dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap();

    assert_eq!(system.done(), ["github", "stop", "unpack"]);
    assert_eq!(engine.dir(), dir.join("engine"));
    assert_eq!(engine.exe(), dir.join("engine").join(ENGINE_EXE));
    assert!(!dir.join("llama-engine.zip").exists(), "装好后压缩包不留");

    dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap();
    assert!(system.done().is_empty(), "已经装好的不再下载");
}

#[test]
fn an_archive_that_fails_verification_is_never_unpacked() {
    let dir = TempDir::new("engine-bad-archive");
    let mut system = FakeSystem::default().serve("github", b"evil01 archive");
    system.archive = VULKAN_BUILD.to_vec();

    let error = dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap_err();

    assert!(error.contains("未通过校验"), "{error}");
    assert_eq!(system.done(), ["github"], "不能走到解压");
    assert_eq!(names_in(&dir), BTreeSet::from(["models".to_string()]), "什么都不留下");
}

#[test]
fn an_incomplete_unpack_is_not_used() {
    let dir = TempDir::new("engine-incomplete");
    let mut system = FakeSystem::default().serve("github", ARCHIVE);
    system.archive = VULKAN_BUILD[..1].to_vec();

    let error = dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap_err();

    assert!(error.contains("解压后不完整"), "{error}");
    assert!(!dir.join("engine").exists());
    assert!(dir.store().local_engine(&engine_files()).is_none());
}

#[test]
fn an_engine_changed_after_install_is_refused() {
    let dir = TempDir::new("engine-changed");
    let mut system = FakeSystem::default().serve("github", ARCHIVE);
    system.archive = VULKAN_BUILD.to_vec();
    dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap();
    assert!(dir.store().local_engine(&engine_files()).is_some());

    fs::write(dir.join("engine/ggml-cpu-x64.dll"), "CPU backend").unwrap();
    assert!(dir.store().local_engine(&engine_files()).is_none());

    // 用户点了重新下载：换成对的
    system.done();
    dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap();
    assert_eq!(system.done(), ["github", "stop", "unpack"]);
    assert!(dir.store().local_engine(&engine_files()).is_some());
}

#[test]
fn a_matching_old_engine_is_adopted_without_downloading() {
    let dir = TempDir::new("old-good");
    write_old_engine(&dir, &VULKAN_BUILD);
    // 压缩包里的别的工具，还有一个清单上没有、引擎却会去加载的 DLL
    write_old_engine(&dir, &[("llama-bench.exe", b"tool"), ("ggml-cpu-extra.dll", b"unknown")]);
    assert!(dir.store().has_engine());

    let system = FakeSystem::default();
    let engine = dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap();

    assert!(system.done().is_empty(), "不联网");
    assert_eq!(engine.dir(), dir.join("engine"));
    let expected: BTreeSet<_> = VULKAN_BUILD.iter().map(|(name, _)| name.to_string()).collect();
    assert_eq!(names_in(&dir.join("engine")), expected, "只带走核对过的文件");
    let left = ["engine", "ggml-cpu-extra.dll", "llama-bench.exe", "models"].map(String::from);
    assert_eq!(names_in(&dir), BTreeSet::from(left));

    assert!(dir.store().local_engine(&engine_files()).is_some(), "以后启动直接用新位置的");
}

#[test]
fn an_old_engine_that_does_not_match_is_refused_and_replaced_on_request() {
    let changed: [(&str, &[u8]); 3] =
        [(ENGINE_EXE, b"server"), ("ggml-cpu-x64.dll", b"CPU backend"), ("ggml-vulkan.dll", b"vulkan backend")];
    let shorter: [(&str, &[u8]); 3] =
        [(ENGINE_EXE, b"serve"), ("ggml-cpu-x64.dll", b"cpu backend"), ("ggml-vulkan.dll", b"vulkan backend")];
    let wrong_vulkan: [(&str, &[u8]); 3] =
        [(ENGINE_EXE, b"server"), ("ggml-cpu-x64.dll", b"cpu backend"), ("ggml-vulkan.dll", b"VULKAN BACKEND")];
    let missing: [(&str, &[u8]); 1] = [(ENGINE_EXE, b"server")];
    let cases: [(&str, &[(&str, &[u8])]); 4] = [
        ("DLL 内容变了", &changed),
        ("exe 大小变了", &shorter),
        ("Vulkan 的 DLL 不对", &wrong_vulkan),
        ("缺 DLL", &missing),
    ];
    for (what, old) in cases {
        let dir = TempDir::new("old-bad");
        write_old_engine(&dir, old);
        let before = names_in(&dir);

        assert!(dir.store().local_engine(&engine_files()).is_none(), "{what}");
        assert_eq!(names_in(&dir), before, "{what}：原来的文件不动，也不留半成品");

        let mut system = FakeSystem::default().serve("github", ARCHIVE);
        system.archive = VULKAN_BUILD.to_vec();
        dir.store().obtain_engine(&engine_sources(), &engine_files(), &system).unwrap();
        assert_eq!(system.done(), ["github", "stop", "unpack"], "{what}");
    }
}

/// 以前 Vulkan 版没下成、装了 CPU 版的用户，也不用重新下载
#[test]
fn an_old_cpu_only_engine_is_adopted() {
    let dir = TempDir::new("old-cpu");
    write_old_engine(&dir, &VULKAN_BUILD[..2]);
    assert!(dir.store().local_engine(&engine_files()).is_some());
    assert!(!dir.join(ENGINE_EXE).exists());
}

// ---------------------------------------------------------------------------------------------
// 模型
// ---------------------------------------------------------------------------------------------

const MODEL: &[u8] = b"gguf model";

#[test]
fn an_old_model_is_checked_once_and_remembered() {
    let dir = TempDir::new("model-old");
    let path = dir.join("models/m.gguf");
    fs::write(&path, MODEL).unwrap();
    assert_eq!(dir.store().local_model("m.gguf", &published(MODEL)).unwrap().path(), path);

    // 内容变了、大小和修改时间都没变：还是通过，说明没有再读一遍
    let modified = path.metadata().unwrap().modified().unwrap();
    fs::write(&path, b"GGUF MODEL").unwrap();
    fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    assert!(dir.store().local_model("m.gguf", &published(MODEL)).is_some());

    // 修改时间也变了，说明文件换过：重新核对
    let later = modified + std::time::Duration::from_secs(5);
    fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
    assert!(dir.store().local_model("m.gguf", &published(MODEL)).is_none());
}

#[test]
fn an_old_model_that_does_not_match_is_downloaded_again() {
    for old in [&b"GGUF MODEL"[..], b"gguf"] {
        let dir = TempDir::new("model-bad");
        let path = dir.join("models/m.gguf");
        fs::write(&path, old).unwrap();
        let store = dir.store();
        assert!(store.local_model("m.gguf", &published(MODEL)).is_none());

        let offline = FakeSystem::default();
        assert!(store.obtain_model("m.gguf", "Qwen", &published(MODEL), &["a", "b"], &offline).is_err());
        assert_eq!(fs::read(&path).unwrap(), old, "没下成时原来的文件不动");

        let system = FakeSystem::default().serve("a", b"GGUF model").serve("b", MODEL);
        store.obtain_model("m.gguf", "Qwen", &published(MODEL), &["a", "b"], &system).unwrap();
        assert_eq!(system.done(), ["a", "b"], "第一个地址给错文件，换第二个");
        assert_eq!(fs::read(&path).unwrap(), MODEL);

        store.obtain_model("m.gguf", "Qwen", &published(MODEL), &["a", "b"], &system).unwrap();
        assert!(system.done().is_empty(), "已经下好的不再下载");
    }
}

// ---------------------------------------------------------------------------------------------
// 写在代码里的地址和数值
// ---------------------------------------------------------------------------------------------

#[test]
fn every_address_carries_the_matching_file() {
    for source in ENGINE_SOURCES {
        let expected = match (source.url.contains("-vulkan-"), source.url.contains("-cpu-")) {
            (true, false) => ENGINE_VULKAN_ZIP,
            (false, true) => ENGINE_CPU_ZIP,
            _ => panic!("认不出是哪个版本：{}", source.url),
        };
        assert_eq!(source.file, expected, "{}", source.url);
    }
    for tier in BuiltinModelTier::ALL {
        for url in tier.download_urls() {
            assert!(url.ends_with(&format!("/{}", tier.filename())), "{url}");
        }
        let megabytes = tier.published().bytes as f64 / 1e6;
        let text = match tier.size_text().split_once(' ').unwrap() {
            (n, "MB") => n.parse::<f64>().unwrap(),
            (n, "GB") => n.parse::<f64>().unwrap() * 1000.0,
            other => panic!("{other:?}"),
        };
        assert!((text - megabytes).abs() < 5.0, "界面写 {}，实际 {megabytes:.0} MB", tier.size_text());
    }
}

#[test]
fn the_engine_list_names_each_file_once() {
    let names: BTreeSet<_> = ENGINE_FILES.iter().map(|f| f.name).collect();
    assert_eq!(names.len(), ENGINE_FILES.len());
    assert!(names.contains(ENGINE_EXE));
    let optional: Vec<_> = ENGINE_FILES.iter().filter(|f| f.optional).map(|f| f.name).collect();
    assert_eq!(optional, ["ggml-vulkan.dll"]);
}

// ---------------------------------------------------------------------------------------------
// 真的 curl
// ---------------------------------------------------------------------------------------------

/// 本机上的小服务器：`respond` 拿到路径，返回整个响应
fn serve(respond: impl Fn(&str) -> Vec<u8> + Send + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                request.push(byte[0]);
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split(' ').nth(1).unwrap_or("/");
            let _ = stream.write_all(&respond(path));
        }
    });
    port
}

fn curl_is_usable() -> bool {
    // 设了代理时，发给本机的请求也会被 curl 送去代理
    let proxied = ["http_proxy", "all_proxy", "ALL_PROXY"].iter().any(|name| std::env::var_os(name).is_some());
    let found = Command::new(CURL).arg("--version").stdout(Stdio::null()).status().is_ok_and(|s| s.success());
    found && !proxied
}

#[test]
fn curl_results_are_told_apart() {
    if !curl_is_usable() {
        eprintln!("跳过：没有 curl，或者设了代理");
        return;
    }
    const BODY: &[u8] = &[7; 5000];
    let port = serve(|path| {
        let (status, length, body) = match path {
            "/good" => ("200 OK", Some(BODY.len()), BODY.to_vec()),
            "/empty" => ("200 OK", Some(0), Vec::new()),
            "/missing" => ("404 Not Found", Some(9), b"not found".to_vec()),
            "/longer" => ("200 OK", Some(BODY.len() + 1), [BODY, b"!"].concat()),
            // 不报长度，内容远大于应有的大小
            "/endless" => ("200 OK", None, vec![8; 3_000_000]),
            // 报了长度，传到一半断开
            "/cut" => ("200 OK", Some(BODY.len()), BODY[..1000].to_vec()),
            other => panic!("{other}"),
        };
        let length = length.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
        [format!("HTTP/1.1 {status}\r\n{length}Connection: close\r\n\r\n").as_bytes(), &body].concat()
    });
    let closed_port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();

    let dir = TempDir::new("curl");
    let said = RefCell::new(Vec::new());
    let on_progress = |text: &str| said.borrow_mut().push(text.to_string());
    let system = WindowsSystem { on_progress: &on_progress };
    let fetch_from = |port: u16, path: &str| {
        let url: &'static str = format!("http://127.0.0.1:{port}{path}").leak();
        let dest = dir.join("file.zip");
        let _ = fs::remove_file(&dest);
        let source = DownloadSource { url, file: published(BODY) };
        let result = download(&[source], &dest, "推理引擎", &system);
        assert_eq!(result.is_ok(), dest.exists(), "{path}");
        assert!(!dir.join("file.part").exists(), "{path}");
        result
    };

    assert_eq!(fetch_from(port, "/good"), Ok(()));
    let said = said.take();
    assert_eq!(said.last().map(String::as_str), Some("正在校验推理引擎…"), "{said:?}");

    let rejected = Err(DownloadError::Rejected { others_unreachable: false });
    for path in ["/empty", "/longer", "/endless"] {
        assert_eq!(fetch_from(port, path), rejected, "{path}");
    }
    for path in ["/missing", "/cut"] {
        assert_eq!(fetch_from(port, path), Err(DownloadError::Unreachable), "{path}");
    }
    assert_eq!(fetch_from(closed_port, "/good"), Err(DownloadError::Unreachable));
}

/// 用官方压缩包把整条路走一遍：真的 curl 下载、真的 tar 解压、写在代码里的真实数值。
/// 需要先把两个压缩包放在同一个目录里，再设 `IME_TEST_ENGINE_ZIPS=<目录>`；不设就跳过。
#[test]
fn official_archives_pass_every_check() {
    let Some(zips) = std::env::var_os("IME_TEST_ENGINE_ZIPS").map(PathBuf::from) else {
        eprintln!("跳过：没有设置 IME_TEST_ENGINE_ZIPS");
        return;
    };
    let port = serve(move |path| {
        let mut body = fs::read(zips.join(path.rsplit('/').next().unwrap())).unwrap();
        if path.starts_with("/bad/") {
            // 大小相同，只改了一个字节
            let middle = body.len() / 2;
            body[middle] ^= 1;
        }
        let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        [header.as_bytes(), &body].concat()
    });
    let system = WindowsSystem { on_progress: &|text| eprintln!("  {text}") };

    for (kind, file) in [("vulkan", ENGINE_VULKAN_ZIP), ("cpu", ENGINE_CPU_ZIP)] {
        let source = |prefix: &str| DownloadSource {
            url: format!("http://127.0.0.1:{port}{prefix}/llama-b11803-bin-win-{kind}-x64.zip").leak(),
            file,
        };
        let dir = TempDir::new(&format!("official-{kind}"));
        let result = dir.store().obtain_engine(&[source("/bad"), source("")], ENGINE_FILES, &system);
        let engine = result.unwrap_or_else(|error| panic!("{kind}：{error}"));
        assert_eq!(engine.dir().join("ggml-vulkan.dll").exists(), kind == "vulkan");
        for f in ENGINE_FILES.iter().filter(|f| !f.optional || kind == "vulkan") {
            let path = engine.dir().join(f.name);
            let actual = (path.metadata().unwrap().len(), sha256::to_hex(&sha256::of_file(&path).unwrap()));
            assert_eq!(actual, (f.file.bytes, sha256::to_hex(&f.file.sha256)), "{}", f.name);
        }

        // 同样的文件放成旧版本的样子（平铺在根目录），应当原样接手
        let old = TempDir::new(&format!("official-old-{kind}"));
        for name in names_in(engine.dir()) {
            fs::copy(engine.dir().join(&name), old.join(&name)).unwrap();
        }
        let start = std::time::Instant::now();
        assert!(old.store().local_engine(ENGINE_FILES).is_some(), "{kind}：旧版本装的官方文件应当通过");
        eprintln!("  {kind}：接手旧文件用时 {:.2?}", start.elapsed());
    }
}
