//! `ime-core`: 全自研「中英统一晶格图」与混合解码核心引擎

pub mod corrector;
pub mod decoder;
pub mod lattice;
pub mod pinyin;
pub mod shuangpin;
pub mod supplement;
pub mod t9;
pub mod trigram_decoder;
pub mod user_dict;
pub mod voice;

pub use decoder::{
    is_classifier_phrase, is_countable_single_noun, is_ungrammatical_after_classifier, AppScene,
    BilingualDecoder, Candidate, DecoderConfig, SegmentSpan, UserPicks,
};
use decoder::PinnedWords;
pub use lattice::{BilingualLattice, EdgeKind, LatticeEdge};
pub use pinyin::{FuzzyPinyinConfig, PhonotacticDetector};
pub use shuangpin::{ShuangpinScheme, TypedPinyin};
pub use t9::T9SyllableOption;
pub use trigram_decoder::TRIGRAM_POOL_MAX_GAP;
pub use user_dict::{FileStamp, UserDict};

use ime_lexicon::{CompiledLexicon, TrigramLm};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use user_dict::storage::{self, Stored};

/// 候选是模糊音 / 错键纠错猜出来的，不是用户原样敲出来的
pub fn is_fuzzy_or_misread(c: &Candidate) -> bool {
    c.tag.starts_with("[纠错") || c.tag.starts_with("[错音")
}

/// 交给个人词库写盘线程的消息
enum PersistMessage {
    /// 一份待写的词库快照。积压多份时只写最新的一份
    Save(UserDict),
    /// 在它之前排队的快照都处理完之后回一声
    Sync(mpsc::Sender<()>),
}

/// 个人词库的持久化状态（见 [`ImeCoreEngine::enable_persistence`]）
struct UserDictPersistence {
    path: PathBuf,
    tx: mpsc::Sender<PersistMessage>,
    /// 本引擎上次读入或写出的那份词库文件的修改时间与长度（`None` = 当时文件不存在）。
    /// 写盘线程每写成功一次就更新；与文件现状不一致说明别的进程改过它
    stamp: Arc<Mutex<Option<FileStamp>>>,
    /// 已投递给写盘线程但尚未落盘完成的 `Save` 消息数（为 0 时 `wait_for_writer` 无需唤醒后台线程）
    pending_writes: Arc<AtomicUsize>,
    /// 内存里的词库有还没交给写盘线程的改动
    dirty: bool,
    /// 文件里有还没拿到、也没另存的内容（现在读不了，或者坏了又没能另存）：在读到它之前绝不能写，
    /// 否则那里面的学习记录就永远没了
    hold: bool,
}

impl UserDictPersistence {
    /// 等写盘线程处理完已经排队的快照（最多等 `timeout`）。没有在途写盘或线程已经退出时立刻返回
    fn wait_for_writer(&self, timeout: Duration) {
        if self.pending_writes.load(Ordering::Acquire) == 0 {
            return;
        }
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(PersistMessage::Sync(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    fn known_stamp(&self) -> Option<FileStamp> {
        *self.stamp.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_known_stamp(&self, stamp: Option<FileStamp>) {
        *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
    }
}

/// 在标准错误上报告个人词库文件的问题。不用 `eprintln!`：标准错误不可写时它会 panic，写盘线程就没了
fn report_user_dict_problem(path: &std::path::Path, problem: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "[ime-core] 个人词库{problem}（{}）", path.display());
}

/// 写盘线程的主循环：合并积压的快照只写最新的一份；失败只报告一次，直到下一次写成功
fn run_user_dict_writer(
    path: PathBuf,
    rx: mpsc::Receiver<PersistMessage>,
    stamp: Arc<Mutex<Option<FileStamp>>>,
    pending_writes: Arc<AtomicUsize>,
) {
    // 以前写到一半被杀掉的进程留下的临时文件（留 10 分钟余量，不碰别的进程正在写的）
    user_dict::remove_stale_tmp_files(&path, Duration::from_secs(600));
    let mut failure_reported = false;
    let mut spare_failure_reported = false;
    while let Ok(first) = rx.recv() {
        let mut latest: Option<UserDict> = None;
        let mut drained_saves = 0usize;
        let mut waiters: Vec<mpsc::Sender<()>> = Vec::new();
        let mut next = Some(first);
        while let Some(message) = next {
            match message {
                PersistMessage::Save(snapshot) => {
                    drained_saves += 1;
                    latest = Some(snapshot);
                }
                PersistMessage::Sync(ack) => waiters.push(ack),
            }
            next = rx.try_recv().ok();
        }
        if let Some(snapshot) = latest {
            let known = *stamp.lock().unwrap_or_else(|e| e.into_inner());
            // 备份没做成不影响这次写入，下次写之前还会再试
            match storage::keep_spare(&path, known) {
                Ok(()) => spare_failure_reported = false,
                Err(_) if spare_failure_reported => {}
                Err(error) => {
                    spare_failure_reported = true;
                    report_user_dict_problem(&path, format_args!("备份失败：{error}"));
                }
            }
            let written = snapshot
                .to_json_bytes()
                .and_then(|json| user_dict::write_file_atomically(&path, &json));
            match written {
                Ok(written) => {
                    *stamp.lock().unwrap_or_else(|e| e.into_inner()) = Some(written);
                    failure_reported = false;
                }
                Err(error) => {
                    if !failure_reported {
                        failure_reported = true;
                        report_user_dict_problem(
                            &path,
                            format_args!("写入失败：{error}。之后每次上屏仍会重试，写成功之前不再重复报告"),
                        );
                    }
                }
            }
        }
        if drained_saves > 0 {
            pending_writes.fetch_sub(drained_saves, Ordering::Release);
        }
        for ack in waiters {
            let _ = ack.send(());
        }
    }
}

/// 单次解码的完整诊断与结果输出
#[derive(Debug, Clone)]
pub struct DecodeOutput {
    pub input: String,
    pub candidates: Vec<Candidate>,
    pub lattice_edge_count: usize,
    pub elapsed: Duration,
}

/// 核心拼音输入法引擎（集成三源融合词库、中英统一晶格图、Beam Search 与时间衰减个人词库）
pub struct ImeCoreEngine {
    pub lexicon: CompiledLexicon,
    /// 可选的零拷贝 `mmap` 中文三元语言模型（`AIMELM01`，旁置于词库同目录 `trigram_lm.bin` 时自动挂载）
    pub trigram_lm: Option<TrigramLm>,
    pub user_dict: UserDict,
    pub fuzzy_config: FuzzyPinyinConfig,
    pub decoder_config: DecoderConfig,
    /// 个人词库的持久化状态（`None` 表示不持久化，单元测试与体验台默认如此）
    persistence: Option<UserDictPersistence>,
    /// 最近一次输入串对应的晶格图缓存（避免 `decode_with_pins` 与 `query_segment_alternatives` 及左右移动光标时重复构图）
    lattice_cache: std::sync::Mutex<Option<(u32, Arc<BilingualLattice>)>>,
    /// 最近一次九宫格（T9）输入串对应的晶格图缓存（键包含个人词库版本号、条目数、锁定音节与触摸落点提示，Arc 零深拷贝复用）
    #[allow(clippy::type_complexity)]
    t9_lattice_cache: std::sync::Mutex<
        Option<(
            String,
            u32,
            u64,
            usize,
            Vec<(usize, usize, String)>,
            Vec<(usize, u8, u32)>,
            Arc<BilingualLattice>,
        )>,
    >,
}

impl ImeCoreEngine {
    /// 创建引擎（个人词库仅存在于内存中，不读写磁盘）
    pub fn new(lexicon: CompiledLexicon) -> Self {
        Self {
            lexicon,
            trigram_lm: None,
            user_dict: UserDict::new(),
            fuzzy_config: FuzzyPinyinConfig::default(),
            decoder_config: DecoderConfig::default(),
            persistence: None,
            lattice_cache: std::sync::Mutex::new(None),
            t9_lattice_cache: std::sync::Mutex::new(None),
        }
    }

    /// 挂载或卸载零拷贝中文三元语言模型（`AIMELM01`）
    pub fn set_trigram_lm(&mut self, lm: Option<TrigramLm>) {
        self.trigram_lm = lm;
    }

    /// 读取当前挂载的零拷贝中文三元语言模型
    pub fn trigram_lm(&self) -> Option<&TrigramLm> {
        self.trigram_lm.as_ref()
    }

    /// 按词库路径自动探测同目录下的 `trigram_lm.bin`（若存在且校验头合法则零拷贝 `mmap` 加载）
    pub fn load_adjacent_trigram_lm(lexicon_path: &std::path::Path) -> Option<TrigramLm> {
        let candidate = lexicon_path.parent()?.join("trigram_lm.bin");
        if candidate.is_file() {
            TrigramLm::load_mmap(&candidate).ok()
        } else {
            None
        }
    }

    fn config_fingerprint(&self) -> u32 {
        let f = &self.fuzzy_config;
        let mut bits = 0u32;
        if f.z_zh { bits |= 1 << 0; }
        if f.c_ch { bits |= 1 << 1; }
        if f.s_sh { bits |= 1 << 2; }
        if f.n_l { bits |= 1 << 3; }
        if f.f_h { bits |= 1 << 4; }
        if f.in_ing { bits |= 1 << 5; }
        if f.en_eng { bits |= 1 << 6; }
        if f.an_ang { bits |= 1 << 7; }
        if f.typo_correction { bits |= 1 << 8; }
        bits
    }

    fn get_or_build_lattice(&self, input: TypedPinyin<'_>) -> Arc<BilingualLattice> {
        let fp = self.config_fingerprint();
        if let Ok(guard) = self.lattice_cache.lock() {
            if let Some((cached_fp, cached_lattice)) = guard.as_ref() {
                if cached_lattice.typed() == input && *cached_fp == fp {
                    return Arc::clone(cached_lattice);
                }
            }
        }
        let lattice = Arc::new(BilingualLattice::build(input, &self.lexicon, &self.fuzzy_config));
        if let Ok(mut guard) = self.lattice_cache.lock() {
            *guard = Some((fp, Arc::clone(&lattice)));
        }
        lattice
    }

    fn get_or_build_t9_lattice(
        &self,
        input: &str,
        locked_syllables: &HashMap<usize, (usize, String)>,
        touch_hints: &HashMap<usize, (u8, f32)>,
    ) -> Arc<BilingualLattice> {
        let fp = self.config_fingerprint();
        let ud_ver = self.user_dict.version();
        let ud_len = self.user_dict.records.len();
        let mut locks_key: Vec<(usize, usize, String)> = locked_syllables
            .iter()
            .map(|(&s, (e, syl))| (s, *e, syl.clone()))
            .collect();
        locks_key.sort_by_key(|&(s, e, _)| (s, e));
        let mut touches_key: Vec<(usize, u8, u32)> = touch_hints
            .iter()
            .map(|(&pos, &(d, pen))| (pos, d, pen.to_bits()))
            .collect();
        touches_key.sort_by_key(|&(pos, _, _)| pos);
        if let Ok(guard) = self.t9_lattice_cache.lock() {
            if let Some((
                cached_input,
                cached_fp,
                cached_ud_ver,
                cached_ud_len,
                cached_locks,
                cached_touches,
                cached_lattice,
            )) = guard.as_ref()
            {
                if cached_input == input
                    && *cached_fp == fp
                    && *cached_ud_ver == ud_ver
                    && *cached_ud_len == ud_len
                    && *cached_locks == locks_key
                    && *cached_touches == touches_key
                {
                    return Arc::clone(cached_lattice);
                }
            }
        }
        let lattice = Arc::new(BilingualLattice::build_t9_with_touches(
            input,
            &self.lexicon,
            &self.fuzzy_config,
            locked_syllables,
            touch_hints,
            &self.user_dict,
        ));
        if let Ok(mut guard) = self.t9_lattice_cache.lock() {
            *guard = Some((
                input.to_string(),
                fp,
                ud_ver,
                ud_len,
                locks_key,
                touches_key,
                Arc::clone(&lattice),
            ));
        }
        lattice
    }

    /// 有锁定的字时解码用的晶格图：每个锁定段前面的字母都走得到它。
    ///
    /// 图按整串字母建，不知道哪里锁定了。锁定段前面的字母和锁定段开头正好拼成一个音节时（`d` + 锁定的 `ai`），
    /// 那里只有拼进锁定段的边，解码时全部作废，后面就都走不到，连一条候选也没有。
    /// 这几个字母其实只能自己拼，所以换成单独敲它们（`build_part`）得到的边。走得到的段不动，图的缓存也不动
    fn lattice_with_pins(
        mut lattice: Arc<BilingualLattice>,
        pinned_segments: &HashMap<usize, (usize, String)>,
        build_part: impl Fn(usize, usize) -> Option<BilingualLattice>,
    ) -> Arc<BilingualLattice> {
        let n = lattice.input.len();
        let mut pins: Vec<(usize, usize)> = pinned_segments.iter().map(|(&start, &(end, _))| (start, end.min(n))).collect();
        pins.sort_unstable();
        let mut gap_start = 0usize;
        for (start, end) in pins {
            if gap_start < start && start < n && !lattice.reaches(gap_start, start) {
                if let Some(part) = build_part(gap_start, start) {
                    Arc::make_mut(&mut lattice).replace_part(gap_start, part);
                }
            }
            gap_start = gap_start.max(end);
        }
        lattice
    }

    /// 执行九宫格（T9 2–9 数字键）L1 解码（支持句中已选词块锁定与音节筛选栏锁定）
    pub fn decode_t9_with_pins(
        &self,
        input: &str,
        scene: AppScene,
        surrounding_context: &str,
        pinned_segments: &HashMap<usize, (usize, String)>,
        locked_syllables: &HashMap<usize, (usize, String)>,
    ) -> DecodeOutput {
        let empty_anchors = HashMap::new();
        self.decode_t9_with_pins_and_anchors(
            input,
            scene,
            surrounding_context,
            pinned_segments,
            locked_syllables,
            &empty_anchors,
        )
    }

    /// 执行九宫格（T9 2–9 数字键）L1 解码，额外支持前缀音节软锚定偏好（防止改选中间音节时前缀汉字漂移）
    pub fn decode_t9_with_pins_and_anchors(
        &self,
        input: &str,
        scene: AppScene,
        surrounding_context: &str,
        pinned_segments: &HashMap<usize, (usize, String)>,
        locked_syllables: &HashMap<usize, (usize, String)>,
        t9_soft_anchors: &HashMap<usize, (usize, String)>,
    ) -> DecodeOutput {
        let empty_touches = HashMap::new();
        self.decode_t9_with_pins_anchors_and_touches(
            input,
            scene,
            surrounding_context,
            pinned_segments,
            locked_syllables,
            t9_soft_anchors,
            &empty_touches,
        )
    }

    /// 执行九宫格（T9 2–9 数字键）L1 解码，完整支持前缀软锚定与触屏手指落点邻键提示
    #[allow(clippy::too_many_arguments)]
    pub fn decode_t9_with_pins_anchors_and_touches<'a>(
        &self,
        input: &str,
        scene: AppScene,
        surrounding_context: &str,
        picks: impl Into<UserPicks<'a>>,
        locked_syllables: &HashMap<usize, (usize, String)>,
        t9_soft_anchors: &HashMap<usize, (usize, String)>,
        t9_touch_hints: &HashMap<usize, (u8, f32)>,
    ) -> DecodeOutput {
        let start = Instant::now();
        let picks = picks.into();
        let lattice = Self::lattice_with_pins(
            self.get_or_build_t9_lattice(input, locked_syllables, t9_touch_hints),
            &picks.words,
            |start, end| {
                let locks = locked_syllables
                    .iter()
                    .filter(|(&s, (e, _))| start <= s && *e <= end)
                    .map(|(&s, (e, syllable))| (s - start, (e - start, syllable.clone())))
                    .collect();
                let touches = t9_touch_hints
                    .iter()
                    .filter(|(&pos, _)| start <= pos && pos < end)
                    .map(|(&pos, &hint)| (pos - start, hint))
                    .collect();
                Some(BilingualLattice::build_t9_with_touches(
                    &input[start..end],
                    &self.lexicon,
                    &self.fuzzy_config,
                    &locks,
                    &touches,
                    &self.user_dict,
                ))
            },
        );
        let lattice_edge_count: usize = lattice.edges_from.iter().map(|v| v.len()).sum();
        let pinned_words = PinnedWords::new(&lattice, &self.lexicon, &picks);
        let mut candidates = BilingualDecoder::decode_with_pins(
            &lattice,
            &self.lexicon,
            &self.user_dict,
            scene,
            surrounding_context,
            &self.decoder_config,
            &picks.words,
            &pinned_words,
            t9_soft_anchors,
        );
        if t9_soft_anchors.is_empty() {
            self.apply_trigram_postprocess(
                input.into(),
                surrounding_context,
                true,
                locked_syllables,
                &pinned_words,
                &mut candidates,
            );
        }
        Self::note_changes(&pinned_words, input.len(), &mut candidates);
        DecodeOutput {
            input: input.to_string(),
            candidates,
            lattice_edge_count,
            elapsed: start.elapsed(),
        }
    }

    /// 计算九宫格音节筛选栏在 `focus_pos` 处可选的拼音音节列表
    pub fn t9_candidate_syllables(
        &self,
        input: &str,
        focus_pos: usize,
        preferred_syllable: Option<&str>,
        locked_syllables: &HashMap<usize, (usize, String)>,
    ) -> Vec<T9SyllableOption> {
        crate::t9::t9_candidate_syllables(
            input,
            focus_pos,
            preferred_syllable,
            &self.lexicon,
            locked_syllables,
        )
    }

    /// 结合光标前上文、零拷贝三元语言模型真实概率、词库 Bigram 与个人搭配预测空闲态可直接点选的联想词列表
    pub fn predict_next_words(&self, context: &str, limit: usize) -> Vec<String> {
        crate::t9::predict_next_words_with_trigram(
            &self.lexicon,
            self.trigram_lm.as_ref(),
            &self.user_dict,
            context,
            limit,
        )
    }

    /// 判断候选词是否命中了当前上文末尾（1~4 字后缀，含跨「的/地/得/了/着/过」前驱）的个人二元习惯，
    /// 供端侧大模型异步重排下一词时保留用户亲自养成的首位习惯。
    pub fn has_user_next_word_habit(&self, context: &str, word: &str) -> bool {
        if word.is_empty() {
            return false;
        }
        let is_cjk = |c: char| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c);
        if !context.chars().next_back().is_some_and(is_cjk) {
            return false;
        }
        let cjk_tail: Vec<char> = context
            .chars()
            .rev()
            .take_while(|&c| is_cjk(c))
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let check_slice = |slice: &[char]| -> bool {
            let max_w = slice.len().min(4);
            for w_len in 1..=max_w {
                let suffix: String = slice[slice.len() - w_len..].iter().collect();
                if self.user_dict.bigram_boost(&suffix, word) > 0.0 {
                    return true;
                }
            }
            false
        };
        if check_slice(&cjk_tail) {
            return true;
        }
        if cjk_tail.len() >= 2
            && matches!(cjk_tail[cjk_tail.len() - 1], '的' | '地' | '得' | '了' | '着' | '过')
        {
            return check_slice(&cjk_tail[..cjk_tail.len() - 1]);
        }
        false
    }

    /// 启用个人词库持久化：从 `path` 加载已有记忆，并启动后台写盘线程。
    ///
    /// 学习（`commit_candidate*` / `learn_*`）只在内存里改词库并记下「有改动」；调用
    /// [`Self::flush_user_dict`] 时才取一份快照交给写盘线程（`KeySession` 在每次输入结束时调用一次，
    /// 所以一次上屏至多取一份快照；引擎销毁时也会补交一次并等它写完）。写盘线程把积压的快照合并为一次写入。
    /// 键盘钩子线程本身绝不做磁盘 I/O，避免触发 Windows 低级钩子超时被系统摘除。
    /// 写入失败在标准错误上报告一次（之后每次上屏仍会重试，写成功后再失败才会再次报告）。
    ///
    /// 文件现在读不了时先用空词库，不写文件，能读了再接上；内容坏了就另存坏文件，从备份恢复（见 [`user_dict::storage`]）。
    pub fn enable_persistence(&mut self, path: PathBuf) {
        // 换路径时，旧路径上还没交出去的改动先交出去
        self.flush_user_dict();
        let mut hold = false;
        let (dict, stamp, dirty) = match storage::read(&path) {
            Stored::Missing => (UserDict::new(), None, false),
            // 读入时清掉了历史残片：把清理后的结果写回去（经写盘线程，不在调用线程上做 I/O）
            Stored::Read { dict, cleaned, stamp } => (dict, Some(stamp), cleaned),
            Stored::Unreadable(error) => {
                report_user_dict_problem(&path, format_args!("现在读不了，先不写入：{error}"));
                hold = true;
                (UserDict::new(), None, false)
            }
            Stored::Damaged { error, kept } => {
                report_user_dict_problem(&path, format_args!("内容损坏，另存坏文件{}：{error}", if kept.is_ok() { "" } else { "失败" }));
                hold = kept.is_err();
                // 坏文件的修改时间不能记成「本引擎认得的」，否则它会被当成好的拿去做备份
                (storage::read_spare(&path).unwrap_or_else(UserDict::new), None, true)
            }
        };
        self.replace_user_dict(dict);
        let stamp = Arc::new(Mutex::new(stamp));
        let pending_writes = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<PersistMessage>();
        let writer_path = path.clone();
        let writer_stamp = Arc::clone(&stamp);
        let writer_pending = Arc::clone(&pending_writes);
        std::thread::spawn(move || {
            run_user_dict_writer(writer_path, rx, writer_stamp, writer_pending)
        });
        self.persistence = Some(UserDictPersistence {
            path,
            tx,
            stamp,
            pending_writes,
            dirty,
            hold,
        });
        self.flush_user_dict();
    }

    fn replace_user_dict(&mut self, dict: UserDict) {
        self.user_dict = dict;
        if let Ok(mut guard) = self.t9_lattice_cache.lock() {
            *guard = None;
        }
    }

    fn mark_user_dict_dirty(&mut self) {
        if let Some(persistence) = self.persistence.as_mut() {
            persistence.dirty = true;
        }
    }

    /// 把个人词库自上次以来的改动交给写盘线程：取一份快照（克隆整个词库），由写盘线程序列化并写入文件。
    /// 没有改动或没有启用持久化时什么也不做。直接使用本引擎学习接口的调用方在一批学习结束后调用它
    /// （`KeySession` 会在每次输入结束时自动调用）。
    ///
    /// 之前读不了的文件在这里再试一次：能读了就换成文件里的词库，读不了的那段时间学到的丢弃；仍读不了就不写
    pub fn flush_user_dict(&mut self) {
        if self.persistence.as_ref().is_some_and(|p| p.dirty && p.hold) {
            let _ = self.take_in_user_dict_file();
        }
        self.send_user_dict_snapshot();
    }

    fn send_user_dict_snapshot(&mut self) {
        let Some(persistence) = self.persistence.as_mut() else {
            return;
        };
        if !persistence.dirty || persistence.hold {
            return;
        }
        persistence.dirty = false;
        // 快照是整个词库的克隆，序列化留给写盘线程。实测 20,000 条记录的词库克隆一次约 1.8 ms，
        // 在调用线程上直接序列化反而要约 3 ms
        persistence.pending_writes.fetch_add(1, Ordering::AcqRel);
        if persistence
            .tx
            .send(PersistMessage::Save(self.user_dict.clone()))
            .is_err()
        {
            persistence.pending_writes.fetch_sub(1, Ordering::Release);
        }
    }

    /// 词库文件若被别的进程改过（修改时间或长度与本引擎上次读入 / 写出时不同）就重新读入，
    /// 返回是否重新读入了；没有启用持久化时返回 `Ok(false)`。读取失败时返回错误，内存里的词库保持不变，
    /// 并且在能读到文件之前不再写它。内容坏了时另存坏文件，用内存和备份里较新的一份重写：
    /// 换成了备份返回 `Ok(true)`，内存里的较新则保持不变、返回错误。
    ///
    /// 已经交给写盘线程的快照会先写完再比较（否则它稍后会盖掉刚读入的内容）。
    /// 文件被删掉（别的进程清空了个人词库）按「变成了空词库」处理。
    /// 重新读入时，内存里还没交出去的改动（只可能是当前这次输入中途学到的）被丢弃
    pub fn reload_user_dict_if_changed(&mut self) -> std::io::Result<bool> {
        let reloaded = self.take_in_user_dict_file();
        self.send_user_dict_snapshot();
        reloaded
    }

    fn take_in_user_dict_file(&mut self) -> std::io::Result<bool> {
        let Some(persistence) = self.persistence.as_mut() else {
            return Ok(false);
        };
        persistence.wait_for_writer(Duration::from_secs(2));
        if !persistence.hold && FileStamp::probe(&persistence.path)? == persistence.known_stamp() {
            return Ok(false);
        }
        let (dict, stamp, cleaned) = match storage::read(&persistence.path) {
            Stored::Missing => (UserDict::new(), None, false),
            Stored::Read { dict, cleaned, stamp } => (dict, Some(stamp), cleaned),
            Stored::Unreadable(error) => {
                persistence.hold = true;
                return Err(error);
            }
            Stored::Damaged { error, kept } => {
                persistence.hold = kept.is_err();
                persistence.set_known_stamp(None);
                persistence.dirty = true;
                // 全局序号只增不减，大的学得多
                let newer = storage::read_spare(&persistence.path).filter(|spare| spare.next_seq > self.user_dict.next_seq);
                let Some(spare) = newer else {
                    return Err(error);
                };
                self.replace_user_dict(spare);
                return Ok(true);
            }
        };
        persistence.hold = false;
        persistence.dirty = cleaned;
        persistence.set_known_stamp(stamp);
        self.replace_user_dict(dict);
        Ok(true)
    }

    /// 清空个人词库：内存里的、文件里的，连同备份、坏掉的旧文件和临时文件。没有启用持久化时只清内存。
    /// 有文件删不掉时返回错误；词库文件本身还在时，内存里的也保持不变
    pub fn clear_user_dict(&mut self) -> std::io::Result<()> {
        let mut removed = Ok(());
        if let Some(persistence) = self.persistence.as_mut() {
            // 排着队的快照先写完，否则它稍后会把刚删掉的又写回来
            persistence.wait_for_writer(Duration::from_secs(5));
            if persistence.pending_writes.load(Ordering::Acquire) > 0 {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            removed = storage::remove_all(&persistence.path);
            if removed.is_err() && FileStamp::probe(&persistence.path)?.is_some() {
                return removed;
            }
            persistence.set_known_stamp(None);
            persistence.dirty = false;
            persistence.hold = false;
        }
        self.replace_user_dict(UserDict::new());
        removed
    }

    /// 等写盘线程把已经交给它的快照写完（最多等 `timeout`）。测试和工具用；正常使用不需要
    pub fn wait_for_user_dict_writes(&self, timeout: Duration) {
        if let Some(persistence) = &self.persistence {
            persistence.wait_for_writer(timeout);
        }
    }

    /// 执行 L1 毫秒级中英混合解码
    pub fn decode<'a>(
        &self,
        input: impl Into<TypedPinyin<'a>>,
        scene: AppScene,
        surrounding_context: &str,
    ) -> DecodeOutput {
        self.decode_with_pins(input, scene, surrounding_context, UserPicks::default())
    }

    /// 大模型只看汉字，不知道用户看过哪一句、只改了哪里：换掉的字照样扣分
    fn note_changes(pinned_words: &PinnedWords, input_len: usize, candidates: &mut [Candidate]) {
        for c in candidates.iter_mut().filter(|c| c.consumed_len == input_len) {
            c.l1_change_cost = pinned_words.change_cost(0, input_len, &c.syllable_spans);
        }
    }

    /// 执行混合解码，用户在整句里选定的词（`picks`）不变
    pub fn decode_with_pins<'a>(
        &self,
        input: impl Into<TypedPinyin<'a>>,
        scene: AppScene,
        surrounding_context: &str,
        picks: impl Into<UserPicks<'a>>,
    ) -> DecodeOutput {
        let start = Instant::now();
        let input = input.into();
        let picks = picks.into();
        let lattice = Self::lattice_with_pins(self.get_or_build_lattice(input), &picks.words, |start, end| {
            // 双拼的每个音节自成一块，不会和锁定段拼在一起
            (!input.has_units()).then(|| BilingualLattice::build(input[start..end].into(), &self.lexicon, &self.fuzzy_config))
        });
        let lattice_edge_count: usize = lattice.edges_from.iter().map(|v| v.len()).sum();
        let pinned_words = PinnedWords::new(&lattice, &self.lexicon, &picks);
        let mut candidates = BilingualDecoder::decode_with_pins(
            &lattice,
            &self.lexicon,
            &self.user_dict,
            scene,
            surrounding_context,
            &self.decoder_config,
            &picks.words,
            &pinned_words,
            &HashMap::new(),
        );
        self.apply_trigram_postprocess(
            input,
            surrounding_context,
            false,
            &HashMap::new(),
            &pinned_words,
            &mut candidates,
        );
        Self::note_changes(&pinned_words, input.len(), &mut candidates);
        DecodeOutput {
            input: input.to_string(),
            candidates,
            lattice_edge_count,
            elapsed: start.elapsed(),
        }
    }

    /// 只差「他」「她」「它」的整句放在一起定先后。
    ///
    /// 三个字同音，敲的键分不出指谁；词库却给它们不同的代价和搭配证据，只因为碰巧收了「她现在」、没收「它今天」
    /// （没收的切成单字，反而能拿到隔词搭配）。这些说明的是后面的内容，不是指谁。所以同一组里：
    /// - 搭配证据都取最高的，代价都从最低的算起，再加上这三个字单独各有多常用（词库里的单字代价，「他」最低）；
    /// - 谁在最前先看三元模型给整句文字的分，它和怎么切分无关：「她的丈夫」这样明显领先的排前面，
    ///   只差一点点的分不出来，就按哪个字更常用，也就是「他」。三元分在大模型裁决时另算，不折进代价；
    /// - 用户选了别处的词，显示着的那个多半就是对的，换掉它照样多付（[`PinnedWords::change_cost`]）。
    ///
    /// 用户的选择说明了指谁：主动改选过带人称的词，或者自己的搭配里有它，这一组就照旧。
    fn settle_third_person(
        &self,
        input: &str,
        surrounding_context: &str,
        pinned_words: &PinnedWords,
        candidates: &mut [Candidate],
    ) {
        const PERSONS: [char; 3] = ['他', '她', '它'];
        const WHOLE_WORD: &str = "[词库]";
        /// 三元分比「他」高出这么多才算明显领先：log10，0.4 是两倍半的可能。再低，「他走了之后」（差 0.36）就成了「她」；
        /// 「这位是」后面的「她的丈夫」（差 0.38）也就留给大模型或者用户自己改
        const CLEAR_LEAD: f32 = 0.4;
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            if c.consumed_len != input.len()
                || !c.text.contains(PERSONS)
                || c.trigram_score.is_none()
                || is_fuzzy_or_misread(c)
            {
                continue;
            }
            let content = c.text.replace(PERSONS, "他");
            match groups.iter_mut().find(|(known, _)| *known == content) {
                Some((_, slots)) => slots.push(i),
                None => groups.push((content, vec![i])),
            }
        }
        groups.retain(|(_, slots)| slots.len() > 1);
        if groups.is_empty() {
            return;
        }
        let context_tail = decoder::extract_context_tail_words(surrounding_context);
        groups.retain(|(_, slots)| {
            !slots.iter().any(|&i| {
                candidates[i].tag.starts_with("[记忆")
                    || self.user_chose_person(input, &context_tail, &candidates[i])
            })
        });
        if groups.is_empty() {
            return;
        }
        let readings = self.lexicon.syllable_trie().exact_lookup("ta");
        let char_costs = PERSONS.map(|p| {
            let same = readings.iter().map(|id| self.lexicon.entry(id)).filter(|e| e.text().chars().eq([p]));
            same.map(|e| e.cost()).reduce(f32::min).unwrap_or(0.0)
        });
        let rarity = |c: &Candidate| -> f32 {
            let chars: f32 = c.text.chars().filter_map(|ch| PERSONS.iter().position(|&p| p == ch)).map(|k| char_costs[k]).sum();
            chars + pinned_words.change_cost(0, input.len(), &c.syllable_spans)
        };
        for (_, slots) in &groups {
            // 三元模型补进来的，代价是合成的，不能当标准
            let is_supplement = |c: &Candidate| c.tag == "[三元备选]";
            let mut members: Vec<Candidate> = slots.iter().map(|&i| candidates[i].clone()).collect();
            let Some(lowest_cost) =
                members.iter().filter(|c| !is_supplement(c)).map(|c| c.l1_cost).reduce(f32::min)
            else {
                continue;
            };
            let inferred = members.iter().map(|c| c.l1_inferred_colloc_bonus).fold(0.0, f32::max);
            let (colloc, grammar) = members
                .iter()
                .map(|c| (c.l1_colloc_bonus, c.l1_grammar_evidence))
                .fold((0.0, 0.0), |best, c| if c.0 > best.0 { c } else { best });
            let usual = members.iter().min_by(|a, b| rarity(a).total_cmp(&rarity(b))).and_then(|c| c.trigram_score);
            let leading = |c: &Candidate| c.trigram_score.filter(|score| usual.is_some_and(|usual| score - usual >= CLEAR_LEAD));
            members.sort_by(|a, b| match (leading(a), leading(b)) {
                (Some(x), Some(y)) => y.total_cmp(&x),
                (x, y) => y.is_some().cmp(&x.is_some()).then(rarity(a).total_cmp(&rarity(b))),
            });
            let first_rarity = rarity(&members[0]);
            for (mut c, &slot) in members.into_iter().zip(slots) {
                // 「整句」「备选」说的是位置，跟着位置走，候选池的名额才不变；词库整词的标签跟着词走
                if c.tag != WHOLE_WORD {
                    c.tag = match candidates[slot].tag.as_str() {
                        WHOLE_WORD if slot == 0 => "[整句]".to_string(),
                        WHOLE_WORD => "[整句备选]".to_string(),
                        tag => tag.to_string(),
                    };
                }
                c.l1_cost = lowest_cost + (rarity(&c) - first_rarity).max(0.0);
                // 展示顺序按它排，也跟着位置走
                c.final_score = candidates[slot].final_score;
                c.l1_colloc_bonus = colloc;
                c.l1_inferred_colloc_bonus = inferred;
                c.l1_grammar_evidence = grammar;
                candidates[slot] = c;
            }
        }
    }

    /// 这一句的「他」「她」「它」是不是用户自己定的：主动改选过带人称的词，或者带人称的词和旁边的词（包括光标前的）在自己的搭配里。
    /// 单字不算：单敲 ta 时选了哪个，和句子里指谁无关
    fn user_chose_person(&self, input: &str, context_tail: &[String], c: &Candidate) -> bool {
        let has_person = |sp: &SegmentSpan| sp.text.contains(['他', '她', '它']);
        c.segment_spans.iter().any(|sp| {
            let raw = input.get(sp.start..sp.end).unwrap_or("");
            has_person(sp)
                && sp.text.chars().count() >= 2
                && (self.user_dict.explicit_choice_count(raw, &sp.text) > 0
                    || self.user_dict.explicit_choice_count(&sp.code_key, &sp.text) > 0)
        }) || c.segment_spans.windows(2).any(|pair| {
            (has_person(&pair[0]) || has_person(&pair[1]))
                && self.user_dict.bigram_boost(&pair[0].text, &pair[1].text) > 0.0
        }) || c.segment_spans.first().filter(|sp| has_person(sp)).is_some_and(|sp| {
            context_tail.iter().any(|prev| self.user_dict.bigram_boost(prev, &sp.text) > 0.0)
        })
    }

    /// 句子里有没有用户以前主动改选过的词，这次选定的不算（每条候选里都有）。小写英文词也不算：它们的记忆在句子里本来就不加分
    /// （见 [`decoder::edge_user_boost`]），规则选中它不是因为用户选过
    fn uses_explicit_user_choice(&self, input: &str, c: &Candidate, pinned_words: &PinnedWords) -> bool {
        c.segment_spans.iter().filter(|sp| !pinned_words.covers(sp)).any(|sp| {
            let raw = input.get(sp.start..sp.end).unwrap_or("");
            (raw.len() == input.len() || !decoder::is_lowercase_english(&sp.text))
                && (self.user_dict.explicit_choice_count(raw, &sp.text) > 0
                    || self.user_dict.explicit_choice_count(&sp.code_key, &sp.text) > 0)
        })
    }

    /// 候选里有没有三元模型看不到的词：它只沿主词库检索，补充词（「公户」「接娃」）和个人词库里自造的词都不在其中。
    /// 用户这次选定的不算，每条候选里都有。单字都在主词库里，不用查
    fn uses_word_unknown_to_trigram(&self, c: &Candidate, pinned_words: &PinnedWords) -> bool {
        c.segment_spans.iter().filter(|sp| !pinned_words.covers(sp)).any(|sp| {
            !sp.text.is_ascii()
                && sp.text.chars().count() >= 2
                && self
                    .lexicon
                    .syllable_trie()
                    .exact_lookup(&sp.code_key)
                    .iter()
                    .all(|id| self.lexicon.entry(id).text() != sp.text)
        })
    }

    /// 规则候选的三元分：在终态名单里的取精确值，不在的见 `unlisted_score`。
    /// 用了三元模型看不到的词时，低分只说明它不认得这个词，不说明句子不通：没有分数（`None`）
    fn trigram_score_of(
        &self,
        tri: &crate::trigram_decoder::TrigramDecodeResult,
        c: &Candidate,
        pinned_words: &PinnedWords,
    ) -> Option<f32> {
        let listed = tri.score_by_text.get(&c.text).copied();
        let is_competitive = listed.is_some_and(|score| tri.is_competitive(score));
        if !is_competitive && self.uses_word_unknown_to_trigram(c, pinned_words) {
            return None;
        }
        Some(listed.unwrap_or(tri.unlisted_score))
    }

    /// 接入零拷贝三元语言模型：
    /// 1. 为全部完整覆盖输入的精确中文候选标注 `trigram_score`（见 [`Self::trigram_score_of`]）；
    /// 2. 首帧保留规则首选为默认，仅在三元首选领先规则首选 `>= 2.0`（且规则首选非用户主动教会词）时才替换首帧首选；
    /// 3. 把规则没想到、三元分又离第一名不远的整句以 `[三元备选]` 补充进候选列表，供端侧大模型打分与前五可见备选使用；
    /// 4. 只差「他」「她」「它」的整句重新定先后（见 [`Self::settle_third_person`]）。
    ///
    /// 首选是纠错结果时也照做（只要另有完整的精确候选），但不改首帧首选：用户多半没打错，大模型要有精确的整句可选。
    fn apply_trigram_postprocess(
        &self,
        input: TypedPinyin<'_>,
        surrounding_context: &str,
        is_t9: bool,
        locked_syllables: &HashMap<usize, (usize, String)>,
        pinned_words: &PinnedWords,
        candidates: &mut Vec<Candidate>,
    ) {
        let Some(lm) = self.trigram_lm.as_ref() else {
            return;
        };
        if input.len() < 2 || candidates.is_empty() {
            return;
        }
        if is_t9 {
            if !crate::t9::is_t9_input(&input) {
                return;
            }
        } else if !input.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'') {
            return;
        }

        let top_is_fuzzy_or_misread = is_fuzzy_or_misread(&candidates[0]);
        let has_exact_full_chinese = candidates.iter().any(|c| {
            c.consumed_len == input.len()
                && !c.text.is_empty()
                && !c.text.is_ascii()
                && !is_fuzzy_or_misread(c)
                && c.tag != "[中英混输]"
                && c.tag != "[英文]"
                && c.tag != "[简拼]"
        });
        let top_eligible = {
            let top = &candidates[0];
            top.consumed_len == input.len()
                && !top.text.is_empty()
                && !top.text.is_ascii()
                && !top.tag.starts_with("[记忆")
                && top.tag != "[中英混输]"
                && top.tag != "[英文]"
                && top.tag != "[简拼]"
                && (!top_is_fuzzy_or_misread || has_exact_full_chinese)
        };
        if !top_eligible {
            return;
        }

        let tri = crate::trigram_decoder::decode_trigram(
            lm,
            &self.lexicon,
            input,
            surrounding_context,
            is_t9,
            locked_syllables,
            pinned_words,
            crate::trigram_decoder::TRIGRAM_TOP_PATHS,
        );
        if tri.candidates.is_empty() {
            return;
        }

        let input_len = input.len();
        for c in candidates.iter_mut() {
            if c.consumed_len == input_len
                && !c.text.is_empty()
                && !c.text.is_ascii()
                && !is_fuzzy_or_misread(c)
            {
                c.trigram_score = self.trigram_score_of(&tri, c, pinned_words);
            }
        }

        // 检查规则首选是否依赖用户主动改选过的个人词条（整词或句内分块），保护用户个人学习不被三元首帧直接覆盖
        let rule0_has_explicit_user_choice = {
            let r0 = &candidates[0];
            let clean_input: String = input.bytes().filter(|&b| b != b'\'').map(|b| b as char).collect();
            let whole_exp = self.user_dict.explicit_choice_count(&clean_input, &r0.text) > 0
                || self.user_dict.explicit_choice_count(&input, &r0.text) > 0;
            whole_exp || self.uses_explicit_user_choice(&input, r0, pinned_words)
        };

        // 规则首选用了三元模型看不到的词时，首帧不应盲目覆盖
        let rule0_uses_supplement_word = self.uses_word_unknown_to_trigram(&candidates[0], pinned_words);

        let rule0_l1_cost = candidates[0].l1_cost;
        let tri_top = &tri.candidates[0];
        let tri_rule0 = candidates[0].trigram_score.unwrap_or(tri.unlisted_score);

        // 若规则首选相对三元首选拥有明确的 L1 直接搭配 / 离合词 / 上下文桥接证据优势，按证据优势成比例抬高首帧替换门槛；
        // 无证据优势时门槛保持精确 2.0（完整保留未见句首帧收益，同时不误伤离合词、把字句与上下文话题桥接）。
        let r0_ev = (candidates[0].l1_colloc_bonus.max(0.0)
            + candidates[0].l1_inferred_colloc_bonus.max(0.0))
        .min(6.0);
        let tri_in_l1_pos = candidates.iter().position(|c| {
            c.consumed_len == input_len && c.text == tri_top.text && !c.tag.starts_with("[纠错")
        });
        let ev_advantage = if let Some(pos) = tri_in_l1_pos {
            let t_ev = (candidates[pos].l1_colloc_bonus.max(0.0)
                + candidates[pos].l1_inferred_colloc_bonus.max(0.0))
            .min(6.0);
            let diff = (r0_ev - t_ev).max(0.0);
            // 若短语（≤ 5 字）本身已获强 L1 实证搭配（如离合词「发了货了」vs「发了火了」），给予温和防抖余量
            if diff < 1.0 && candidates[0].text.chars().count() <= 5 && r0_ev >= 2.0 {
                r0_ev * 0.65
            } else {
                diff
            }
        } else if candidates[0].text.chars().count() <= 6 && r0_ev >= 1.5 {
            r0_ev
        } else {
            0.0
        };
        let effective_margin =
            crate::trigram_decoder::TRIGRAM_FIRST_FRAME_MARGIN + ev_advantage * 1.5;

        // 首帧补救：规则首选仍是默认，仅当三元首选领先 >= effective_margin 且无用户主动记忆/补充词/模糊首选阻断时才替换
        if !top_is_fuzzy_or_misread
            && !rule0_has_explicit_user_choice
            && !rule0_uses_supplement_word
            && tri_top.text != candidates[0].text
            && (tri_top.score - tri_rule0) >= effective_margin
        {
            let promoted = if let Some(pos) = tri_in_l1_pos {
                let mut c = candidates.remove(pos);
                if c.tag == "[整句备选]" {
                    c.tag = "[整句]".to_string();
                }
                c.l1_cost = rule0_l1_cost;
                c.final_score = 100.0 - rule0_l1_cost;
                c.trigram_score = Some(tri_top.score);
                c
            } else {
                tri_top.into_candidate(&self.lexicon, input, rule0_l1_cost, "[整句]")
            };
            candidates.insert(0, promoted);
        }

        // 候选池补充：以 `[三元备选]` 标记。`l1_cost` 是合成的，只用来在候选栏里排在规则候选之后，大模型裁决不看它
        let already_listed =
            |text: &str| candidates.iter().any(|c| c.consumed_len == input_len && c.text == text);
        let supplements: Vec<Candidate> = tri
            .supplements(already_listed)
            .map(|tp| {
                let gap = (tri_top.score - tp.score).max(0.05);
                tp.into_candidate(&self.lexicon, input, rule0_l1_cost + 2.5 + gap * 1.5, "[三元备选]")
            })
            .collect();
        candidates.extend(supplements);
        self.settle_third_person(&input, surrounding_context, pinned_words, candidates);
    }

    /// 查询长句中指定起始字节位置 `start_pos` 的所有可选替换词（支持用户点击任意分词块局部改词/改英文）
    pub fn query_segment_alternatives<'a>(
        &self,
        input: impl Into<TypedPinyin<'a>>,
        start_pos: usize,
        preferred_end: usize,
    ) -> Vec<Candidate> {
        self.query_segment_alternatives_with_prev(input, start_pos, preferred_end, None)
    }

    /// 查询长句中指定起始字节位置 `start_pos` 的所有可选替换词，并结合前序已锁定/已解码词 `prev_word` 进行二元语法与构词搭配消歧
    pub fn query_segment_alternatives_with_prev<'a>(
        &self,
        input: impl Into<TypedPinyin<'a>>,
        start_pos: usize,
        preferred_end: usize,
        prev_word: Option<&str>,
    ) -> Vec<Candidate> {
        self.query_segment_alternatives_with_context(input, start_pos, preferred_end, prev_word, None)
    }

    /// 查询长句中指定起始字节位置 `start_pos` 的所有可选替换词，支持跨状语前驱词 `earlier_word`（如 `胃部 + 偶尔 + |bu'shi`）
    pub fn query_segment_alternatives_with_context<'a>(
        &self,
        input: impl Into<TypedPinyin<'a>>,
        start_pos: usize,
        preferred_end: usize,
        prev_word: Option<&str>,
        earlier_word: Option<(&str, Option<&str>)>,
    ) -> Vec<Candidate> {
        let input = input.into();
        if start_pos >= input.len() {
            return Vec::new();
        }
        let lattice = self.get_or_build_lattice(input);
        self.query_segment_alternatives_in_lattice(
            &lattice,
            input,
            start_pos,
            preferred_end,
            prev_word,
            earlier_word,
            None,
            None,
        )
    }

    /// 九宫格（T9）模式下查询指定音节起始位置 `start_pos` 的可选替换词与同音单字
    pub fn query_t9_segment_alternatives_with_context(
        &self,
        input: &str,
        start_pos: usize,
        preferred_end: usize,
        prev_word: Option<&str>,
        earlier_word: Option<(&str, Option<&str>)>,
        locked_syllables: &HashMap<usize, (usize, String)>,
    ) -> Vec<Candidate> {
        self.query_t9_segment_alternatives_with_context_and_hint(
            input,
            start_pos,
            preferred_end,
            prev_word,
            earlier_word,
            locked_syllables,
            None,
        )
    }

    /// 九宫格（T9）模式下带当前音节显示字与拼音提示的局部选字查询（优先列出与选中跨度等宽的原字与可替换单字，禁止吐出原始数字）
    #[allow(clippy::too_many_arguments)]
    pub fn query_t9_segment_alternatives_with_context_and_hint(
        &self,
        input: &str,
        start_pos: usize,
        preferred_end: usize,
        prev_word: Option<&str>,
        earlier_word: Option<(&str, Option<&str>)>,
        locked_syllables: &HashMap<usize, (usize, String)>,
        preferred_span_hint: Option<(&str, &str)>,
    ) -> Vec<Candidate> {
        if start_pos >= input.len() {
            return Vec::new();
        }
        let empty_touches = HashMap::new();
        let lattice = self.get_or_build_t9_lattice(input, locked_syllables, &empty_touches);
        self.query_segment_alternatives_in_lattice(
            &lattice,
            input.into(),
            start_pos,
            preferred_end,
            prev_word,
            earlier_word,
            Some(locked_syllables),
            preferred_span_hint,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn query_segment_alternatives_in_lattice(
        &self,
        lattice: &BilingualLattice,
        input: TypedPinyin<'_>,
        start_pos: usize,
        preferred_end: usize,
        prev_word: Option<&str>,
        earlier_word: Option<(&str, Option<&str>)>,
        t9_locked_syllables: Option<&HashMap<usize, (usize, String)>>,
        preferred_span_hint: Option<(&str, &str)>,
    ) -> Vec<Candidate> {
        let is_t9 = t9_locked_syllables.is_some();
        let mut edges = lattice.edges_from.get(start_pos).cloned().unwrap_or_default();
        if is_t9 {
            // 九宫格局部改字绝不把内部兜底数字当候选展示
            edges.retain(|e| {
                !(e.kind == EdgeKind::EnglishRaw
                    && !e.text.is_empty()
                    && e.text.bytes().all(crate::t9::is_t9_digit))
            });
        }
        // 补齐当前音节在词库中的全部同音单字（或简拼首字母对应的全部单字）
        let end_clamped = preferred_end.min(input.len()).max(start_pos + 1);
        let raw_slice = &input[start_pos..end_clamped];
        let is_t9_single_key_tap = is_t9
            && end_clamped == start_pos + 1
            && raw_slice.len() == 1
            && crate::t9::is_t9_digit(raw_slice.as_bytes()[0]);
        if let Some(locks) = t9_locked_syllables {
            let locked_at_start = locks.get(&start_pos);
            let candidate_syls: Vec<String> = if let Some(&(le, ref ls)) = locked_at_start {
                if le == end_clamped {
                    vec![crate::pinyin::canonical_syllable(ls).to_string()]
                } else {
                    Vec::new()
                }
            } else {
                crate::t9::exact_syllables_for_digits(raw_slice)
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            };
            for syl in &candidate_syls {
                for id in self.lexicon.syllable_trie().exact_lookup(syl) {
                    let entry = self.lexicon.entry(id);
                    let entry_text = entry.text();
                    if entry.syllable_count() == 1
                        && !edges.iter().any(|e| e.end == end_clamped && e.text == entry_text)
                    {
                        edges.push(LatticeEdge {
                            start: start_pos,
                            end: end_clamped,
                            text: entry_text.to_string(),
                            code_key: entry.syllable_key().to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost(),
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }
            // 九宫格点选简拼中的单个数字键（如 `256 -> 不可能` 中点 `k`、`976 -> 为什么` 中点 `s`）：
            // 从 `abbrev_trie` 补齐该数字键全部合法声母对应的等宽单字，并保底保留当前已显示的原字
            if is_t9_single_key_tap {
                let digit = raw_slice.as_bytes()[0];
                let locked_initial = locked_at_start.and_then(|(le, ls)| {
                    let c = crate::pinyin::canonical_syllable(ls);
                    (*le == end_clamped && crate::t9::is_t9_initial_prefix_lock(c)).then_some(c)
                });
                let pref_initial = preferred_span_hint
                    .map(|(_, code)| code.trim_matches('\'').to_ascii_lowercase())
                    .filter(|s| s.len() == 1);
                let mut letters: Vec<u8> = crate::t9::t9_letters_for_digit(digit)
                    .iter()
                    .copied()
                    .filter(|&b| !matches!(b, b'i' | b'u' | b'v'))
                    .filter(|&b| {
                        locked_initial.is_none_or(|li| li.as_bytes().first() == Some(&b))
                    })
                    .collect();
                if let Some(ref pi) = pref_initial {
                    if let Some(pb) = pi.as_bytes().first().copied() {
                        if let Some(idx) = letters.iter().position(|&b| b == pb) {
                            let ch = letters.remove(idx);
                            letters.insert(0, ch);
                        }
                    }
                }
                for b in letters {
                    let letter_str = (b as char).to_string();
                    for id in self.lexicon.abbrev_trie().exact_lookup(&letter_str).into_iter().take(60) {
                        let entry = self.lexicon.entry(id);
                        let entry_text = entry.text();
                        if entry.syllable_count() == 1
                            && !edges.iter().any(|e| e.end == end_clamped && e.text == entry_text)
                        {
                            edges.push(LatticeEdge {
                                start: start_pos,
                                end: end_clamped,
                                text: entry_text.to_string(),
                                code_key: letter_str.clone(),
                                kind: EdgeKind::ChineseChar,
                                base_cost: entry.cost(),
                                domain: entry.domain(),
                                syllable_count: 1,
                                is_fuzzy: false,
                                pronunciation_hint: None,
                            });
                        }
                    }
                }
                if let Some((cur_text, cur_code)) = preferred_span_hint {
                    if !cur_text.is_empty()
                        && !cur_text.is_ascii()
                        && cur_text.chars().count() == 1
                        && !edges.iter().any(|e| e.end == end_clamped && e.text == cur_text)
                    {
                        edges.push(LatticeEdge {
                            start: start_pos,
                            end: end_clamped,
                            text: cur_text.to_string(),
                            code_key: cur_code.trim_matches('\'').to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: 6.0,
                            domain: ime_lexicon::DomainTag::General,
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }
        } else {
            let lower_slice = raw_slice.to_ascii_lowercase();
            let (lookup_ids, is_abbrev_initial) = input.char_ids(start_pos, end_clamped, &self.lexicon);
            for id in lookup_ids {
                let entry = self.lexicon.entry(id);
                let entry_text = entry.text();
                if entry.syllable_count() == 1
                    && !edges.iter().any(|e| e.end == end_clamped && e.text == entry_text)
                {
                    edges.push(LatticeEdge {
                        start: start_pos,
                        end: end_clamped,
                        text: entry_text.to_string(),
                        code_key: if is_abbrev_initial {
                            lower_slice.clone()
                        } else {
                            entry.syllable_key().to_string()
                        },
                        kind: EdgeKind::ChineseChar,
                        base_cost: entry.cost(),
                        domain: entry.domain(),
                        syllable_count: 1,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
        }
        // 若当前音节曾因上文搭配被切短（如 `陕西 + xian` 切成 `xi'an` 后点选 `xi`），
        // 同时补齐从 `start_pos` 出发的更长完整单音节（如 `xian`）的全部同音单字，避免长句下仅剩前 4 个单字。
        // 只在被切下的部分本身是合法零声母音节（`an`/`e`/`ao`…）时才这样做：`henan` 里点 `he`
        // 剩下的 `n` 是下一个音节的声母，不能把 `he` 当成被切短的 `hen`
        let full_single_syl_end = ((end_clamped + 1)..=(start_pos + 6).min(input.len()))
            .rev()
            .find(|&cand_end| {
                input.is_single_syllable(start_pos, cand_end) && input.is_single_syllable(end_clamped, cand_end)
            });
        if let Some(full_end) = full_single_syl_end {
            let full_canon = crate::pinyin::canonical_syllable(&input[start_pos..full_end]);
            for id in self.lexicon.syllable_trie().exact_lookup(full_canon) {
                let entry = self.lexicon.entry(id);
                let entry_text = entry.text();
                if entry.syllable_count() == 1
                    && !edges.iter().any(|e| e.end == full_end && e.text == entry_text)
                {
                    edges.push(LatticeEdge {
                        start: start_pos,
                        end: full_end,
                        text: entry_text.to_string(),
                        code_key: entry.syllable_key().to_string(),
                        kind: EdgeKind::ChineseChar,
                        base_cost: entry.cost(),
                        domain: entry.domain(),
                        syllable_count: 1,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
        }
        let target_syl_end = full_single_syl_end.unwrap_or(preferred_end);
        // 若当前完整音节内部还可合法拆短（如 `jie -> ji + e`、`yue -> yu + e`、`xian -> xi + an`、
        // 或 `jinan` 中 `jin` 拆为 `ji + nan`），同时补齐拆短前缀音节（如 `ji`/`yu`/`xi`）的全部同音单字，
        // 排在原样完整音节全部单字与模糊音纠错之后作为兜底（避免因晶格图单音节截断上限 24/4 而漏掉「饥」等字）
        let mut split_prefix_edges: Vec<LatticeEdge> = Vec::new();
        let clamped_target_end = target_syl_end.min(input.len());
        if clamped_target_end > start_pos + 1 {
            for short_end in ((start_pos + 1)..clamped_target_end).rev() {
                let short_raw = &input[start_pos..short_end];
                if !input.is_single_syllable(start_pos, short_end) {
                    continue;
                }
                let rem_is_valid_syl = input.is_single_syllable(short_end, clamped_target_end);
                let rem_starts_full_pinyin = lattice.edges_from.get(short_end).is_some_and(|es| {
                    es.iter().any(|e| {
                        !e.is_fuzzy
                            && (e.kind == EdgeKind::ChineseWord
                                || (e.kind == EdgeKind::ChineseChar && e.end > short_end + 1))
                    })
                });
                if !rem_is_valid_syl && !rem_starts_full_pinyin {
                    continue;
                }
                let existing: HashSet<&str> = edges
                    .iter()
                    .filter(|e| e.end == short_end)
                    .map(|e| e.text.as_str())
                    .collect();
                let short_canon = crate::pinyin::canonical_syllable(short_raw);
                for id in self.lexicon.syllable_trie().exact_lookup(short_canon) {
                    let entry = self.lexicon.entry(id);
                    let entry_text = entry.text();
                    if entry.syllable_count() == 1 && !existing.contains(entry_text) {
                        split_prefix_edges.push(LatticeEdge {
                            start: start_pos,
                            end: short_end,
                            text: entry_text.to_string(),
                            code_key: entry.syllable_key().to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost(),
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }
        }
        edges.retain(|e| !e.text.is_empty());

        // 将从当前音节出发的候选严格分层，对齐主流输入法体验：
        // 1) 从该音节起始的所有精确匹配多字词组（三字词、双字词排在单字之前，如 `ni'zai` -> "你在", "你再", "拟在"；`shi'yong` -> "使用", "实用"；`z'j` -> "自己", "直接"）
        // 2) 当前音节精确对应的全部同音单字（`e.end == preferred_end`，如 `ni` -> "你", "尼", "泥", "逆", "拟"；或简拼首字母单字）
        // 3) 模糊音/纠错词与单字兜底
        let n = input.len();
        let has_full_pinyin_at_start = match input.unit_at(start_pos) {
            Some(unit) => !unit.is_open(),
            None => edges.iter().any(|e| {
                !e.is_fuzzy
                    && (e.kind == EdgeKind::ChineseWord
                        || (e.kind == EdgeKind::ChineseChar && e.end > start_pos + 1))
            }),
        };
        let rank_cost = |e: &LatticeEdge| -> f32 {
            let raw = &input[e.start..e.end.min(n)];
            let ctx_bonus = if let Some(pw) = prev_word {
                let direct_bg = crate::decoder::effective_bigram_bonus(&self.lexicon, pw, &e.text);
                let skip_bg = earlier_word.map_or(0.0, |(ew, ec)| {
                    (crate::decoder::skip_adverbial_bigram_bonus(&self.lexicon, ew, ec, pw, e)
                        - direct_bg * 0.70)
                        .max(0.0)
                });
                let copula_adj = if e.end == n
                    && start_pos > 0
                    && !e.is_fuzzy
                    && e.kind == EdgeKind::ChineseWord
                    && e.code_key == "bu'shi"
                {
                    if e.text == "不是" && crate::decoder::is_non_copula_clause_final_modifier(pw) {
                        -1.45
                    } else if e.text == "不时" {
                        if matches!(pw, "偶尔" | "经常" | "常常" | "反复" | "持续" | "不断") {
                            -4.85
                        } else {
                            -1.45
                        }
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                direct_bg
                    + skip_bg
                    + copula_adj
                    + self.user_dict.bigram_boost(pw, &e.text)
                    + crate::decoder::word_pair_collocation_bonus(pw, e)
            } else {
                0.0
            };
            let is_t9 = input.bytes().any(|b| matches!(b, b'2'..=b'9'));
            let is_whole = e.start == 0 && e.end == n;
            let (raw_u_boost, lookup_edge_code) =
                crate::decoder::edge_user_boost(&self.user_dict, e, raw, is_whole, is_t9);
            let u_boost = if is_whole {
                raw_u_boost.min(crate::decoder::WHOLE_WORD_MEMORY_MAX)
            } else {
                crate::decoder::in_sentence_user_boost(
                    &self.user_dict,
                    raw,
                    &e.code_key,
                    &e.text,
                    lookup_edge_code,
                    raw_u_boost,
                )
            };
            e.base_cost - u_boost - ctx_bonus + if e.is_fuzzy { 1.5 } else { 0.0 }
        };
        let is_incomplete_tail = |e: &LatticeEdge| -> bool {
            e.kind == EdgeKind::ChineseWord
                && e.code_key.bytes().filter(|&b| b != b'\'').count() > e.end.saturating_sub(e.start)
        };
        let is_unapostrophed_split = |e: &LatticeEdge| -> bool {
            e.kind == EdgeKind::ChineseWord
                && e.syllable_count >= 2
                && input.is_single_syllable(e.start, e.end.min(n))
        };
        let mut multi_syl_words: Vec<LatticeEdge> = edges
            .iter()
            .filter(|e| {
                if e.end <= preferred_end || is_unapostrophed_split(e) {
                    return false;
                }
                // 过滤把后继完整全拼音节切碎的半音节词（如 `zaijia` 中 `0..5 zai'ji -> 在即` 切碎了 `3..6 jia`）
                if has_full_pinyin_at_start && e.end < n {
                    let cuts_full_syl = (start_pos + 1..e.end).any(|s| {
                        lattice.edges_from.get(s).is_some_and(|es| {
                            es.iter().any(|ce| {
                                ce.kind == EdgeKind::ChineseChar
                                    && !ce.is_fuzzy
                                    && ce.end > e.end
                            })
                        })
                    });
                    if cuts_full_syl {
                        return false;
                    }
                }
                e.kind == EdgeKind::ChineseWord
                    || (!has_full_pinyin_at_start && e.kind == EdgeKind::AbbrevPinyin)
                    || (e.end == n && e.kind == EdgeKind::EnglishWord)
            })
            .cloned()
            .collect();
        multi_syl_words.sort_by(|a, b| {
            a.is_fuzzy
                .cmp(&b.is_fuzzy)
                .then_with(|| is_incomplete_tail(a).cmp(&is_incomplete_tail(b)))
                .then_with(|| b.syllable_count.cmp(&a.syllable_count))
                .then_with(|| b.end.cmp(&a.end))
                .then_with(|| {
                    rank_cost(a)
                        .partial_cmp(&rank_cost(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });

        let mut exact_syl_edges: Vec<LatticeEdge> = edges
            .iter()
            .filter(|e| {
                e.end == target_syl_end
                    && (matches!(e.kind, EdgeKind::ChineseChar | EdgeKind::ChineseWord)
                        || (e.end == n && e.kind == EdgeKind::EnglishWord))
            })
            .cloned()
            .collect();
        exact_syl_edges.sort_by(|a, b| {
            if is_t9_single_key_tap {
                let cur_text = preferred_span_hint.map(|(t, _)| t).unwrap_or("");
                let cur_init = preferred_span_hint
                    .map(|(_, c)| c.trim_matches('\''))
                    .unwrap_or("");
                let a_is_cur = !cur_text.is_empty() && a.text == cur_text;
                let b_is_cur = !cur_text.is_empty() && b.text == cur_text;
                let a_same_init = !cur_init.is_empty() && a.code_key.eq_ignore_ascii_case(cur_init);
                let b_same_init = !cur_init.is_empty() && b.code_key.eq_ignore_ascii_case(cur_init);
                return b_is_cur
                    .cmp(&a_is_cur)
                    .then_with(|| b_same_init.cmp(&a_same_init))
                    .then_with(|| a.is_fuzzy.cmp(&b.is_fuzzy))
                    .then_with(|| {
                        rank_cost(a)
                            .partial_cmp(&rank_cost(b))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
            }
            a.is_fuzzy.cmp(&b.is_fuzzy).then_with(|| {
                rank_cost(a)
                    .partial_cmp(&rank_cost(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });

        let mut other_edges: Vec<LatticeEdge> = edges
            .into_iter()
            .filter(|e| {
                if e.end < n {
                    if matches!(
                        e.kind,
                        EdgeKind::EnglishWord
                            | EdgeKind::EnglishPrefixCompletion
                            | EdgeKind::EnglishRaw
                    ) {
                        return false;
                    }
                    if e.kind == EdgeKind::AbbrevPinyin && has_full_pinyin_at_start {
                        return false;
                    }
                }
                true
            })
            .collect();
        other_edges.sort_by(|a, b| {
            a.is_fuzzy.cmp(&b.is_fuzzy).then_with(|| {
                rank_cost(a)
                    .partial_cmp(&rank_cost(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });

        let mut ordered_edges = Vec::new();
        let mut full_span_taken = 0usize;
        let mut prefix_word_taken = 0usize;
        let mut deferred_full_span = Vec::new();
        if is_t9_single_key_tap {
            // 九宫格点选简拼中间单键（如 `256` 的 `k`、`976` 的 `s`）：
            // 先完整列出与选中音节等宽（1 键）的原字与同声母/同键单字，再在末尾补充跨后续键的多字词与跨音节候选
            for e in exact_syl_edges.iter().filter(|e| !e.is_fuzzy) {
                ordered_edges.push(e.clone());
            }
            for e in multi_syl_words.iter().filter(|e| !e.is_fuzzy).take(12) {
                ordered_edges.push(e.clone());
            }
            for e in other_edges {
                ordered_edges.push(e);
            }
        } else {
            // 1) 精确匹配的多字词组排在单字之前：
            //    - 若词组覆盖到整句末尾 (`e.end >= n`，如 `fan |zhong li` 下的「重力」「中立」「钟离」，或 `|zai jia` 下的「在家」「再加」「宅家」)，
            //      首屏先取前 3 个，紧接着穿插前 2 个最高频单字（保证第 1 页同时有词组与常用单字），随后立即补齐其余同音多字词；
            //    - 若词组是长句中的局部前缀词 (`e.end < n`，如 `nizaifansipaichayixia` 下的「你在」「你再」「拟在」)，最多取 12 个。
            for e in multi_syl_words.iter().filter(|e| !e.is_fuzzy) {
                if e.end >= n {
                    if full_span_taken < 3 {
                        ordered_edges.push(e.clone());
                        full_span_taken += 1;
                    } else if deferred_full_span.len() < 10 {
                        deferred_full_span.push(e.clone());
                    }
                } else if prefix_word_taken < 12 {
                    ordered_edges.push(e.clone());
                    prefix_word_taken += 1;
                }
            }
            // 2) 当前音节精确匹配的同音单字（在穿插前 2 个常用单字后立即补回延后的同音多字词，避免被几十个生僻单字挤到十几页之后）
            let mut char_taken = 0usize;
            let mut deferred_flushed = false;
            for e in exact_syl_edges.iter().filter(|e| !e.is_fuzzy) {
                if !deferred_flushed && char_taken >= 2 {
                    deferred_flushed = true;
                    ordered_edges.extend(deferred_full_span.drain(..));
                }
                ordered_edges.push(e.clone());
                char_taken += 1;
            }
            if !deferred_flushed {
                ordered_edges.extend(deferred_full_span.drain(..));
            }
            // 3) 其余生僻多字词与模糊音候选兜底
            for e in multi_syl_words {
                ordered_edges.push(e);
            }
            for e in exact_syl_edges {
                ordered_edges.push(e);
            }
            for e in other_edges {
                ordered_edges.push(e);
            }
            // 4) 拆短前缀音节（如 `jie` 里的 `ji`）其余全部同音单字放在最末
            split_prefix_edges.sort_by(|a, b| {
                rank_cost(a)
                    .partial_cmp(&rank_cost(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            ordered_edges.extend(split_prefix_edges);
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();

        // 优先注入用户针对当前音节高频记忆的单字或词条（含全拼历史词的简拼联想；九宫格数字切片不按原数字查英文记忆）
        let end_clamped = preferred_end.min(input.len()).max(start_pos + 1);
        let raw_slice = &input[start_pos..end_clamped];
        let user_recs = if is_t9 {
            Vec::new()
        } else if let Some(slice) = input.slice(start_pos, end_clamped) {
            let mut recs = slice.user_records(&self.user_dict, &self.lexicon);
            for jrec in slice
                .user_records_by_initials(&self.user_dict)
                .into_iter()
                .filter(|r| r.text.is_ascii() || r.text.chars().count() == slice.initial_count())
            {
                if !recs.iter().any(|r| r.text == jrec.text) {
                    recs.push(jrec);
                }
            }
            recs
        } else {
            Vec::new()
        };
        for urec in user_recs.into_iter().take(4) {
            if (urec.dynamic_score >= 4.5
                || urec.commit_count >= 2
                || (urec.code_key != raw_slice && urec.commit_count >= 1))
                && seen.insert(urec.text.clone())
            {
                let span = SegmentSpan {
                    start: start_pos,
                    end: end_clamped,
                    text: urec.text.clone(),
                    code_key: raw_slice.to_string(),
                };
                let hint = crate::corrector::lookup_hint_flat(raw_slice, &urec.text).map(str::to_string);
                out.push(Candidate {
                    text: urec.text.clone(),
                    preedit: raw_slice.to_string(),
                    consumed_len: end_clamped.saturating_sub(start_pos),
                    l1_cost: 0.05,
                    final_score: 135.0 + urec.dynamic_score,
                    ai_boosted: false,
                    tag: format!("[记忆·{}次]", urec.commit_count),
                    pronunciation_hint: hint,
                    segments: vec![urec.text],
                    segment_spans: vec![span.clone()],
                    syllable_spans: vec![span],
                    l1_colloc_bonus: 0.0,
                    l1_inferred_colloc_bonus: 0.0,
                    l1_grammar_evidence: 0.0,
                    l1_reading_penalty: 0.0,
                    l1_change_cost: 0.0,
                    trigram_score: None,
                });
            }
        }

        for e in ordered_edges {
            if !seen.insert(e.text.clone()) {
                continue;
            }
            let tag = if e.is_fuzzy {
                format!("(纠错 {})", e.code_key)
            } else if is_t9_single_key_tap && e.end > end_clamped {
                let span_keys = e.end.saturating_sub(e.start);
                format!("(跨{span_keys}键 {})", e.code_key)
            } else {
                match e.kind {
                    EdgeKind::EnglishWord | EdgeKind::EnglishPrefixCompletion | EdgeKind::EnglishRaw => {
                        format!("({})", e.code_key)
                    }
                    EdgeKind::ChineseWord => format!("({})", e.code_key),
                    EdgeKind::ChineseChar => format!("({})", e.code_key),
                    EdgeKind::AbbrevPinyin => format!("(简拼 {})", e.code_key),
                }
            };
            let span = SegmentSpan {
                start: e.start,
                end: e.end,
                text: e.text.clone(),
                code_key: e.code_key.clone(),
            };
            let hint = e.pronunciation_hint.map(str::to_string);
            out.push(Candidate {
                text: e.text.clone(),
                preedit: e.code_key,
                consumed_len: e.end.saturating_sub(e.start),
                l1_cost: e.base_cost,
                final_score: 100.0 - e.base_cost,
                ai_boosted: false,
                tag,
                pronunciation_hint: hint,
                segments: vec![e.text],
                segment_spans: vec![span.clone()],
                syllable_spans: vec![span],
                l1_colloc_bonus: 0.0,
                l1_inferred_colloc_bonus: 0.0,
                l1_grammar_evidence: 0.0,
                l1_reading_penalty: 0.0,
                l1_change_cost: 0.0,
                trigram_score: None,
            });
            if out.len() >= 400 {
                break;
            }
        }

        // 末尾保底追加该音节区间的英文全大写与原样小写选项（仅全键盘模式；九宫格模式绝不把内部数字编码标成 [英文大写] 供点选；
        // 双拼这里的字母是换成的全拼，敲的键由会话层补）
        if !is_t9 && !input.has_units() {
            for (en_variant, label) in [
                (raw_slice.to_ascii_uppercase(), "[英文大写]"),
                (raw_slice.to_ascii_lowercase(), "[英文原词]"),
            ] {
                if seen.insert(en_variant.clone()) {
                    let span = SegmentSpan {
                        start: start_pos,
                        end: end_clamped,
                        text: en_variant.clone(),
                        code_key: raw_slice.to_string(),
                    };
                    out.push(Candidate {
                        text: en_variant.clone(),
                        preedit: raw_slice.to_string(),
                        consumed_len: end_clamped.saturating_sub(start_pos),
                        l1_cost: 2.0,
                        final_score: 96.0,
                        ai_boosted: false,
                        tag: label.to_string(),
                        pronunciation_hint: None,
                        segments: vec![en_variant],
                        segment_spans: vec![span.clone()],
                        syllable_spans: vec![span],
                        l1_colloc_bonus: 0.0,
                        l1_inferred_colloc_bonus: 0.0,
                        l1_grammar_evidence: 0.0,
                        l1_reading_penalty: 0.0,
                        l1_change_cost: 0.0,
                        trigram_score: None,
                    });
                }
            }
        }

        out
    }

    /// 记录用户最终选词上屏，更新个人动态词频与二元习惯（写盘见 [`Self::flush_user_dict`]）
    pub fn commit_candidate(&mut self, input_code: &str, text: &str, prev_word: Option<&str>) {
        self.commit_candidate_ex(input_code, text, prev_word, true);
    }

    /// 记录用户选词上屏（支持区分主动改选非首选词/造词 `is_explicit_override=true` 与默认空格首选上屏）
    pub fn commit_candidate_ex(
        &mut self,
        input_code: &str,
        text: &str,
        prev_word: Option<&str>,
        is_explicit_override: bool,
    ) {
        if self.is_ordinary_english_word(input_code, text) {
            // 普通英文词只在用户主动选了它之后才记：没选过的本来就排在该在的位置，
            // 而句子里顺带用到的 like、can 记多了会压过同样拼写的「立刻」「残」
            if is_explicit_override || self.user_dict.commit_count(input_code, text) > 0 {
                self.user_dict.record_typed_word(text, prev_word, is_explicit_override);
            }
        } else {
            self.user_dict
                .record_commit_ex(input_code, text, prev_word, is_explicit_override);
        }
        self.mark_user_dict_dirty();
    }

    /// 上屏的是普通英文词：照敲的（apple），或者只是首字母大写的（Apple），而且词库里有这个词。单个字母不算；
    /// 词库里本来就这么写的专名（Steam、GitHub）也不算，照专名记
    fn is_ordinary_english_word(&self, input_code: &str, text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        text.len() >= 2
            && UserDict::is_typed_letters(input_code, &lower)
            && text[1..] == lower[1..]
            && crate::supplement::has_english_entry(&self.lexicon, &lower)
            && (text == lower || !crate::supplement::has_english_text(&self.lexicon, text))
    }

    /// 记住用户在这段上文下为 `input_code` 主动改选了 `text`（上文相关的纠正记忆，见 `UserDict::record_context_choice`）
    pub fn learn_context_choice(&mut self, context: &str, input_code: &str, text: &str) {
        if self.is_ordinary_english_word(input_code, text) {
            self.user_dict.record_typed_word_context_choice(context, text);
        } else {
            self.user_dict.record_context_choice(context, input_code, text);
        }
        self.mark_user_dict_dirty();
    }

    /// 记住用户敲这些键时改过的整句，不分上文（见 `UserDict::record_sentence_choice`）
    pub fn learn_sentence_choice(&mut self, keys: &str, text: &str, segments: Vec<(usize, usize, usize)>) {
        self.user_dict.record_sentence_choice(keys, text, segments);
        self.mark_user_dict_dirty();
    }

    /// 仅学习「上一个词 -> 本词」的个人搭配习惯（句中单字改选时使用）
    pub fn learn_bigram(&mut self, prev_word: &str, text: &str) {
        self.user_dict.record_bigram(prev_word, text);
        self.mark_user_dict_dirty();
    }
}

impl Drop for ImeCoreEngine {
    /// 销毁前把还没交出去的个人词库改动交给写盘线程，并等它写完（最多 2 秒），
    /// 这样紧接着打开同一个词库文件的引擎读到的就是最新内容
    fn drop(&mut self) {
        if self.persistence.is_some() {
            self.flush_user_dict();
            self.wait_for_user_dict_writes(Duration::from_secs(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn build_test_engine() -> ImeCoreEngine {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).expect("load seed lexicon");
        ImeCoreEngine::new(lexicon)
    }

    /// 看着显示的整句，在 `start..end` 上选定 `text`（数字串按九宫格算）
    fn pick_on_shown(engine: &ImeCoreEngine, input: &str, start: usize, end: usize, text: &str) -> DecodeOutput {
        let words = HashMap::from([(start, (end, text.to_string()))]);
        let (none, no_hint) = (HashMap::new(), HashMap::new());
        let decode = |picks: UserPicks<'_>| match crate::t9::is_t9_input(input) {
            true => engine.decode_t9_with_pins_anchors_and_touches(input, AppScene::General, "", picks, &none, &none, &no_hint),
            false => engine.decode_with_pins(input, AppScene::General, "", picks),
        };
        let shown = decode(UserPicks::default()).candidates.swap_remove(0).syllable_spans;
        decode(UserPicks { shown: shown.into(), ..UserPicks::from(&words) })
    }

    /// 选定的是字，不是词的边界：接受「项目」的「目」，还是「项目」；选定「誓」，带出「誓言」
    #[test]
    fn a_picked_character_can_be_part_of_a_word() {
        let engine = build_test_engine();
        for (pinyin, (start, end), picked, sentence, word) in [
            ("xiangmu", (5, 7), "目", "项目", "项目"),
            ("xiangmu", (0, 5), "项", "项目", "项目"),
            ("shiyan", (0, 3), "誓", "誓言", "誓言"),
            ("zaijia", (3, 6), "加", "再加", "再加"),
            ("womenquchifan", (7, 10), "吃", "我们去吃饭", "去吃饭"),
        ] {
            for input in [pinyin.to_string(), t9::t9_code_of_pinyin(pinyin)] {
                let top = pick_on_shown(&engine, &input, start, end, picked).candidates.swap_remove(0);
                assert_eq!(top.text, sentence, "{input} 选定「{picked}」");
                assert!(top.segments.iter().any(|s| s == word), "{input}：{:?}", top.segments);
            }
        }
    }

    /// 没选的字多半是对的：只有明显更通顺才跟着变，音节的切法更不变
    #[test]
    fn characters_that_were_not_picked_stay() {
        let engine = build_test_engine();
        for (pinyin, (start, end), picked, sentence) in [
            ("tadeshiyan", (0, 2), "她", "她的实验"),
            ("womenquchifan", (5, 7), "取", "我们取吃饭"),
        ] {
            for input in [pinyin.to_string(), t9::t9_code_of_pinyin(pinyin)] {
                let out = pick_on_shown(&engine, &input, start, end, picked);
                assert_eq!(out.candidates[0].text, sentence, "{input} 选定「{picked}」");
                // 换掉没动过的字，大模型裁决时同样要扣分
                for c in out.candidates.iter().filter(|c| c.consumed_len == input.len()) {
                    let changed = c.text.chars().zip(sentence.chars()).filter(|(a, b)| a != b).count();
                    let is_resplit = c.syllable_spans.len() != sentence.chars().count();
                    assert!(is_resplit || c.l1_change_cost == 2.0 * changed as f32, "{input}：{} {}", c.text, c.l1_change_cost);
                }
            }
        }
    }

    /// 选定的是英文词、词库这个音下没有的字，句中有隔音符：选的照用，别处不动
    #[test]
    fn picks_of_every_kind_leave_the_rest_alone() {
        let engine = build_test_engine();
        for (input, start, end, picked, sentence) in [
            ("woyongexcelzuobiao", 6, 11, "Excel", "我用 Excel 坐标"),
            ("woyongexcelzuobiao", 0, 2, "我", "我用 Excel 坐标"),
            ("ta'de'shi'yan", 0, 2, "她", "她的实验"),
            ("ta'de'shi'yan", 10, 13, "验", "他的实验"),
            ("zaijiagongzuo", 0, 3, "宅", "宅家工作"),
        ] {
            let top = pick_on_shown(&engine, input, start, end, picked).candidates.swap_remove(0);
            assert_eq!(top.text, sentence, "{input} 选定「{picked}」");
            assert_eq!(top.consumed_len, input.len());
        }
    }

    /// 选定的词是按错了键的猜测，也是用户自己选的：整句不再当纠错结果
    #[test]
    fn a_picked_correction_is_no_longer_a_guess() {
        let engine = build_test_engine();
        let guess = engine.decode("zaijia", AppScene::General, "").candidates.into_iter().find(|c| c.text == "宅家").unwrap();
        assert!(is_fuzzy_or_misread(&guess), "{}", guess.tag);
        let top = pick_on_shown(&engine, "zaijiagongzuo", 0, 6, "宅家").candidates.swap_remove(0);
        assert_eq!(top.text, "宅家工作");
        assert!(!is_fuzzy_or_misread(&top), "{}", top.tag);
    }

    /// 个人词库持久化测试用的临时目录，结束时删掉
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ime-core-persist-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const WRITE_WAIT: Duration = Duration::from_secs(5);

    fn persistent_engine(path: &std::path::Path) -> ImeCoreEngine {
        let mut engine = build_test_engine();
        engine.enable_persistence(path.to_path_buf());
        engine
    }

    #[test]
    fn test_learning_is_written_at_flush_not_at_every_learn_call() {
        let dir = TempDir::new("flush");
        let path = dir.0.join("user_dict.json");
        let mut engine = persistent_engine(&path);

        // 学习只改内存：不管学了几条，没有 flush 就不取快照、不写盘
        engine.commit_candidate_ex("shiyan", "誓言", None, true);
        engine.learn_bigram("我的", "誓言");
        engine.learn_context_choice("我对天发誓这是我的", "shiyan", "誓言");
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(!path.exists(), "nothing is written before the flush");

        // 一次 flush 把全部改动写出去
        engine.flush_user_dict();
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        let saved = UserDict::load_from_file(&path).expect("saved");
        assert!(saved.user_boost("shiyan", "誓言") > 0.0);
        assert!(saved.bigram_boost("我的", "誓言") > 0.0);
        assert_eq!(saved.context_choice("我对天发誓这是我的", "shiyan"), Some("誓言"));

        // 没有新改动时 flush 不再写：文件的修改时间不变
        let before = FileStamp::probe(&path).unwrap();
        engine.flush_user_dict();
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert_eq!(FileStamp::probe(&path).unwrap(), before);

        // 没来得及 flush 的改动在引擎销毁时写出，并且销毁返回时已经写完
        engine.commit_candidate_ex("jishu", "级数", None, true);
        drop(engine);
        let saved = UserDict::load_from_file(&path).expect("saved");
        assert!(saved.user_boost("jishu", "级数") > 0.0);
        assert!(saved.user_boost("shiyan", "誓言") > 0.0);
    }

    #[test]
    fn test_reload_picks_up_what_another_engine_wrote() {
        let dir = TempDir::new("reload");
        let path = dir.0.join("user_dict.json");
        // B 先打开（此时词库文件还不存在），A 后学习
        let mut b = persistent_engine(&path);
        let mut a = persistent_engine(&path);
        assert!(!b.reload_user_dict_if_changed().unwrap(), "nothing changed yet");

        a.commit_candidate_ex("shiyan", "誓言", None, true);
        a.flush_user_dict();
        a.wait_for_user_dict_writes(WRITE_WAIT);

        // B 还是旧的；重新读入之后看到 A 学的
        assert_eq!(b.user_dict.user_boost("shiyan", "誓言"), 0.0);
        assert!(b.reload_user_dict_if_changed().unwrap());
        assert!(b.user_dict.user_boost("shiyan", "誓言") > 0.0);
        assert!(!b.reload_user_dict_if_changed().unwrap(), "unchanged since the reload");

        // B 接着学别的并写盘：A 学的还在（以前 B 会用自己的旧快照盖掉它）
        b.commit_candidate_ex("jishu", "级数", None, true);
        b.flush_user_dict();
        b.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(!b.reload_user_dict_if_changed().unwrap(), "own writes are not a change");

        let c = persistent_engine(&path);
        assert!(c.user_dict.user_boost("shiyan", "誓言") > 0.0);
        assert!(c.user_dict.user_boost("jishu", "级数") > 0.0);

        // A 这边也能跟上 B
        assert!(a.reload_user_dict_if_changed().unwrap());
        assert!(a.user_dict.user_boost("jishu", "级数") > 0.0);
    }

    #[test]
    fn test_reload_waits_for_a_queued_snapshot_and_keeps_memory_on_a_bad_file() {
        let dir = TempDir::new("reload-edge");
        let path = dir.0.join("user_dict.json");
        let mut engine = persistent_engine(&path);

        // 刚交给写盘线程的快照先写完再比较：自己写的不算「被别人改过」，内容也不会丢
        engine.commit_candidate_ex("shiyan", "誓言", None, true);
        engine.flush_user_dict();
        assert!(!engine.reload_user_dict_if_changed().unwrap());
        assert!(path.exists(), "the queued snapshot was written before comparing");
        assert!(engine.user_dict.user_boost("shiyan", "誓言") > 0.0);

        // 文件被写坏：报错，内存里的词库保持不变，并且写回去
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(engine.reload_user_dict_if_changed().is_err());
        assert!(engine.user_dict.user_boost("shiyan", "誓言") > 0.0);
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("shiyan", "誓言") > 0.0);

        // 文件被删掉（别的进程清空了个人词库）：按空词库重新读入
        std::fs::remove_file(&path).unwrap();
        assert!(engine.reload_user_dict_if_changed().unwrap());
        assert!(engine.user_dict.records.is_empty());
        assert!(!engine.reload_user_dict_if_changed().unwrap());

        // 没有启用持久化的引擎：什么也不做
        let mut plain = build_test_engine();
        plain.commit_candidate_ex("shiyan", "誓言", None, true);
        plain.flush_user_dict();
        assert!(!plain.reload_user_dict_if_changed().unwrap());
        assert!(plain.user_dict.user_boost("shiyan", "誓言") > 0.0);
    }

    fn names_in(dir: &TempDir) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn learn_and_write(engine: &mut ImeCoreEngine, code: &str, text: &str) {
        engine.commit_candidate_ex(code, text, None, true);
        engine.flush_user_dict();
        engine.wait_for_user_dict_writes(WRITE_WAIT);
    }

    /// 把文件的修改时间往前拨
    fn make_older(path: &std::path::Path, hours: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(hours * 3600)).unwrap();
    }

    #[test]
    fn test_a_damaged_file_is_kept_aside_and_learning_goes_on() {
        let dir = TempDir::new("damaged");
        let path = dir.0.join("user_dict.json");
        // 旧版本留下的词库，没有备份，后半截丢了
        let mut old = UserDict::new();
        old.record_commit("shiyan", "誓言", None);
        old.save_to_file(&path).unwrap();
        let whole = std::fs::read(&path).unwrap();
        let half = &whole[..whole.len() / 2];
        std::fs::write(&path, half).unwrap();

        let mut engine = persistent_engine(&path);
        learn_and_write(&mut engine, "jishu", "级数");
        let kept: Vec<String> = names_in(&dir).into_iter().filter(|n| n.contains(".damaged-")).collect();
        assert_eq!(kept.len(), 1, "坏文件另存在旁边");
        assert_eq!(std::fs::read(dir.0.join(&kept[0])).unwrap(), half);
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("jishu", "级数") > 0.0);
    }

    /// 备份满一天该换了，正好这时文件坏了：坏文件不能换掉好备份，下次打开还要靠它
    #[test]
    fn test_a_damaged_file_does_not_replace_an_old_spare() {
        let dir = TempDir::new("old-spare");
        let path = dir.0.join("user_dict.json");
        let spare = dir.0.join("user_dict.json.bak");
        let mut engine = persistent_engine(&path);
        learn_and_write(&mut engine, "shiyan", "誓言");
        learn_and_write(&mut engine, "jishu", "级数");
        drop(engine);
        make_older(&spare, 25);
        std::fs::write(&path, b"{ damaged").unwrap();
        let engine = persistent_engine(&path);
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(UserDict::load_from_file(&spare).unwrap().user_boost("shiyan", "誓言") > 0.0);
    }

    #[test]
    fn test_damage_costs_at_most_a_day() {
        let dir = TempDir::new("spare");
        let path = dir.0.join("user_dict.json");
        let spare = dir.0.join("user_dict.json.bak");
        let mut engine = persistent_engine(&path);
        learn_and_write(&mut engine, "shiyan", "誓言");
        assert!(!spare.exists(), "头一次写，还没有上一版");
        learn_and_write(&mut engine, "jishu", "级数");
        assert!(UserDict::load_from_file(&spare).unwrap().user_boost("shiyan", "誓言") > 0.0);

        // 一天之内不换，过了一天换成当时的上一版
        learn_and_write(&mut engine, "gongshi", "公式");
        assert_eq!(UserDict::load_from_file(&spare).unwrap().user_boost("jishu", "级数"), 0.0);
        make_older(&spare, 25);
        learn_and_write(&mut engine, "shenghuo", "生火");
        let saved = UserDict::load_from_file(&spare).unwrap();
        assert!(saved.user_boost("gongshi", "公式") > 0.0 && saved.user_boost("shenghuo", "生火") == 0.0);
        drop(engine);
        assert_eq!(names_in(&dir), ["user_dict.json", "user_dict.json.bak"]);

        // 词库坏了：从备份恢复，写回去，接着学
        std::fs::write(&path, vec![0u8; 500]).unwrap();
        let mut engine = persistent_engine(&path);
        assert!(engine.user_dict.user_boost("gongshi", "公式") > 0.0);
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("gongshi", "公式") > 0.0);
        learn_and_write(&mut engine, "shiyan", "实验");
        assert!(UserDict::load_from_file(&spare).unwrap().user_boost("gongshi", "公式") > 0.0, "坏文件没有顶掉备份");
        let restored = UserDict::load_from_file(&path).unwrap();
        assert!(restored.user_boost("gongshi", "公式") > 0.0 && restored.user_boost("shiyan", "实验") > 0.0);
        drop(engine);

        // 备份也坏了：两份都不能用，从空的开始，照样能学
        std::fs::write(&path, b"[]").unwrap();
        std::fs::write(&spare, b"{").unwrap();
        let mut engine = persistent_engine(&path);
        assert!(engine.user_dict.records.is_empty());
        learn_and_write(&mut engine, "jishu", "级数");
        // 从空的开始也要会淡忘
        assert!(engine.user_dict.decay_lambda > 0.0);
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("jishu", "级数") > 0.0);
        assert_eq!(names_in(&dir).iter().filter(|n| n.contains(".damaged-")).count(), 2);
    }

    #[test]
    fn test_a_running_engine_repairs_a_damaged_file_from_the_newest_copy() {
        let dir = TempDir::new("repair");
        let path = dir.0.join("user_dict.json");
        let mut fresh = persistent_engine(&path);
        learn_and_write(&mut fresh, "shiyan", "誓言");
        let mut stale = persistent_engine(&path);
        learn_and_write(&mut fresh, "jishu", "级数");
        learn_and_write(&mut fresh, "gongshi", "公式");

        // 内存里的比备份新：保留内存里的，写回文件
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(fresh.reload_user_dict_if_changed().is_err());
        assert!(!fresh.reload_user_dict_if_changed().unwrap(), "已经修好，不再报错");
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("gongshi", "公式") > 0.0);

        // 早先打开的引擎内存里是旧的，备份比它新：换成备份
        std::fs::copy(&path, dir.0.join("user_dict.json.bak")).unwrap();
        std::fs::write(&path, b"{ broken again").unwrap();
        assert!(stale.reload_user_dict_if_changed().unwrap());
        assert!(stale.user_dict.user_boost("gongshi", "公式") > 0.0);
        stale.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("gongshi", "公式") > 0.0);
    }

    #[cfg(unix)]
    #[test]
    fn test_an_unreadable_file_is_never_overwritten_and_is_picked_up_later() {
        use std::os::unix::fs::PermissionsExt;
        let allow = |path: &std::path::Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let dir = TempDir::new("unreadable");
        let path = dir.0.join("user_dict.json");
        let mut old = UserDict::new();
        old.record_commit("shiyan", "誓言", None);
        old.save_to_file(&path).unwrap();
        let before = std::fs::read(&path).unwrap();

        // 打开时读不了：能打字、能学，但不写
        allow(&path, 0o000);
        let mut engine = persistent_engine(&path);
        assert!(engine.user_dict.records.is_empty());
        learn_and_write(&mut engine, "jishu", "级数");
        assert!(engine.user_dict.user_boost("jishu", "级数") > 0.0);
        assert!(engine.reload_user_dict_if_changed().is_err());
        drop(engine);
        allow(&path, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(names_in(&dir), ["user_dict.json"]);

        // 能读了：键盘再出现时接上；没有再出现，下一次输入结束时也会接上
        for by_reload in [true, false] {
            allow(&path, 0o000);
            let mut engine = persistent_engine(&path);
            allow(&path, 0o600);
            if by_reload {
                assert!(engine.reload_user_dict_if_changed().unwrap());
            } else {
                learn_and_write(&mut engine, "gongshi", "公式");
            }
            assert!(engine.user_dict.user_boost("shiyan", "誓言") > 0.0);
            learn_and_write(&mut engine, "jishu", "级数");
            let saved = UserDict::load_from_file(&path).unwrap();
            assert!(saved.user_boost("shiyan", "誓言") > 0.0 && saved.user_boost("jishu", "级数") > 0.0);
        }

        // 用到一半，别的进程写过的新版本读不了：不能拿内存里的旧版本盖掉它
        let mut engine = persistent_engine(&path);
        let mut newer = UserDict::load_from_file(&path).unwrap();
        newer.record_commit("shenghuo", "生火", None);
        newer.save_to_file(&path).unwrap();
        allow(&path, 0o000);
        assert!(engine.reload_user_dict_if_changed().is_err());
        assert!(engine.user_dict.user_boost("shiyan", "誓言") > 0.0, "内存里的还能用");
        learn_and_write(&mut engine, "jishu", "级数");
        allow(&path, 0o600);
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("shenghuo", "生火") > 0.0);
        assert!(engine.reload_user_dict_if_changed().unwrap());
        assert!(engine.user_dict.user_boost("shenghuo", "生火") > 0.0);
    }

    #[cfg(unix)]
    #[test]
    fn test_a_damaged_file_that_cannot_be_kept_aside_is_not_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("no-room");
        let path = dir.0.join("user_dict.json");
        std::fs::write(&path, b"{ damaged").unwrap();
        // 目录不能写：另存不了
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut engine = persistent_engine(&path);
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(engine.persistence.as_ref().unwrap().hold);
        assert_eq!(std::fs::read(&path).unwrap(), b"{ damaged");
        // 能另存了：这一次就接着写，内存里学到的也在
        learn_and_write(&mut engine, "jishu", "级数");
        assert!(UserDict::load_from_file(&path).unwrap().user_boost("jishu", "级数") > 0.0);
        assert_eq!(names_in(&dir).iter().filter(|n| n.contains(".damaged-")).count(), 1);
    }

    #[test]
    fn test_clearing_removes_every_copy() {
        let dir = TempDir::new("clear");
        let path = dir.0.join("user_dict.json");
        let mut engine = persistent_engine(&path);
        learn_and_write(&mut engine, "shiyan", "誓言");
        learn_and_write(&mut engine, "jishu", "级数");
        for name in ["user_dict.json.damaged-123", "user_dict.json.99.7.tmp", "user_dict.json.tmp", "user_dict.jsonl", "settings.json"] {
            std::fs::write(dir.0.join(name), b"x").unwrap();
        }
        assert!(dir.0.join("user_dict.json.bak").exists());
        // 刚学的还排着队没写：清空之后不能又冒出来
        engine.commit_candidate_ex("gongshi", "公式", None, true);
        engine.flush_user_dict();
        engine.commit_candidate_ex("shenghuo", "生火", None, true);
        engine.clear_user_dict().unwrap();
        assert!(engine.user_dict.records.is_empty());
        engine.flush_user_dict();
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert_eq!(names_in(&dir), ["settings.json", "user_dict.jsonl"]);
        assert!(!engine.reload_user_dict_if_changed().unwrap());

        // 清空之后照常学；别的引擎跟着变空
        learn_and_write(&mut engine, "shiyan", "实验");
        assert_eq!(UserDict::load_from_file(&path).unwrap().records.len(), 1);

        // 没有启用持久化的只清内存
        let mut plain = build_test_engine();
        plain.commit_candidate_ex("shiyan", "誓言", None, true);
        plain.clear_user_dict().unwrap();
        assert!(plain.user_dict.records.is_empty());
    }

    #[test]
    fn test_a_deleted_file_means_cleared_and_its_spare_does_not_come_back() {
        let dir = TempDir::new("deleted");
        let path = dir.0.join("user_dict.json");
        let mut engine = persistent_engine(&path);
        learn_and_write(&mut engine, "shiyan", "誓言");
        learn_and_write(&mut engine, "shiyan", "誓言");
        assert!(dir.0.join("user_dict.json.bak").exists());
        std::fs::remove_file(&path).unwrap();
        assert!(engine.reload_user_dict_if_changed().unwrap());
        assert!(engine.user_dict.records.is_empty());
        learn_and_write(&mut engine, "jishu", "级数");
        assert_eq!(names_in(&dir), ["user_dict.json"]);
        std::fs::write(&path, b"").unwrap();
        assert!(persistent_engine(&path).user_dict.records.is_empty());
    }

    #[test]
    fn test_many_engines_on_one_file_keep_a_good_spare() {
        let dir = TempDir::new("many");
        let path = dir.0.join("user_dict.json");
        let spare = dir.0.join("user_dict.json.bak");
        let mut first = UserDict::new();
        first.record_commit("shiyan", "誓言", None);
        first.save_to_file(&path).unwrap();
        // 几个键盘进程同时换备份：备份任何时候都读得出来，也不留下临时文件
        let known = FileStamp::probe(&path).unwrap();
        let writers: Vec<_> = (0..6)
            .map(|i| {
                let (path, spare) = (path.clone(), spare.clone());
                std::thread::spawn(move || {
                    let mut dict = UserDict::load_from_file(&path).unwrap();
                    let mut known = known;
                    for n in 0..30 {
                        storage::keep_spare(&path, known).unwrap();
                        dict.record_commit(&format!("ci{i}x{n}"), "词", None);
                        known = Some(user_dict::write_file_atomically(&path, &dict.to_json_bytes().unwrap()).unwrap());
                        assert!(UserDict::load_from_file(&spare).unwrap().user_boost("shiyan", "誓言") > 0.0);
                        if n % 10 == 0 {
                            make_older(&spare, 30);
                        }
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|w| w.join().unwrap());
        assert_eq!(names_in(&dir), ["user_dict.json", "user_dict.json.bak"]);
    }

    #[test]
    fn test_only_a_few_damaged_files_are_kept() {
        let dir = TempDir::new("few");
        let path = dir.0.join("user_dict.json");
        for i in 0..5u64 {
            // 另存的那份和它是同一个文件，要先删掉再写，不能就地改
            let _ = std::fs::remove_file(&path);
            std::fs::write(&path, format!("damaged {i}")).unwrap();
            make_older(&path, 100 - i);
            // 几个进程先后发现同一个坏文件，只留一份
            for _ in 0..2 {
                assert!(matches!(storage::read(&path), Stored::Damaged { kept: Ok(()), .. }));
            }
        }
        // 空文件不留，也不挤掉别的
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(storage::read(&path), Stored::Damaged { kept: Ok(()), .. }));
        let mut kept: Vec<String> = names_in(&dir)
            .into_iter()
            .filter(|n| n.contains(".damaged-"))
            .map(|n| std::fs::read_to_string(dir.0.join(n)).unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept, ["damaged 2", "damaged 3", "damaged 4"]);
    }

    #[test]
    fn test_a_failed_write_does_not_stop_later_writes() {
        let dir = TempDir::new("retry");
        // 上级目录还不存在：第一次写失败（在标准错误上报告一次）
        let path = dir.0.join("later").join("user_dict.json");
        let mut engine = persistent_engine(&path);
        engine.commit_candidate_ex("shiyan", "誓言", None, true);
        engine.flush_user_dict();
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        assert!(!path.exists());

        // 目录出现之后，下一次上屏照常写出最新的词库（包括上次没写成的内容）
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        engine.commit_candidate_ex("jishu", "级数", None, true);
        engine.flush_user_dict();
        engine.wait_for_user_dict_writes(WRITE_WAIT);
        let saved = UserDict::load_from_file(&path).expect("saved");
        assert!(saved.user_boost("shiyan", "誓言") > 0.0);
        assert!(saved.user_boost("jishu", "级数") > 0.0);
    }

    #[test]
    fn test_seamless_bilingual_mixed_input() {
        let engine = build_test_engine();

        // 测试无空格中英文混输: "wozaiyongrustxieapi" -> "我在用 Rust 写 API"
        let out = engine.decode("wozaiyongrustxieapi", AppScene::CodeEditor, "");
        assert!(!out.candidates.is_empty());
        assert_eq!(out.candidates[0].text, "我在用 Rust 写 API");

        // 测试无空格中英文混输: "zhegebughennanxiufu" -> "这个 bug 很难修复"
        let out2 = engine.decode("zhegebughennanxiufu", AppScene::CodeEditor, "");
        assert_eq!(out2.candidates[0].text, "这个 bug 很难修复");

        // 测试无空格中英文混输与规范大小写: "qugithubxiazaiopensourcexiangmu"
        let out3 = engine.decode("qugithubxiazaiopensourcexiangmu", AppScene::General, "");
        assert_eq!(out3.candidates[0].text, "去 GitHub 下载 open source 项目");
    }

    #[test]
    fn test_syllable_segmentation_disambiguation() {
        let engine = build_test_engine();

        // 测试 fangan -> 方案 vs 反感
        let out_fangan = engine.decode("fangan", AppScene::General, "设计一套解决");
        assert_eq!(out_fangan.candidates[0].text, "方案");

        let out_fangan2 = engine.decode("fangan", AppScene::General, "让人非常");
        assert_eq!(out_fangan2.candidates[0].text, "反感");
    }

    /// 只认得 `words` 的三元模型（`log10` 概率）
    fn small_trigram_lm(tag: &str, words: &[(&str, f32)]) -> TrigramLm {
        let dir = TempDir::new(tag);
        let path = dir.0.join("small.arpa");
        let mut arpa = format!("\\data\\\nngram 1={}\n\n\\1-grams:\n-7.0\t<unk>\n-2.0\t<s>\t0.0\n", words.len() + 2);
        for (word, prob) in words {
            arpa.push_str(&format!("{prob}\t{word}\t0.0\n"));
        }
        arpa.push_str("\n\\end\\\n");
        std::fs::write(&path, arpa).unwrap();
        TrigramLm::from_bytes(TrigramLm::build_from_arpa(&path, None).unwrap()).unwrap()
    }

    /// 选定几个字以后，三元模型照样给每一句打分：选定的词它不认得也不要紧，换掉没动过的字扣同样多
    #[test]
    fn sentences_are_scored_after_a_pick() {
        let mut engine = build_test_engine();
        let words = [("他", -2.0), ("她", -3.0), ("的", -1.5), ("实验", -3.5), ("试验", -3.6), ("工作", -3.0)];
        engine.set_trigram_lm(Some(small_trigram_lm("picks", &words)));
        let sentences = |input: &str, picks: UserPicks<'_>| {
            let mut list = engine.decode_with_pins(input, AppScene::General, "", picks).candidates;
            list.retain(|c| c.consumed_len == input.len());
            list
        };

        let words = HashMap::from([(0, (6, "宅家".to_string()))]);
        for c in sentences("zaijiagongzuo", UserPicks::from(&words)) {
            assert!(c.text.starts_with("宅家") && c.trigram_score.is_some(), "{} {:?}", c.text, c.trigram_score);
        }
        // 「公户」是补充词。选定以后每一句里都有，不能因为它就都没有分数
        let words = HashMap::from([(0, (6, "公户".to_string()))]);
        let list = sentences("gonghudezhanghao", UserPicks::from(&words));
        assert!(list.len() > 1 && list.iter().all(|c| c.text.starts_with("公户") && c.trigram_score.is_some()), "{list:?}");

        let shown = |text: &str| -> Vec<SegmentSpan> {
            let spans = [(0, 2), (2, 4), (4, 7), (7, 10)].into_iter().zip(text.chars());
            spans.map(|((start, end), ch)| SegmentSpan { start, end, text: ch.into(), code_key: String::new() }).collect()
        };
        let words = HashMap::from([(0, (2, "她".to_string()))]);
        let score_of = |list: &[Candidate], text: &str| list.iter().find(|c| c.text == text).unwrap().trigram_score.unwrap();
        let free = sentences("tadeshiyan", UserPicks::from(&words));
        let kept = sentences("tadeshiyan", UserPicks { shown: shown("他的实验").into(), ..UserPicks::from(&words) });
        assert_eq!(score_of(&kept, "她的实验"), score_of(&free, "她的实验"));
        let lower = score_of(&free, "她的试验") - score_of(&kept, "她的试验");
        assert!((lower - 2.0 / std::f32::consts::LN_10).abs() < 1e-3, "{lower}");

        // 显示着的「她」是大模型定的：改了别处，三元模型再偏向「他」，也不换回去
        let words = HashMap::from([(7, (10, "验".to_string()))]);
        let kept = sentences("tadeshiyan", UserPicks { shown: shown("她的实验").into(), ..UserPicks::from(&words) });
        assert_eq!(kept[0].text, "她的实验");
        assert_eq!(sentences("tadeshiyan", UserPicks::from(&words))[0].text, "他的实验");
    }

    /// 首选是纠错猜出来的：首帧不动它，但原样敲出来的整句照样有三元分、照样补充，大模型才有得比
    #[test]
    fn exact_sentences_are_scored_when_a_correction_comes_first() {
        let mut engine = build_test_engine();
        let input = "duoqianyimi";
        let rules = engine.decode(input, AppScene::General, "");
        assert!(is_fuzzy_or_misread(&rules.candidates[0]), "{:?}", rules.candidates[0]);
        let words = [("多", -2.5), ("钱", -3.0), ("一", -2.0), ("米", -3.0), ("一米", -3.5), ("前", -3.0), ("千", -3.0)];
        engine.set_trigram_lm(Some(small_trigram_lm("fuzzy-top", &words)));
        let marked = engine.decode(input, AppScene::General, "");
        assert_eq!(marked.candidates[0].text, rules.candidates[0].text);
        assert_eq!(marked.candidates[0].trigram_score, None);
        let score = |text: &str| marked.candidates.iter().find(|c| c.text == text).map(|c| c.trigram_score);
        assert!(score("多钱一米").flatten().is_some(), "{:?}", score("多钱一米"));
        assert!(rules.candidates.iter().all(|c| c.tag != "[三元备选]"));
        assert!(marked.candidates.iter().any(|c| c.tag == "[三元备选]"));
    }

    /// 「接娃」是补充词，三元模型沿主词库检索看不到它，只能逐字拼出来，分数很低：按没有分数算
    #[test]
    fn words_unknown_to_the_trigram_have_no_score() {
        let mut engine = build_test_engine();
        let words = [("回家", -3.0), ("姐", -3.0), ("挖", -3.0)];
        engine.set_trigram_lm(Some(small_trigram_lm("unknown-word", &words)));
        let result = engine.decode("jiewahuijia", AppScene::General, "");
        let full: Vec<&Candidate> = result.candidates.iter().filter(|c| c.consumed_len == 11).collect();
        let known = full[0];
        assert_eq!((known.text.as_str(), known.trigram_score), ("接娃回家", None));
        assert!(full.iter().any(|c| !c.text.contains("接娃") && c.trigram_score.is_some()), "{full:?}");
    }

    /// 「他」「她」「它」比别的字常见，「她」「它」少一些；`extra` 是另外要认识的词
    fn third_person_engine(tag: &str, extra: &[(&str, f32)]) -> ImeCoreEngine {
        let mut words = vec![("他", -2.0), ("她", -2.2), ("它", -2.5), ("没", -2.5), ("现在", -3.0), ("今天", -3.0)];
        words.extend([("吃饭", -3.5), ("来", -2.5), ("没来", -4.0), ("开会", -3.5), ("在", -2.0)]);
        words.extend(extra);
        let mut engine = build_test_engine();
        engine.set_trigram_lm(Some(small_trigram_lm(tag, &words)));
        engine
    }

    /// 词库收了「她现在」「她今天」、没收「它今天」，都说明不了敲的 ta 指谁
    #[test]
    fn third_person_does_not_depend_on_which_words_the_lexicon_has() {
        let engine = third_person_engine("person", &[]);
        for (input, him) in [
            ("tajintianmeichifan", "他今天没吃饭"),
            ("ta'jintianmeichifan", "他今天没吃饭"),
            ("taxianzaimeilai", "他现在没来"),
            ("taxianzaizaikaihui", "他现在在开会"),
            ("taxianzai", "他现在"),
            // 一句里有两个的，逐个算
            ("taxianzaimeilaita", "他现在没来他"),
        ] {
            let list = engine.decode(input, AppScene::General, "").candidates;
            assert_eq!(list[0].text, him, "{input}");
            let same: Vec<&Candidate> = list
                .iter()
                .filter(|c| c.consumed_len == input.len() && c.text.replace(['她', '它'], "他") == him)
                .collect();
            assert!(same.len() > 1, "{input}: {same:?}");
            let evidence = |c: &Candidate| (c.l1_colloc_bonus, c.l1_inferred_colloc_bonus, c.l1_grammar_evidence);
            for c in &same[1..] {
                assert_eq!(evidence(c), evidence(same[0]), "{input}: {}", c.text);
                assert!(c.l1_cost > same[0].l1_cost, "{input}: {}", c.text);
            }
        }
    }

    #[test]
    fn third_person_does_not_depend_on_which_words_the_lexicon_has_on_nine_keys() {
        let engine = third_person_engine("person-t9", &[]);
        let none = HashMap::new();
        let out = engine.decode_t9_with_pins("825468426634244326", AppScene::General, "", &none, &none);
        let full: Vec<&Candidate> = out.candidates.iter().filter(|c| c.text.ends_with("今天没吃饭")).collect();
        assert_eq!(full[0].text, "他今天没吃饭", "{full:?}");
        assert_eq!(out.candidates[0].text, full[0].text);
        assert_eq!(out.candidates[0].tag, "[整句]", "标签跟着位置走");
        assert!(full.iter().all(|c| c.l1_inferred_colloc_bonus <= full[0].l1_inferred_colloc_bonus), "{full:?}");
    }

    /// 三元分差得多时听它的
    #[test]
    fn a_clear_trigram_lead_decides_the_third_person() {
        let input = "tajiageileyigelaowai";
        let words = [("嫁给", -4.5), ("了", -2.0), ("一个", -2.5), ("老外", -4.0)];
        let with = |lead: f32| {
            let mut words = words.to_vec();
            words.push(("她嫁给", -6.5 + lead));
            let engine = third_person_engine(&format!("person-lead-{lead}"), &words);
            engine.decode(input, AppScene::General, "").candidates[0].text.clone()
        };
        assert_eq!(with(2.0), "她嫁给了一个老外");
        assert_eq!(with(0.5), "她嫁给了一个老外");
        assert_eq!(with(0.1), "他嫁给了一个老外");
    }

    /// 用户主动选过带人称的词，或者这样用过，就照用户的
    #[test]
    fn the_users_own_third_person_is_kept() {
        let input = "taxianzaimeilai";
        let mut chosen = third_person_engine("person-chosen", &[]);
        chosen.commit_candidate_ex("taxianzai", "她现在", None, true);
        assert_eq!(chosen.decode(input, AppScene::General, "").candidates[0].text, "她现在没来");
        let mut used = third_person_engine("person-used", &[]);
        used.learn_bigram("她现在", "没来");
        assert_eq!(used.decode(input, AppScene::General, "").candidates[0].text, "她现在没来");
        let mut after = third_person_engine("person-after", &[]);
        after.learn_bigram("晓梅", "她现在");
        assert_eq!(after.decode(input, AppScene::General, "晓梅").candidates[0].text, "她现在没来");
        assert_eq!(after.decode(input, AppScene::General, "").candidates[0].text, "他现在没来");
        // 单敲 ta 时选过「她」，和句子里指谁无关
        let mut single = third_person_engine("person-single", &[]);
        single.commit_candidate_ex("ta", "她", None, true);
        assert_eq!(single.decode(input, AppScene::General, "").candidates[0].text, "他现在没来");
        // 已经选定的「她」不动
        let plain = third_person_engine("person-pinned", &[]);
        let pins = HashMap::from([(0usize, (2usize, "她".to_string()))]);
        let pinned = plain.decode_with_pins(input, AppScene::General, "", &pins);
        assert_eq!(pinned.candidates[0].text, "她现在没来");
        assert!(pinned.candidates.iter().filter(|c| c.consumed_len == input.len()).all(|c| c.text.starts_with('她')));
    }

    #[test]
    fn test_fuzzy_correction_never_overrides_correct_input() {
        let engine = build_test_engine();
        let top = |s: &str| engine.decode(s, AppScene::General, "").candidates[0].text.clone();
        let top5 = |s: &str| -> Vec<String> {
            engine
                .decode(s, AppScene::General, "")
                .candidates
                .iter()
                .take(5)
                .map(|c| c.text.clone())
                .collect()
        };

        // 1. 正确输入必须原样优先，不能被平翘舌/前后鼻音纠错项抢走首位
        assert_eq!(top("ni"), "你");
        assert_ne!(top("si"), "是");
        assert_eq!(top("sixiang"), "思想");
        assert_eq!(top("zanshi"), "暂时");
        assert_eq!(top("lvse"), "绿色");
        assert_eq!(top("nvren"), "女人");
        assert!(!top5("nvren").contains(&"路人".to_string()), "lv/nv 不应被改成 lu/nu");
        // 长句中已存在精确双字词+助词（如 `xiazaideanjian` -> `下载的按键`）时，绝不能被词库预组三字模糊词（`xia'zhai'de` -> `狭窄的按键`）反超
        let xzdaj = top5("xiazaideanjian");
        assert_eq!(xzdaj[0], "下载的按键", "xiazaideanjian top5: {:?}", xzdaj);
        assert!(xzdaj.contains(&"下载的".to_string()), "xiazaideanjian top5: {:?}", xzdaj);
        assert!(xzdaj.contains(&"下载".to_string()), "xiazaideanjian top5: {:?}", xzdaj);

        // 2. 输错时纠错项仍能出现在第一页
        assert_eq!(top("zidao"), "知道");
        assert!(top5("zengde").contains(&"真的".to_string()));
        assert!(top5("cenxu").contains(&"程序".to_string()));
        assert!(top5("beijign").contains(&"北京".to_string()));

        // 3. `lue/nue` 是 `lve/nve` 的合法写法
        assert!(top5("hulue").contains(&"忽略".to_string()), "{:?}", top5("hulue"));

        // 4. 长句的第 2、3 候选不应被纠错垃圾句（如 "CPU 三"）占据
        let long = engine.decode(
            "jintiantianqibucuowomenyiqiquchifanbaranhouzaiqukandianying",
            AppScene::General,
            "",
        );
        assert!(long.candidates.iter().take(3).all(|c| !c.tag.starts_with("[纠错")));
    }

    #[test]
    fn test_single_char_memory_does_not_poison_sentences() {
        let mut engine = build_test_engine();
        let before = engine.decode("haodeyang", AppScene::General, "").candidates[0].text.clone();
        // 用户曾单独把 `de` 选成「得」
        engine.commit_candidate_ex("de", "得", None, true);
        // 单独输入 de 时应记住
        assert_eq!(engine.decode("de", AppScene::General, "").candidates[0].text, "得");
        // 但长句里的「的」不应被全部替换
        let after = engine.decode("haodeyang", AppScene::General, "").candidates[0].text.clone();
        assert_eq!(before, after);
        assert_eq!(
            engine.decode("tadepengyou", AppScene::General, "").candidates[0].text,
            "他的朋友"
        );
    }

    #[test]
    fn test_long_hardware_bilingual_sentence_and_segment_pinning() {
        let engine = build_test_engine();
        let input = "woshiyongclaudedeapizuochengxuyunxingzainvidiadexiankayijiamddecpushang";
        let out = engine.decode(input, AppScene::CodeEditor, "");
        println!("Top candidates for {} (elapsed = {:?}, edges = {}):", input, out.elapsed, out.lattice_edge_count);
        for (i, c) in out.candidates.iter().take(5).enumerate() {
            println!("  {}. {} ({})", i + 1, c.text, c.preedit);
        }
        assert!(
            out.candidates[0].text == "我使用 Claude 的 API 做程序运行在 NVIDIA 的显卡以及 AMD 的 CPU 上"
                || out.candidates[0].text == "我是用 Claude 的 API 做程序运行在 NVIDIA 的显卡以及 AMD 的 CPU 上",
            "Got unexpected top candidate: {}",
            out.candidates[0].text
        );

        // 测试分段点击修改 (Pinned Segment)：将首段 woshiyong (0..9) 强制锁定为 "我是用" 或 "我使用"
        let mut pins = HashMap::new();
        pins.insert(0, (9, "我是用".to_string()));
        let out_pinned = engine.decode_with_pins(input, AppScene::CodeEditor, "", &pins);
        assert_eq!(
            out_pinned.candidates[0].text,
            "我是用 Claude 的 API 做程序运行在 NVIDIA 的显卡以及 AMD 的 CPU 上"
        );
    }

    #[test]
    fn test_single_syllable_common_char_frequency_order() {
        let engine = build_test_engine();
        let top5 = |s: &str| -> Vec<String> {
            engine
                .decode(s, AppScene::General, "")
                .candidates
                .iter()
                .take(5)
                .map(|c| c.text.clone())
                .collect()
        };

        // lan 第一页必须是常用高频字（蓝、烂、懒、拦、篮等），绝不能出现生僻字（婪、阑、榄、斓）
        let lan5 = top5("lan");
        assert!(
            lan5.contains(&"蓝".to_string()) || lan5.contains(&"兰".to_string()),
            "lan top5 should contain common chars: {:?}",
            lan5
        );
        for rare in ["婪", "阑", "榄", "斓", "缆"] {
            assert!(
                !lan5.contains(&rare.to_string()),
                "lan top5 should not contain rare char {}: {:?}",
                rare,
                lan5
            );
        }

        // qiu 第一页必须是常用高频字（求、球、秋等），绝不能出现生僻字（蚯、俅、泅、遒、逑）
        let qiu5 = top5("qiu");
        assert!(
            qiu5.contains(&"求".to_string()) || qiu5.contains(&"球".to_string()),
            "qiu top5 should contain common chars: {:?}",
            qiu5
        );
        for rare in ["蚯", "俅", "泅", "遒", "逑"] {
            assert!(
                !qiu5.contains(&rare.to_string()),
                "qiu top5 should not contain rare char {}: {:?}",
                rare,
                qiu5
            );
        }

        // tuo 第一页必须是常用高频字（托、拖、脱、妥等），绝不能出现生僻字（沱、砣、鸵、跎、柁）
        let tuo5 = top5("tuo");
        assert!(
            tuo5.contains(&"托".to_string())
                || tuo5.contains(&"拖".to_string())
                || tuo5.contains(&"脱".to_string()),
            "tuo top5 should contain common chars: {:?}",
            tuo5
        );
        for rare in ["沱", "砣", "鸵", "跎", "柁"] {
            assert!(
                !tuo5.contains(&rare.to_string()),
                "tuo top5 should not contain rare char {}: {:?}",
                rare,
                tuo5
            );
        }

        // ji 必须包含「吉」等全部 8105 常用字（不能在 24 字处被截断）
        let ji_all: Vec<String> = engine
            .decode("ji", AppScene::General, "")
            .candidates
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert!(
            ji_all.contains(&"吉".to_string()),
            "ji candidates should contain 吉, total={}",
            ji_all.len()
        );
        assert!(ji_all.len() >= 100, "ji should have >=100 candidates, got {}", ji_all.len());

        // wzj 简拼必须同时提供：3字词（为自己/我自己）、2字前缀词（我在/文章/位置/完整）、1字首字母单字（我/为/王/问），且音节切分为 w'z'j
        let wzj_out = engine.decode("wzj", AppScene::General, "");
        let wzj_texts: Vec<String> = wzj_out.candidates.iter().map(|c| c.text.clone()).collect();
        println!("wzj total={}, top15={:?}", wzj_texts.len(), &wzj_texts[..wzj_texts.len().min(15)]);
        assert!(wzj_texts.contains(&"为自己".to_string()));
        assert!(wzj_texts.contains(&"我在".to_string()));
        assert!(wzj_texts.contains(&"文章".to_string()));
        assert!(wzj_texts.contains(&"位置".to_string()));
        assert!(wzj_texts.contains(&"完整".to_string()));
        assert!(wzj_texts.contains(&"我".to_string()));
        assert!(wzj_texts.contains(&"王".to_string()));
        let top_syls: Vec<&str> = wzj_out.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(top_syls, vec!["w", "z", "j"]);

        // 用户曾经用全拼输入过的词（如 wenzhaiji -> 文摘集），之后输入简写 wzj 必须能自动联想到并排在首位
        let mut engine_mem = build_test_engine();
        engine_mem.commit_candidate_ex("wenzhaiji", "文摘集", None, true);
        let wzj_after = engine_mem.decode("wzj", AppScene::General, "");
        assert_eq!(wzj_after.candidates[0].text, "文摘集");

        // 混拼/半拼与递进短语候选（对齐微软拼音体验：输入 keyiyouhuadedif 应依次给出「可以优化的地方」「可以优化的」「可以优化」「可以有」「可以」等，绝不输出「可以优化的地 f」）
        let ky_out = engine.decode("keyiyouhuadedif", AppScene::General, "");
        let ky_top7: Vec<String> = ky_out
            .candidates
            .iter()
            .take(7)
            .map(|c| c.text.clone())
            .collect();
        println!("keyiyouhuadedif top7 = {:?}", ky_top7);
        assert_eq!(ky_top7[0], "可以优化的地方");
        assert!(ky_top7.contains(&"可以优化的".to_string()));
        assert!(ky_top7.contains(&"可以优化".to_string()));
        assert!(ky_top7.contains(&"可以有".to_string()));
        assert!(ky_top7.contains(&"可以".to_string()));

        // 验证个人词库防污染与多音节切分保护：
        // 1) 残片「可以优化的地 f」禁止记入或污染 UserDict；
        // 2) 即使「可以优化的地方」被高频记入 UserDict，仍保持 7 音节空格切分与递进前缀候选（可以优化的/可以优化）；
        // 3) 自造词（如「武增吉」wuzengji）从 UserDict 召回时，音节栏必须切分为 ["wu", "zeng", "ji"] 而非整坨粘连
        for _ in 0..3 {
            engine_mem.commit_candidate_ex("keyiyouhuadedif", "可以优化的地 f", None, true);
            engine_mem.commit_candidate_ex("keyiyouhuadedif", "可以优化的地方", None, true);
        }
        let ky_mem = engine_mem.decode("keyiyouhuadedif", AppScene::General, "");
        assert_eq!(ky_mem.candidates[0].text, "可以优化的地方");
        let ky_syls: Vec<&str> = ky_mem.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(ky_syls, vec!["ke", "yi", "you", "hua", "de", "di", "f"]);
        let ky_mem_texts: Vec<String> = ky_mem.candidates.iter().take(7).map(|c| c.text.clone()).collect();
        assert!(ky_mem_texts.contains(&"可以优化的".to_string()));
        assert!(ky_mem_texts.contains(&"可以优化".to_string()));

        engine_mem.commit_candidate_ex("wuzengji", "武增吉", None, true);
        let wzj_custom = engine_mem.decode("wuzengji", AppScene::General, "");
        assert_eq!(wzj_custom.candidates[0].text, "武增吉");
        let custom_syls: Vec<&str> = wzj_custom.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(custom_syls, vec!["wu", "zeng", "ji"]);

        // 常见半拼/混拼与未完音节测试（含句首/句中/句尾孤立声母兜底，绝不退化为原样英文字母如「z 也不对」「切换的 w 时候」）
        assert_eq!(engine.decode("dif", AppScene::General, "").candidates[0].text, "地方");
        assert_eq!(engine.decode("zenm", AppScene::General, "").candidates[0].text, "怎么");
        assert_eq!(engine.decode("shenm", AppScene::General, "").candidates[0].text, "什么");
        assert_eq!(engine.decode("weishenm", AppScene::General, "").candidates[0].text, "为什么");
        assert_eq!(engine.decode("zenmy", AppScene::General, "").candidates[0].text, "怎么样");
        assert_eq!(engine.decode("shurf", AppScene::General, "").candidates[0].text, "输入法");
        assert_eq!(engine.decode("zme", AppScene::General, "").candidates[0].text, "怎么");
        assert_eq!(engine.decode("sme", AppScene::General, "").candidates[0].text, "什么");
        assert_eq!(engine.decode("zmeban", AppScene::General, "").candidates[0].text, "怎么办");
        let zye_top = &engine.decode("zyebudui", AppScene::General, "").candidates[0].text;
        assert!(
            !zye_top.chars().any(|c| c.is_ascii_alphabetic()),
            "zyebudui should decode to pure Chinese sentence without raw ASCII 'z', got {zye_top}"
        );
        let qhw_top = &engine.decode("qiehuandewshihou", AppScene::General, "").candidates[0].text;
        assert!(
            !qhw_top.chars().any(|c| c.is_ascii_alphabetic()),
            "qiehuandewshihou should decode to pure Chinese sentence without raw ASCII 'w', got {qhw_top}"
        );

        // 现代汉语虚词搭配与句末语气助词测试（对齐微软拼音体验：xianzaizaiyanjiuyixia -> 现在再研究一下，shibieba -> 识别吧）
        let xz_out = engine.decode("xianzaizaiyanjiuyixia", AppScene::General, "");
        let xz_top5: Vec<String> = xz_out
            .candidates
            .iter()
            .take(5)
            .map(|c| c.text.clone())
            .collect();
        println!("xianzaizaiyanjiuyixia top5 = {:?}", xz_top5);
        assert_eq!(xz_top5[0], "现在再研究一下");
        assert!(xz_top5.contains(&"现在在".to_string()));
        assert!(xz_top5.contains(&"现在".to_string()));

        let sb_out = engine.decode("shibieba", AppScene::General, "");
        let sb_top5: Vec<String> = sb_out
            .candidates
            .iter()
            .take(5)
            .map(|c| c.text.clone())
            .collect();
        println!("shibieba top5 = {:?}", sb_top5);
        assert_eq!(sb_top5[0], "识别吧");
        assert_eq!(sb_top5[1], "识别");

        // 构词前缀 + 词根搭配测试（fanzhongli -> 反重力；锁定「反」后 zhongli 首选「重力」且包含「中立」，绝不被「重量/肿瘤」跨音节劫持）
        let fzl_out = engine.decode("fanzhongli", AppScene::General, "");
        let fzl_top5: Vec<String> = fzl_out
            .candidates
            .iter()
            .take(5)
            .map(|c| c.text.clone())
            .collect();
        println!("fanzhongli top5 = {:?}", fzl_top5);
        assert_eq!(fzl_top5[0], "反重力");

        let mut pins = HashMap::new();
        pins.insert(0usize, (3usize, "反".to_string()));
        let fzl_pinned = engine.decode_with_pins("fanzhongli", AppScene::General, "", &pins);
        assert_eq!(fzl_pinned.candidates[0].text, "反重力");
        let zl_alts = engine.query_segment_alternatives_with_prev("fanzhongli", 3, 8, Some("反"));
        let zl_top5: Vec<String> = zl_alts.iter().take(5).map(|c| c.text.clone()).collect();
        println!("fan |zhong li top5 = {:?}", zl_top5);
        assert_eq!(zl_top5[0], "重力");
        assert!(zl_top5.contains(&"中立".to_string()));
        assert!(!zl_top5.contains(&"重量".to_string()));
        assert!(!zl_top5.contains(&"肿瘤".to_string()));

        // 量词短语 + 可数名词语法搭配测试（zhegeci -> 这个词，绝不输出「这个此」）
        let zgc_out = engine.decode("zhegeci", AppScene::General, "");
        let zgc_top5: Vec<String> = zgc_out
            .candidates
            .iter()
            .take(5)
            .map(|c| c.text.clone())
            .collect();
        println!("zhegeci top5 = {:?}", zgc_top5);
        assert_eq!(zgc_top5[0], "这个词");
        assert_eq!(engine.decode("nageci", AppScene::General, "").candidates[0].text, "那个词");
        assert_eq!(engine.decode("yigeci", AppScene::General, "").candidates[0].text, "一个词");
        assert_eq!(engine.decode("huangeci", AppScene::General, "").candidates[0].text, "换个词");
        assert_eq!(engine.decode("zhegezi", AppScene::General, "").candidates[0].text, "这个字");
        assert_eq!(engine.decode("zhegeren", AppScene::General, "").candidates[0].text, "这个人");
        assert_eq!(engine.decode("zhegeyue", AppScene::General, "").candidates[0].text, "这个月");
        assert_eq!(engine.decode("zhegequn", AppScene::General, "").candidates[0].text, "这个群");
        assert_eq!(engine.decode("zhegeti", AppScene::General, "").candidates[0].text, "这个题");
        assert_eq!(engine.decode("xiayiye", AppScene::General, "").candidates[0].text, "下一页");
        assert_eq!(engine.decode("zheyihang", AppScene::General, "").candidates[0].text, "这一行");
        assert_eq!(engine.decode("zheyibu", AppScene::General, "").candidates[0].text, "这一步");
        assert_eq!(engine.decode("zheyiceng", AppScene::General, "").candidates[0].text, "这一层");
        assert_eq!(engine.decode("zheyiduan", AppScene::General, "").candidates[0].text, "这一段");

        // 口语疑问习语与「回事 vs 会是」消歧测试（含模拟子词高频记忆污染场景）
        let zmhs_out = engine.decode("zenmehuishi", AppScene::General, "");
        let zmhs_top5: Vec<String> = zmhs_out
            .candidates
            .iter()
            .take(5)
            .map(|c| c.text.clone())
            .collect();
        println!("zenmehuishi top5 = {:?}", zmhs_top5);
        assert_eq!(zmhs_top5[0], "怎么回事");
        assert!(zmhs_top5.contains(&"怎么会是".to_string()));
        assert_eq!(
            engine.decode("daodizenmehuishi", AppScene::General, "").candidates[0].text,
            "到底怎么回事"
        );
        assert_eq!(
            engine.decode("zheshizenmehuishi", AppScene::General, "").candidates[0].text,
            "这是怎么回事"
        );
        assert_eq!(
            engine.decode("shizenmehuishi", AppScene::General, "").candidates[0].text,
            "是怎么回事"
        );
        assert_eq!(
            engine.decode("yihuishi", AppScene::General, "").candidates[0].text,
            "一回事"
        );
        assert_eq!(
            engine.decode("lianghuishi", AppScene::General, "").candidates[0].text,
            "两回事"
        );
        assert_eq!(
            engine.decode("danghuishi", AppScene::General, "").candidates[0].text,
            "当回事"
        );
        assert_eq!(
            engine.decode("zahuishi", AppScene::General, "").candidates[0].text,
            "咋回事"
        );
        assert_eq!(
            engine.decode("zenmehuishizheyang", AppScene::General, "").candidates[0].text,
            "怎么会是这样"
        );

        // 锁定「怎么」后，余下 `huishi` 候选首选必须是「回事」
        let mut zm_pins = HashMap::new();
        zm_pins.insert(0usize, (5usize, "怎么".to_string()));
        let zm_pinned = engine.decode_with_pins("zenmehuishi", AppScene::General, "", &zm_pins);
        assert_eq!(zm_pinned.candidates[0].text, "怎么回事");
        let hs_alts = engine.query_segment_alternatives_with_prev("zenmehuishi", 5, 8, Some("怎么"));
        assert_eq!(hs_alts[0].text, "回事");

        // 极端压力测试：即使个人词库中 `zenme -> 怎么` 和 `huishi -> 会是` 已累积满额词频与二元记忆，
        // 4 字整词 `zenmehuishi` 依然必须稳居第 1 位「怎么回事」，且绝不丢失候选！
        let mut polluted_engine = build_test_engine();
        for _ in 0..10 {
            polluted_engine.commit_candidate_ex("zenme", "怎么", None, false);
        }
        for _ in 0..5 {
            polluted_engine.commit_candidate_ex("huishi", "会是", Some("怎么"), true);
        }
        let polluted_out = polluted_engine.decode("zenmehuishi", AppScene::General, "");
        let polluted_top5: Vec<String> = polluted_out
            .candidates
            .iter()
            .take(5)
            .map(|c| c.text.clone())
            .collect();
        println!("polluted zenmehuishi top5 = {:?}", polluted_top5);
        assert_eq!(polluted_top5[0], "怎么回事");
        assert!(polluted_top5.contains(&"怎么会是".to_string()));
    }

    #[test]
    fn test_intact_single_syllable_not_eagerly_vowel_split_without_apostrophe() {
        let engine = build_test_engine();

        // 1) 独立合法单音节（未输入隔音符 `'`）首选必须是该音节单字，不能被强拆为双音节词；常用隔音词仍保留在候选中
        for (py, expected_first, split_word) in [
            ("jie", "接", "饥饿"),
            ("yue", "越", "余额"),
            ("xian", "先", "西安"),
            ("tian", "天", "提案"),
            ("bian", "边", "彼岸"),
            ("tuan", "团", "图案"),
            ("qia", "卡", "起啊"),
            ("kua", "夸", "苦啊"),
            ("niao", "鸟", "尼奥"),
            ("jue", "觉", "巨额"),
        ] {
            let cands = engine.decode(py, AppScene::General, "").candidates;
            assert_eq!(
                cands[0].text, expected_first,
                "{py} top1 should be single-syllable char {expected_first}, got {:?}",
                cands.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
            );
            assert_eq!(
                cands[0].syllable_spans.len(),
                1,
                "{py} top1 syllable_spans should stay intact as 1 syllable: {:?}",
                cands[0].syllable_spans
            );
            assert!(
                cands.iter().take(25).any(|c| c.text == split_word),
                "{py} should still retain {split_word} in top 25 candidates"
            );
        }
        assert_eq!(engine.decode("lue", AppScene::General, "").candidates[0].text, "略");
        assert_eq!(engine.decode("nue", AppScene::General, "").candidates[0].text, "虐");

        // 2) 显式输入隔音符 `'` 时，隔音双音节词必须零惩罚排在首位
        assert_eq!(engine.decode("ji'e", AppScene::General, "").candidates[0].text, "饥饿");
        assert_eq!(engine.decode("yu'e", AppScene::General, "").candidates[0].text, "余额");
        assert_eq!(engine.decode("xi'an", AppScene::General, "").candidates[0].text, "西安");
        assert_eq!(engine.decode("ti'an", AppScene::General, "").candidates[0].text, "提案");

        // 3) 本身不构成合法单音节的双音节词（如 `jine -> 金额`、`shue -> 数额`、`fangan -> 方案`）完全不受影响
        assert_eq!(engine.decode("jine", AppScene::General, "").candidates[0].text, "金额");
        assert_eq!(engine.decode("shue", AppScene::General, "").candidates[0].text, "数额");
        assert_eq!(engine.decode("fangan", AppScene::General, "").candidates[0].text, "方案");

        // 4) 前缀锁定场景（如 `sijie` 选「司」、`dongyue` 选「东」）：余下 `jie`/`yue` 必须保持完整单音节
        let sijie_pinned = pick_on_shown(&engine, "sijie", 0, 2, "司");
        let sijie_syls: Vec<&str> = sijie_pinned.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(sijie_syls, vec!["si", "jie"]);
        assert_ne!(sijie_pinned.candidates[0].text, "司饥饿");

        let jie_alts = engine.query_segment_alternatives_with_prev("sijie", 2, 5, Some("司"));
        let jie_top30: Vec<&str> = jie_alts.iter().take(30).map(|c| c.text.as_str()).collect();
        assert!(jie_top30[0].chars().count() == 1, "jie top1 must be single char, got {:?}", jie_top30);
        assert!(jie_top30.contains(&"接") && jie_top30.contains(&"届") && jie_top30.contains(&"借"));
        assert!(jie_top30.contains(&"饥饿"), "饥饿 should remain interleaved in jie top30: {:?}", jie_top30);
        for ji_char in ["级", "集", "几", "机"] {
            assert!(
                !jie_top30.contains(&ji_char),
                "ji char {ji_char} must not pollute sijie->司 jie top30: {:?}",
                jie_top30
            );
        }

        let dongyue_pinned = pick_on_shown(&engine, "dongyue", 0, 4, "东");
        let dongyue_syls: Vec<&str> = dongyue_pinned.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(dongyue_syls, vec!["dong", "yue"]);
        assert_ne!(dongyue_pinned.candidates[0].text, "东余额");

        let yue_alts = engine.query_segment_alternatives_with_prev("dongyue", 4, 7, Some("东"));
        let yue_top20: Vec<&str> = yue_alts.iter().take(20).map(|c| c.text.as_str()).collect();
        assert!(yue_top20[0].chars().count() == 1, "yue top1 must be single char, got {:?}", yue_top20);
        assert!(yue_top20.contains(&"月") && yue_top20.contains(&"越") && yue_top20.contains(&"岳"));
        assert!(yue_top20.contains(&"余额"), "余额 should remain interleaved in yue top20: {:?}", yue_top20);
        for yu_char in ["于", "与", "语", "雨"] {
            assert!(
                !yue_top20.contains(&yu_char),
                "yu char {yu_char} must not pollute dongyue->东 yue top20: {:?}",
                yue_top20
            );
        }

        // 5) 拆短前缀单字兜底完整性（`jie -> ji`、`yue -> yu`、`xian -> xi`）：
        //    在全部原样完整单音节单字之后，补齐拆短前缀音节的全部同音单字（包括排第 40+ 位的「饥」等字，不因 24/4/200 上限截断）
        let jie_all_texts: Vec<&str> = jie_alts.iter().map(|c| c.text.as_str()).collect();
        let pos_jie_last = jie_all_texts.iter().position(|&t| t == "借").unwrap();
        let pos_ji_first = jie_all_texts.iter().position(|&t| t == "级").unwrap();
        let pos_ji_hungry = jie_all_texts
            .iter()
            .position(|&t| t == "饥")
            .expect("sijie->司 备选后部应包含完整的 ji 单字「饥」");
        assert!(pos_jie_last < pos_ji_first && pos_ji_first < pos_ji_hungry);

        let xian_alts = engine.query_segment_alternatives("xian", 0, 4);
        let xian_set: HashSet<&str> = xian_alts.iter().map(|c| c.text.as_str()).collect();
        // 点 `henan` 里的 `he`：剩下的 `n` 是下一个音节的声母，`he` 不能被当成切短的 `hen`，单字仍以 he 的字为先
        let he_alts = engine.query_segment_alternatives("henan", 0, 2);
        let he_first_char = he_alts
            .iter()
            .find(|c| c.text.chars().count() == 1)
            .map(|c| c.preedit.as_str());
        assert_eq!(he_first_char, Some("he"), "{:?}", he_alts.iter().take(8).map(|c| &c.text).collect::<Vec<_>>());
        for id in engine.lexicon.syllable_trie().exact_lookup("xi") {
            let entry = engine.lexicon.entry(id);
            if entry.syllable_count() == 1 {
                assert!(
                    xian_set.contains(entry.text()),
                    "xian 备选应完整包含 xi 的全部单字，缺少: {}",
                    entry.text()
                );
            }
        }

        // 6) 跨音节元音拆分短语与高频前缀词召回（如 `sijie -> 司机饿 / 司机`、`duzie -> 肚子饿`）
        let sijie_dec = engine.decode("sijie", AppScene::General, "");
        let sijie_top25: Vec<&str> = sijie_dec
            .candidates
            .iter()
            .take(25)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(sijie_top25[0], "四届");
        assert!(
            sijie_top25.contains(&"司机") && sijie_top25.contains(&"司机饿"),
            "sijie 前排展开网格应包含「司机」与「司机饿」联想: {sijie_top25:?}"
        );
        assert_eq!(
            engine.decode("duzie", AppScene::General, "").candidates[0].text,
            "肚子饿"
        );
    }

    #[test]
    fn test_modern_vocabulary_collocations_and_incomplete_tail_guard() {
        let engine = build_test_engine();
        let top = |py: &str| engine.decode(py, AppScene::General, "").candidates[0].text.clone();

        // 高频现代词汇与短语搭配
        assert_eq!(top("shouzhongrenqun"), "受众人群");
        assert_eq!(top("renshe"), "人设");
        assert_eq!(top("nvpinduanju"), "女频短剧");
        assert_eq!(top("nanpinduanju"), "男频短剧");
        assert_eq!(top("fuhenvpinduanju"), "符合女频短剧");

        // 末音节已是合法完整拼音时，不应被 +1 字母补全词劫持常用双字词；真正极低频的 zhonggu 仍补全「中国」
        assert_eq!(top("youjia"), "油价");
        assert_eq!(top("xuji"), "续集");
        assert_eq!(top("lingxia"), "零下");
        assert_eq!(top("aixi"), "爱惜");
        assert_eq!(top("huoba"), "火把");
        assert_eq!(top("pinfa"), "贫乏");
        assert_eq!(top("zhonggu"), "中国");
    }

    #[test]
    fn test_misread_pronunciation_recall_and_hints() {
        let mut engine = build_test_engine();

        // 1) hundun：#1 混沌（无提示），#2 馄饨（带正确读音提示）
        let hundun = engine.decode("hundun", AppScene::General, "").candidates;
        assert_eq!(hundun[0].text, "混沌");
        assert_eq!(hundun[0].pronunciation_hint, None);
        assert_eq!(hundun[1].text, "馄饨");
        assert_eq!(
            hundun[1].pronunciation_hint.as_deref(),
            Some("馄 (hun) 饨 (tun)")
        );

        // 2) 餐饮搭配 chihundun：首选「吃馄饨」并保留错字读音提示（三字及以上仅标易错字以节省候选栏宽度）
        let chihundun = engine.decode("chihundun", AppScene::General, "").candidates;
        assert_eq!(chihundun[0].text, "吃馄饨");
        assert_eq!(
            chihundun[0].pronunciation_hint.as_deref(),
            Some("饨 (tun)")
        );

        // 3) 输入正确读音 huntun 时不显示错音提示
        let huntun = engine.decode("huntun", AppScene::General, "").candidates;
        assert_eq!(huntun[0].text, "馄饨");
        assert_eq!(huntun[0].pronunciation_hint, None);

        // 4) 常见易读错词召回与正音标注
        let jiaose = engine.decode("jiaose", AppScene::General, "").candidates;
        assert_eq!(jiaose[0].text, "角色");
        assert_eq!(
            jiaose[0].pronunciation_hint.as_deref(),
            Some("角 (jue) 色 (se)")
        );

        let geiyu = engine.decode("geiyu", AppScene::General, "").candidates;
        assert_eq!(geiyu[0].text, "给予");
        assert_eq!(
            geiyu[0].pronunciation_hint.as_deref(),
            Some("给 (ji) 予 (yu)")
        );

        for (py, target, hint, limit) in [
            ("zhujiao", "主角", "主 (zhu) 角 (jue)", 3usize),
            ("fazhi", "阈值", "阈 (yu) 值 (zhi)", 3usize),
            ("moban", "模板", "模 (mu) 板 (ban)", 3usize),
            ("shuifu", "说服", "说 (shuo) 服 (fu)", 3usize),
            ("youhuijuan", "优惠券", "券 (quan)", 2usize),
            ("luoshifen", "螺蛳粉", "蛳 (si)", 2usize),
            ("hongpei", "烘焙", "烘 (hong) 焙 (bei)", 2usize),
        ] {
            let cands = engine.decode(py, AppScene::General, "").candidates;
            let matched = cands
                .iter()
                .take(limit)
                .find(|c| c.text == target)
                .unwrap_or_else(|| {
                    panic!(
                        "{py} should recall {target} in top {limit}, got {:?}",
                        cands.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
                    )
                });
            assert_eq!(matched.pronunciation_hint.as_deref(), Some(hint), "{py} -> {target}");
        }

        // 5) 用户选择过「馄饨」进入个人词库后，再次输入 hundun 依然保留正音提示
        engine.commit_candidate_ex("hundun", "馄饨", None, true);
        let hundun_after = engine.decode("hundun", AppScene::General, "").candidates;
        assert_eq!(hundun_after[0].text, "馄饨");
        assert_eq!(
            hundun_after[0].pronunciation_hint.as_deref(),
            Some("馄 (hun) 饨 (tun)")
        );
    }

    #[test]
    fn test_user_habit_prefix_recall_and_productive_morphology_phrases() {
        let mut engine = build_test_engine();

        // 1) 个人习惯词末尾未完成音节召回（如曾输入过 xionghan -> 凶悍，敲 xiongh 首选即联想「凶悍」，而敲完整单音节 xiong 仍保持单字首选）
        engine.commit_candidate_ex("xionghan", "凶悍", None, false);
        assert_eq!(engine.decode("xiongh", AppScene::General, "").candidates[0].text, "凶悍");
        assert_eq!(engine.decode("xiong", AppScene::General, "").candidates[0].text.chars().count(), 1);

        // 自定义人名/新词（如 wuzengji -> 武增吉）敲 wuzengj 同样立即召回
        engine.commit_candidate_ex("wuzengji", "武增吉", None, true);
        assert_eq!(engine.decode("wuzengj", AppScene::General, "").candidates[0].text, "武增吉");

        // 2) 高产构词词缀、日常口语、对公/私行、中英混输与长句句法消歧
        for (py, expected) in [
            ("furenqu", "富人区"),
            ("zaya", "咋呀"),
            ("chigongjiafande", "吃公家饭的"),
            ("chenxianzaiai", "趁现在 AI"),
            ("chuntangping", "纯躺平"),
            ("gonghu", "公户"),
            ("sihangkehu", "私行客户"),
            ("jiewa", "接娃"),
            ("baixindeqian", "百姓的钱"),
            ("baixingdeqian", "百姓的钱"),
            ("baixindeqiansanqifenzhang", "百姓的钱三七分账"),
            ("baixingdeqiansanqifenzhang", "百姓的钱三七分账"),
            // 未在任何硬编码词表中枚举的跨类泛化验证（由百万级统计 Bigram + RC3 晶格打捞 + 汉语语法规则自然召回）
            ("gongsideqian", "公司的钱"),
            ("hualeqian", "花了钱"),
            ("chunshougong", "纯手工"),
            ("daiweijin", "戴围巾"),
            ("daierding", "戴耳钉"),
            ("daiyinxingyanjing", "戴隐形眼镜"),
            ("fangdaihuanlema", "房贷还了吗"),
            ("zuoyejiaoleba", "作业交了吧"),
            ("jipiaodingleba", "机票订了吧"),
            ("yifuxileba", "衣服洗了吧"),
            ("qinglesantianjia", "请了三天假"),
            ("kaileyixiawuhui", "开了一下午会"),
            ("zhezhimaohaokeai", "这只猫好可爱"),
            ("pinduoduomaicai", "拼多多买菜"),
            ("chaosile", "吵死了"),
            // 长句句首/句中简拼混输（不再因 n > 6 一刀切禁掉非全拼起头的简拼词）
            ("xzdiannaohaogui", "现在电脑好贵"),
            ("womenxzqu", "我们现在去"),
            // 雾凇全量（ext + 腾讯词向量自动注音）词汇覆盖
            ("ewenji", "额温计"),
            ("erwenji", "耳温计"),
            ("ewenqiang", "额温枪"),
            ("tiwenji", "体温计"),
        ] {
            let got = &engine.decode(py, AppScene::General, "").candidates[0].text;
            assert_eq!(got, expected, "{py}");
        }

        // 纯辅音多字简拼串（如 `xzdnhg`）不得退化为原样英文，且前 10 候选中应包含「现在」
        let xzdnhg = engine.decode("xzdnhg", AppScene::General, "");
        assert!(
            !xzdnhg.candidates[0].text.is_ascii()
                && xzdnhg
                    .candidates
                    .iter()
                    .take(10)
                    .any(|c| c.text == "现在"),
            "xzdnhg 首选应为中文且前 10 候选包含『现在』，实际: {:?}",
            xzdnhg.candidates.iter().take(10).map(|c| &c.text).collect::<Vec<_>>()
        );

        // 「豪绅出了钱百姓才会出」不再依赖单句硬编码，仅靠无上文句首严格单位词抑制即排除「毫升」并稳进候选池交由端侧大模型优选
        let hs = engine.decode("haoshenchuleqianbaixingcaihuichu", AppScene::General, "");
        assert!(!hs.candidates[0].text.starts_with("毫升"));
        assert!(
            hs.candidates
                .iter()
                .any(|c| c.consumed_len == "haoshenchuleqianbaixingcaihuichu".len() && c.text == "豪绅出了钱百姓才会出"),
            "豪绅出了钱百姓才会出 应进入整句候选池: {:?}",
            hs.candidates.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
        );

        // 3) 即使个人词库已记住前缀「百姓的」（baixinde -> 百姓的），继续打 qian 首选仍必须是「百姓的钱」而非「百姓的前」
        for _ in 0..2 {
            engine.commit_candidate_ex("baixinde", "百姓的", None, true);
        }
        assert_eq!(
            engine.decode("baixindeqian", AppScene::General, "").candidates[0].text,
            "百姓的钱"
        );
    }

    #[test]
    fn test_colloquial_sile_degree_complement_and_sentence_initial_particles() {
        let engine = build_test_engine();

        // 1) 口语程度补语「[双字词] + 死了」不被模糊音（麻烦事了/圣骑士了/为去世了/高消失了/下认识了）或句首语气词（吗烦死了）反超
        for (py, expected) in [
            ("mafansile", "麻烦死了"),
            ("shengqisile", "生气死了"),
            ("xintengsile", "心疼死了"),
            ("weiqusile", "委屈死了"),
            ("gaoxiaosile", "搞笑死了"),
            ("mojisile", "磨叽死了"),
            ("xiarensile", "吓人死了"),
            ("gangasile", "尴尬死了"),
            ("kaixinsile", "开心死了"),
            ("nanshousile", "难受死了"),
            ("houhuisile", "后悔死了"),
            ("taoyansile", "讨厌死了"),
            ("zhaojisile", "着急死了"),
            ("haipasile", "害怕死了"),
            ("shufusile", "舒服死了"),
            ("gaoxingsile", "高兴死了"),
            ("xinkusile", "辛苦死了"),
            // 反向对照：精确输入的 *shile / 公司了 / 意思了 / 可撕实物 + 撕了 / 1+3 正常主谓句不受误伤
            ("mafanshi", "麻烦事"),
            ("mafanshile", "麻烦事了"),
            ("shengqishi", "圣骑士"),
            ("hetongshile", "和同事了"),
            ("bahetongsile", "把合同撕了"),
            ("bahaibaosile", "把海报撕了"),
            ("bafengmiansile", "把封面撕了"),
            ("baxinsile", "把信撕了"),
            ("jingongsile", "进公司了"),
            ("kaigongsile", "开公司了"),
            ("dagongsile", "大公司了"),
            ("youyisile", "有意思了"),
            ("meiyisile", "没意思了"),
            ("woleisile", "我累死了"),
            ("taqisile", "他气死了"),
            ("haobawolai", "好吧我来"),
            ("baixindeqian", "百姓的钱"),
        ] {
            let out = engine.decode(py, AppScene::Chat, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }

        // mafansile 候选前排不应被「吗烦死了」或模糊「麻烦事了」抢占
        let mf = engine.decode("mafansile", AppScene::Chat, "");
        assert_eq!(mf.candidates[0].text, "麻烦死了");
        assert!(
            !mf.candidates.iter().take(4).any(|c| c.text == "吗烦死了"),
            "句首语气词「吗」不应组成「吗烦死了」进入前排: {:?}",
            mf.candidates.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_payable_noun_collocations_and_aspect_modal_phrases() {
        let engine = build_test_engine();

        for (py, expected) in [
            ("weikuanfuleba", "尾款付了吧"),
            ("weikuanfule", "尾款付了"),
            ("weikuanjiaoleba", "尾款交了吧"),
            ("weikuantuileba", "尾款退了吧"),
            ("weikuan", "尾款"),
            ("weikuanshenmeshihoufu", "尾款什么时候付"),
            ("shoufufuleba", "首付付了吧"),
            ("huokuanfuleba", "货款付了吧"),
            ("fangzufuleba", "房租付了吧"),
            ("zhangdanfuleba", "账单付了吧"),
            ("xuefeijiaoleba", "学费交了吧"),
            ("yajintuileba", "押金退了吧"),
            ("tuikuandaoleba", "退款到了吧"),
            ("daikuanhuanleba", "贷款还了吧"),
            ("jiekuanhuanleba", "借款还了吧"),
            ("qiankuanhuanleba", "欠款还了吧"),
            ("qiankuan", "欠款"),
            ("quankuanmaileba", "全款买了吧"),
            ("shuidianfeijiaoleba", "水电费交了吧"),
            ("wuyefeijiaoleba", "物业费交了吧"),
            ("kuaidifeifuleba", "快递费付了吧"),
            // 反向对照：独立输入 fuleba 仍保持词库整词「服了吧」；合法跨音节词不受影响
            ("fuleba", "服了吧"),
            ("fangan", "方案"),
            ("dangan", "档案"),
            ("pingan", "平安"),
            ("weiku", "味苦"),
        ] {
            let out = engine.decode(py, AppScene::Chat, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }

        // 「尾款结了吧 / 余款结了吧」（借了 vs 结了同为词库合法动宾）稳进候选池交由端侧大模型裁决
        for (py, backup_want) in [
            ("weikuanjieleba", "尾款结了吧"),
            ("yukuanjieleba", "余款结了吧"),
        ] {
            let out = engine.decode(py, AppScene::Chat, "");
            assert!(
                out.candidates
                    .iter()
                    .any(|c| c.consumed_len == py.len() && c.text == backup_want),
                "{py} 应保留「{backup_want}」在整句候选池: {:?}",
                out.candidates.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
            );
        }

        // 上文已有「尾款」时，紧接着单独输入 `fuleba` 亦应直接联想「付了吧」
        let ctx_fuleba = engine.decode("fuleba", AppScene::Chat, "尾款");
        assert_eq!(ctx_fuleba.candidates[0].text, "付了吧");

        // weikuanfuleba 绝不应把 kuan 拆成 ku+an 拼出「味苦安抚了吧」
        let wk = engine.decode("weikuanfuleba", AppScene::Chat, "");
        assert!(
            !wk.candidates.iter().take(5).any(|c| c.text.contains("味苦")),
            "weikuanfuleba 不应出现跨音节错拆「味苦安抚了吧」: {:?}",
            wk.candidates.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
        );

        // P1 领头词保底验证：即使同音次优首词（如「矫情」对比「交情」、「定金」对比「订金」）落于第 2 位，
        // 其对应完整整句也必须进入 `[整句备选]` 候选池交给端侧大模型裁决
        for (py, backup_want) in [
            ("jiaoqingsile", "矫情死了"),
            ("dingjinfuleba", "定金付了吧"),
        ] {
            let dec = engine.decode(py, AppScene::General, "");
            assert!(
                dec.candidates
                    .iter()
                    .any(|c| c.consumed_len == py.len() && c.text == backup_want),
                "{py} 应保留次优高频首词整句「{backup_want}」进池: {:?}",
                dec.candidates
                    .iter()
                    .filter(|c| c.consumed_len == py.len())
                    .map(|c| &c.text)
                    .collect::<Vec<_>>()
            );
        }
    }

    /// 宾语提前（「尾款+结了」←「结款」）只认真正的动宾：拼起来碰巧是个词（「出好」「出神」）不算搭配证据，
    /// 否则「好深出了钱」「耗神出了钱」会比「豪绅出了钱」多出一截证据，模型也翻不回来
    #[test]
    fn test_fronted_object_evidence_needs_a_real_object() {
        let engine = build_test_engine();
        let evidence = |py: &str, text: &str| {
            let out = engine.decode(py, AppScene::Chat, "");
            let found = out.candidates.iter().find(|c| c.text == text);
            found.unwrap_or_else(|| panic!("{py} 的候选里没有「{text}」")).l1_colloc_bonus
        };
        for (py, text) in [("weikuanjieleba", "尾款结了吧"), ("yukuanjieleba", "余款结了吧"), ("fangzujiaole", "房租交了")] {
            let got = evidence(py, text);
            assert!(got >= 1.6, "「{text}」应有动宾搭配证据，实际 {got}");
        }
        let py = "haoshenchuleqian";
        let base = evidence(py, "豪绅出了钱");
        for text in ["好深出了钱", "耗神出了钱"] {
            let got = evidence(py, text);
            assert!((got - base).abs() < 0.01, "「{text}」的搭配证据 {got} 不该比「豪绅出了钱」的 {base} 多");
        }
    }

    /// 「得」读 de 时是补语标记，前后两个词不算隔着它搭配，否则「最新｜得｜信息」会凭推出来的搭配排到「最新的信息」前面；
    /// 读 dei 的「得」是情态词，照旧能连接（「私立｜得｜住校」）
    #[test]
    fn test_structural_particle_does_not_bridge_topic_and_predicate() {
        let engine = build_test_engine();
        let inferred = |context: &str, py: &str, text: &str| {
            let out = engine.decode(py, AppScene::General, context);
            let found = out.candidates.iter().find(|c| c.text == text);
            found.unwrap_or_else(|| panic!("{context}|{py} 的候选里没有「{text}」")).l1_inferred_colloc_bonus
        };
        for (context, py, want) in [
            ("", "nigenjuzuixindexinxi", "你根据最新的信息"),
            ("你根据最新", "dexinxi", "的信息"),
            ("先出一份详细", "dejihua", "的计划"),
        ] {
            let out = engine.decode(py, AppScene::General, context);
            assert_eq!(out.candidates[0].text, want, "{context}|{py}");
            assert_eq!(inferred(context, py, &want.replace('的', "得")), 0.0, "{context}|{py}");
        }
        assert!(inferred("", "silideizhuxiao", "私立得住校") > 3.0);
    }

    /// 打印常用输入的前 6 个候选（回归抽查用）：`cargo test -p ime-core dump_top_candidates -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_top_candidates() {
        let engine = build_test_engine();
        for py in [
            "xiazaideanjian", "xiazai", "keyiyouhuadedif", "keyiyouhuadedf", "dfang", "wmen", "zh", "zho", "zhonggu", "zhongguo",
            "nihao", "women", "xian", "fangan", "shi", "de", "jintiantianqibucuo", "wozaiyongrustxieapi",
            "api", "bug", "haode", "xiexie", "shima", "zenmeyang", "keyi", "nihaoa", "wobuzhidao",
        ] {
            let out = engine.decode(py, AppScene::General, "");
            let top: Vec<String> = out
                .candidates
                .iter()
                .take(6)
                .map(|c| {
                    let syl: Vec<&str> = c.syllable_spans.iter().map(|s| s.code_key.as_str()).collect();
                    format!("{}[{}]{}", c.text, syl.join("'"), c.tag)
                })
                .collect();
            println!("{py:<28} {}", top.join("  "));
        }
    }

    #[test]
    fn test_complete_two_syl_composition_and_separable_vo_generalization() {
        let engine = build_test_engine();
        // 1) 双音节完整输入不再被中低频 +1 字母补全（`我玩`/`塔外`/`塔湾`）或单字频率失真（`哇` 19× / `你` 7×）劫持
        for (py, expected) in [
            ("wowa", "我娃"),
            ("niwa", "你娃"),
            ("woqujieniwa", "我去接你娃"),
            ("wowazhenkeai", "我娃真可爱"),
            ("dabianxi", "大便稀"),
            ("nashishayingqide", "那是啥引起的"),
            ("jinxiawugeitaqinggejia", "今下午给他请个假"),
            ("qingyigejia", "请一个假"),
            ("xiuliangtianjia", "休两天假"),
            ("xiusantianjia", "休三天假"),
            ("qingsantianjia", "请三天假"),
            ("shuiyigejiao", "睡一个觉"),
            ("kaibantianhui", "开半天会"),
            ("pailebantiandui", "排了半天队"),
            ("lilegefa", "理了个发"),
            ("zhonggu", "中国"),
            ("youjia", "油价"),
            ("xuji", "续集"),
            ("lingxia", "零下"),
            ("renshe", "人设"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            let top = out
                .candidates
                .first()
                .map(|c| c.text.as_str())
                .unwrap_or("");
            assert_eq!(
                top,
                expected,
                "{py}: got {:?}",
                out.candidates
                    .iter()
                    .take(5)
                    .map(|c| (&c.text, &c.tag))
                    .collect::<Vec<_>>()
            );
        }

        // 2) `tawa` 不得被 `塔外`/`塔湾` 劫持，且前排直接展示精确双字组合
        let tawa = engine.decode("tawa", AppScene::General, "");
        let tawa_top3: Vec<&str> = tawa
            .candidates
            .iter()
            .take(3)
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            !tawa_top3.contains(&"塔外") && !tawa_top3.contains(&"塔湾"),
            "tawa should not be hijacked by incomplete-tail 塔外/塔湾: {tawa_top3:?}"
        );

        // 3) `niwa` 首选为「你娃」，同时保留「泥洼」在可见第 2 位
        let niwa = engine.decode("niwa", AppScene::General, "");
        let niwa_visible: Vec<&str> = niwa
            .candidates
            .iter()
            .filter(|c| c.tag != "[整句备选]")
            .take(4)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(niwa_visible[0], "你娃", "{niwa_visible:?}");
        assert!(
            niwa_visible.contains(&"泥洼"),
            "niwa should keep 泥洼 visible alongside 你娃: {niwa_visible:?}"
        );
    }

    #[test]
    fn test_qwerty_adjacent_key_typo_correction_and_zero_false_positives() {
        let mut engine = build_test_engine();

        // 1) 非法音节邻键误触（Class 1）：d/f、a/s、e/r、i/o、g/h、o/p、t/r 等邻键误触均可整句捞回
        for (py, expected) in [
            ("renfuomeishi", "人多没事"),
            ("renfuo", "人多"),
            ("wozairenfuomeishide", "我在人多没事的"),
            ("fiannao", "电脑"),
            ("nihso", "你好"),
            ("xirxie", "谢谢"),
            ("zhingguo", "中国"),
            ("zhonhguo", "中国"),
            ("weishrnme", "为什么"),
            ("xisnzai", "现在"),
            ("prngyou", "朋友"),
            ("mingtisn", "明天"),
            ("wosguibuzhao", "我睡不着"),
            ("jintianhso", "今天好"),
            ("buhso", "不好"),
            ("fuoshao", "多少"),
            ("siannao", "电脑"),
            ("mingrian", "明天"),
            ("chifanlr", "吃饭了"),
            ("gaosuwp", "告诉我"),
            ("kryi", "可以"),
            ("shangbsn", "上班"),
            ("niyso", "你要"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            let top = out
                .candidates
                .first()
                .map(|c| c.text.as_str())
                .unwrap_or("");
            assert_eq!(
                top,
                expected,
                "{py}: got {:?}",
                out.candidates
                    .iter()
                    .take(5)
                    .map(|c| (&c.text, &c.tag))
                    .collect::<Vec<_>>()
            );
        }

        // 2) 合法音节同行邻键误触（Class 2）：无合理精确词且目标为超高频多字词时捞回
        assert_eq!(
            engine.decode("womenfoushizhongguoren", AppScene::General, "").candidates[0].text,
            "我们都是中国人"
        );
        assert_eq!(
            engine.decode("meihuanxi", AppScene::General, "").candidates[0].text,
            "没关系"
        );

        // 3) 音节对齐：`renfuomeishi` 的预编辑音节应精确切成 ["ren", "fuo", "mei", "shi"]
        let rf = engine.decode("renfuomeishi", AppScene::General, "");
        let rf_codes: Vec<&str> = rf.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(rf_codes, vec!["ren", "fuo", "mei", "shi"]);
        assert!(rf.candidates[0].tag.starts_with("[纠错"));

        // 4) 零误伤保护：正常合法中文词、句尾未输完前缀、嵌入英文词、双字母简拼混输绝不被邻键纠错劫持
        for (py, expected) in [
            ("zhonghuo", "中火"),
            ("woxiguan", "我习惯"),
            ("jintianhenkeng", "今天很坑"),
            ("huangzhou", "黄州"),
            ("daimingxi", "带明细"),
            ("chadaoyeyingchains", "查岛夜鹰 chains"),
            ("gsdiannaohaogui", "公司电脑好贵"),
            ("ksdiannaohaogui", "开始电脑好贵"),
        ] {
            let top = engine.decode(py, AppScene::General, "").candidates[0].text.clone();
            assert_eq!(top, expected, "clean input {py} must not be hijacked");
        }
        let hs_top = engine.decode("hsdiannaohaogui", AppScene::General, "").candidates[0].text.clone();
        assert!(
            hs_top == "还是电脑好贵" || hs_top == "函数电脑好贵",
            "hsdiannaohaogui must decode hs as 2-char abbrev instead of 1-char adj typo, got {hs_top}"
        );
        let whs_top = engine.decode("womenhsqu", AppScene::General, "").candidates[0].text.clone();
        assert!(
            whs_top == "我们很少去" || whs_top == "我们还是去",
            "womenhsqu must decode hs as 2-char abbrev instead of 合区, got {whs_top}"
        );
        // 多字节 UTF-8 异常串输入安全：绝不越界切分 panic
        let utf8_safe = engine.decode("a人b中renfuo", AppScene::General, "");
        assert!(!utf8_safe.candidates.is_empty());
        let mid_zho = engine
            .decode("nanjinghangkonghangtiandaxuezho", AppScene::General, "")
            .candidates[0]
            .text
            .clone();
        assert!(
            mid_zho.ends_with('中'),
            "句尾未输完前缀 zho 应补全「中」，got {mid_zho}"
        );

        // 5) 关闭拼写纠错开关后，邻键纠错随之关闭
        engine.fuzzy_config.typo_correction = false;
        assert_ne!(
            engine.decode("renfuomeishi", AppScene::General, "").candidates[0].text,
            "人多没事"
        );
    }

    #[test]
    fn test_skip_adverbial_bigram_and_passive_subsegment_memory_calibration() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let mut engine = ImeCoreEngine::new(lexicon);

        // 1) 跨谓词前状语副词（`S + Adv + P`）二元统计搭配穿透与句末悬空系动词完整性：
        for (py, expected) in [
            ("weibuouerbushi", "胃部偶尔不适"),
            ("shentiouerbushi", "身体偶尔不适"),
            ("changweiouerbushi", "肠胃偶尔不适"),
            ("yanbuouerbushi", "眼部偶尔不适"),
            ("jingbuouerbushi", "颈部偶尔不适"),
            ("yaobuouerbushi", "腰部偶尔不适"),
            ("ouerbushi", "偶尔不适"),
            ("lveyoubushi", "略有不适"),
            ("shuimianyanzhongbuzu", "睡眠严重不足"),
            // 合法系动词句式零误伤：
            ("wodeyisibushi", "我的意思不是"),
            ("kenengbushi", "可能不是"),
            ("ouerbushihenhao", "偶尔不是很好"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "unexpected top for {py}");
        }

        // 2) 分步锁定前缀或点选句末音节时，同样能穿透中间状语「偶尔」将「不适」排在「不是」之前
        let mut pins = HashMap::new();
        pins.insert(0, (5, "胃部".to_string()));
        pins.insert(5, (9, "偶尔".to_string()));
        let pinned_out = engine.decode_with_pins("weibuouerbushi", AppScene::General, "", &pins);
        assert_eq!(pinned_out.candidates[0].text, "胃部偶尔不适");
        let seg_alts = engine.query_segment_alternatives_with_context(
            "weibuouerbushi",
            9,
            11,
            Some("偶尔"),
            Some(("胃部", Some("wei'bu"))),
        );
        assert_eq!(seg_alts[0].text, "不适");

        // 3) 模拟真实日常打字中用户曾多次按空格被动接受高频虚词「不是」或顺手点选过默认两段前缀「尾部偶尔」（`explicit_choice_count == 0`）：
        //    被动习惯与未改字的四字前缀不得在长句内部暴涨 4.5~16 分而压垮「胃部偶尔不适」或锁死旧分词！
        for _ in 0..8 {
            engine.commit_candidate_ex("bushi", "不是", None, false);
            engine.commit_candidate_ex("weibu", "尾部", None, false);
            engine.commit_candidate_ex("weibuouer", "尾部偶尔", None, false);
        }
        assert!(engine.user_dict.user_boost("bushi", "不是") >= 10.0);
        assert_eq!(engine.user_dict.explicit_choice_count("bushi", "不是"), 0);
        assert_eq!(engine.user_dict.explicit_choice_count("weibuouer", "尾部偶尔"), 0);
        let after_passive = engine.decode("weibuouerbushi", AppScene::General, "");
        assert_eq!(
            after_passive.candidates[0].text,
            "胃部偶尔不适",
            "passive spacebar/prefix commits of 不是/尾部偶尔 must not hijack multi-segment sentence"
        );
        // 4) 单输 `bushi` 即使前文末尾恰好是「偶尔」，仍保持默认词序「不是」第 1（不误触句末孤立系动词惩罚）
        let standalone_bushi = engine.decode("bushi", AppScene::General, "他偶尔");
        assert_eq!(standalone_bushi.candidates[0].text, "不是");
    }

    #[test]
    fn test_scope_adverb_bigram_bridging_and_context_tail_morpheme_guard() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).expect("load lexicon");
        let engine = ImeCoreEngine::new(lexicon);

        // 1) 范围/类同副词 `也/都` 跨分词粒度桥接：`啥+也行`、`啥+也不要`、`谁+也行`、`怎么+也行`
        for (ctx, py, expected) in [
            ("", "shayexing", "啥也行"),
            ("吃点什么", "shayexing", "啥也行"),
            // 上文「随便」末尾黏着语素「便」不得误触发古白话 `bg("便","杀")` 单字减免把首选带偏成「杀也行」
            ("随便", "shayexing", "啥也行"),
            ("", "shayebuyao", "啥也不要"),
            ("", "shuiyexing", "谁也行"),
            ("", "zenmeyexing", "怎么也行"),
            ("", "nayexing", "那也行"),
            ("", "shadouxing", "啥都行"),
            ("", "luodijigui", "落地机柜"),
            ("买个", "luodijigui", "落地机柜"),
            ("", "luodishugui", "落地书柜"),
            ("", "luodidianshigui", "落地电视柜"),
            // 把字句处置/致使构式句法约束与口语轻动词 `{弄, 搞} -> 整` 分布同义桥接：
            ("", "nibawozhenghutule", "你把我整糊涂了"),
            ("", "bawozhenghutule", "把我整糊涂了"),
            ("", "zhenghutule", "整糊涂了"),
            ("", "zhenghutu", "整糊涂"),
            ("", "nibawogaohutule", "你把我搞糊涂了"),
            ("", "nibawononghutule", "你把我弄糊涂了"),
            ("", "nibawozhengbuhuile", "你把我整不会了"),
            ("", "nibawozhengwuyule", "你把我整无语了"),
            ("", "nibawozhengxiaole", "你把我整笑了"),
            ("", "bawozhengmihule", "把我整迷糊了"),
            ("", "bashiqingzhengmingbaile", "把事情整明白了"),
            ("", "bayaoshizhengdiule", "把钥匙整丢了"),
            ("", "bashoujizhenghuaile", "把手机整坏了"),
            // 常规双字及物动词对照组零误伤：
            ("", "bashiqingzhengmingle", "把事情证明了"),
            ("", "batazhengfule", "把他征服了"),
            ("", "bafangjianzhengliyixia", "把房间整理一下"),
            // 二次全盘审计对抗边界用例（复数/泛指代词 NP、动量词/局数词 `*把`、未完结定语 `把*`、动词 `把握好`、跨上文 `把`）：
            ("", "nibawoliawangle", "你把我俩忘了"),
            ("", "batarendangshazi", "把他人当傻子"),
            ("", "shangbawojiuyingle", "上把我就赢了"),
            ("上把", "wojiuyingle", "我就赢了"),
            ("", "dayibawoxianzoule", "打一把我先走了"),
            ("打一把", "woxianzoule", "我先走了"),
            ("", "bazhegezhenxinhuashuole", "把这个真心话说了"),
            ("", "banidezhenxinhuashuole", "把你的真心话说了"),
            ("", "nibawohaofencun", "你把握好分寸"),
            ("老师把", "wozhenghutule", "我整糊涂了"),
        ] {
            let out = engine.decode(py, AppScene::General, ctx);
            assert_eq!(
                out.candidates[0].text, expected,
                "unexpected top candidate for ctx={ctx:?} py={py}"
            );
        }

        // 2) `shayexing` 经 `bg("啥","也")+bg("也","行")` 桥接、`luodijigui` 经右向中心语复合词 `落地柜` 缩合验证后，
        //    「傻也行」「杀也行」与音译人名拼凑项「罗迪机柜」「落第机柜」整句代价差均超过 4.5 nat，
        //    不应再混入整句备选池干扰端侧选词模型
        for ctx in ["", "吃点什么", "随便"] {
            let out = engine.decode("shayexing", AppScene::General, ctx);
            let full_texts: Vec<&str> = out
                .candidates
                .iter()
                .filter(|c| c.consumed_len == "shayexing".len())
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                !full_texts.contains(&"傻也行") && !full_texts.contains(&"杀也行"),
                "ctx={ctx:?}: implausible homophone leaked into full-length candidates: {full_texts:?}"
            );
        }
        for ctx in ["", "买个", "机房里放一个"] {
            let out = engine.decode("luodijigui", AppScene::General, ctx);
            let full_texts: Vec<&str> = out
                .candidates
                .iter()
                .filter(|c| c.consumed_len == "luodijigui".len())
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                !full_texts.contains(&"罗迪机柜") && !full_texts.contains(&"落第机柜"),
                "ctx={ctx:?}: transliterated name leaked into full-length candidates: {full_texts:?}"
            );
        }
    }

    #[test]
    fn test_arpa_paradigm_completion_and_regression_guards() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).expect("load lexicon");
        let engine = ImeCoreEngine::new(lexicon);

        // 1) 构建期 ARPA 补齐的「限定词 + 量词」范式空缺与量名搭配首选
        for (py, expected) in [
            ("zhedan", "这单"),
            ("nadan", "那单"),
            ("zhezhuo", "这桌"),
            ("zhece", "这册"),
            ("zhejuan", "这卷"),
            ("zhecan", "这餐"),
            ("zhedanshengyi", "这单生意"),
            ("nadanshengyi", "那单生意"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(
                out.candidates[0].text, expected,
                "unexpected top1 for {py}: {:?}",
                out.candidates.iter().take(5).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
            );
        }

        // `zhedai` 既有常用词「这代」保持首选，且前 3 候选中包含新补齐的「这袋」
        let zhedai = engine.decode("zhedai", AppScene::General, "");
        assert_eq!(zhedai.candidates[0].text, "这代");
        assert!(
            zhedai.candidates.iter().take(3).any(|c| c.text == "这袋"),
            "zhedai top3 should contain 这袋: {:?}",
            zhedai.candidates.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
        );

        // `zhedan` 前 4 候选包含数据驱动的 `[联想补全]`「这单生意」
        let zhedan = engine.decode("zhedan", AppScene::General, "");
        assert!(
            zhedan
                .candidates
                .iter()
                .take(4)
                .any(|c| c.text == "这单生意" && c.tag == "[联想补全]"),
            "zhedan top4 should contain [联想补全] 这单生意: {:?}",
            zhedan.candidates.iter().take(6).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
        );

        // 2) 同音既有词、动宾搭配与口语连词回归守卫
        for (py, expected) in [
            ("napiao", "拿票"),
            ("nabao", "拿包"),
            ("meipiao", "没票"),
            ("meitang", "没糖"),
            ("nadi", "拿地"),
            ("qunatang", "去拿糖"),
            ("naliang", "那辆"),
            ("naruguo", "那如果"),
            ("nadanshi", "那但是"),
            ("nabeishuigeiwo", "那杯水给我"),
            ("zhedunhenhaochi", "这顿很好吃"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(
                out.candidates[0].text, expected,
                "regression guard failed for {py}: {:?}",
                out.candidates.iter().take(5).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
            );
        }

        // 3) 泛化量词与常规词零误触发 `[联想补全]`
        for py in ["zhege", "nage", "meige", "yige", "nihao", "women", "jintian", "meidan"] {
            let out = engine.decode(py, AppScene::General, "");
            assert!(
                !out.candidates.iter().any(|c| c.tag == "[联想补全]"),
                "{py} should not emit [联想补全]: {:?}",
                out.candidates.iter().take(6).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
            );
            if py == "meidan" {
                assert!(
                    !out.candidates.iter().any(|c| c.text == "每单位"),
                    "meidan should not suggest 每单位"
                );
            }
        }

        // 4) 个人记忆与 `[联想补全]` 协同：
        // - 若用户将 `zhebi` 主动教会为「这笔」，晋升首选后应自然触发「这笔交易」；
        // - 若用户将 `zhedan` 主动教会为非量词「折单」，首选变更后不再残留「这单生意」。
        let mut engine_mem = engine;
        engine_mem.commit_candidate_ex("zhebi", "这笔", None, true);
        let zhebi = engine_mem.decode("zhebi", AppScene::General, "");
        assert_eq!(zhebi.candidates[0].text, "这笔");
        assert!(
            zhebi
                .candidates
                .iter()
                .take(4)
                .any(|c| c.text == "这笔交易" && c.tag == "[联想补全]"),
            "taught zhebi->这笔 should offer 这笔交易: {:?}",
            zhebi.candidates.iter().take(6).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
        );

        engine_mem.commit_candidate_ex("zhedan", "折单", None, true);
        let zhedan_taught = engine_mem.decode("zhedan", AppScene::General, "");
        assert_eq!(zhedan_taught.candidates[0].text, "折单");
        assert!(
            !zhedan_taught.candidates.iter().any(|c| c.tag == "[联想补全]"),
            "taught zhedan->折单 must not keep stale 这单生意 completion"
        );
    }

    #[test]
    fn test_shishenm_never_hijacked_or_mis_segmented_by_longer_user_phrase() {
        // 1) 音系切分器绝不能把 `shishenm` 撕成 `shi sh e n m` 或 `shi s he n m` 来硬凑 5 字
        assert_eq!(
            crate::pinyin::split_pinyin_into_k_cuts("shishenm", 5, true),
            None
        );
        assert_eq!(
            crate::pinyin::split_pinyin_into_k_cuts("shishenm", 3, true),
            Some(vec![3, 4, 1])
        );

        let mut engine = build_test_engine();
        // 模拟用户历史输入过更长短语（混拼/全拼/带助词）以及甚至尝试写入污染条目
        engine.commit_candidate_ex("shishenmede", "是什么的", None, true);
        engine.commit_candidate_ex("shishenmeyz", "是什么印章", None, true);
        engine.commit_candidate_ex("shishenmyz", "是什么印章", None, true);
        engine.commit_candidate_ex("shishenmeyinzhang", "是什么印章", None, true);
        engine.commit_candidate_ex("shishenm", "是什么印章", None, true);

        // 2) 输入 `shishenm`（尚未输入最后的 `e`）时：首选必须仍是「是什么」，
        //    音节栏必须是 `["shi", "shen", "m"]`，绝不出现 `shi sh e n m` 或「是什么印章」抢占首选
        let out = engine.decode("shishenm", AppScene::General, "");
        assert_eq!(out.candidates[0].text, "是什么");
        let syls: Vec<&str> = out.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(syls, vec!["shi", "shen", "m"]);
        assert!(
            !out.candidates.iter().take(5).any(|c| c.text == "是什么印章" || c.text == "是什么的"),
            "shishenm 不得被更长短语劫持: {:?}",
            out.candidates.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
        );

        // 3) 输入 3 字母简拼 `ssm` 时：首选仍为等长 3 字词（绝不被 5 字「是什么印章」抢占），音节栏保持 `["s", "s", "m"]`，
        //    5 字历史短语「是什么印章」仅以 `[记忆联想]` 温和排在次席
        let ssm = engine.decode("ssm", AppScene::General, "");
        assert_eq!(ssm.candidates[0].text.chars().count(), 3);
        assert_ne!(ssm.candidates[0].text, "是什么印章");
        let ssm_syls: Vec<&str> = ssm.candidates[0]
            .syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(ssm_syls, vec!["s", "s", "m"]);
        assert!(
            ssm.candidates
                .iter()
                .skip(1)
                .take(3)
                .any(|c| c.text == "是什么印章" && c.tag == "[记忆联想]"),
            "ssm 次席应温和提供 [记忆联想] 是什么印章: {:?}",
            ssm.candidates.iter().take(5).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_canonical_vo_head_morpheme_generalization_and_negation_noun_guard() {
        let engine = build_test_engine();

        // 1) 正序动宾中心语素泛化：句首与句中单字动词（补/付/交/退/免/扣/欠/省/垫）+ 未预组进词表/Bigram 的复合费用/票证卡名词
        for (py, expected) in [
            ("bukuaidifei", "补快递费"),
            ("buyunfei", "补运费"),
            ("bushouxufei", "补手续费"),
            ("budianfei", "补电费"),
            ("bufangzu", "补房租"),
            ("buxuefei", "补学费"),
            ("butingchefei", "补停车费"),
            ("buwuyefei", "补物业费"),
            ("bufapiao", "补发票"),
            ("bushenfenzheng", "补身份证"),
            ("buyinhangka", "补银行卡"),
            ("buchepiao", "补车票"),
            ("bujipiao", "补机票"),
            ("jiaokuaidifei", "交快递费"),
            ("fukuaidifei", "付快递费"),
            ("tuikuaidifei", "退快递费"),
            ("miankuaidifei", "免快递费"),
            ("koukuaidifei", "扣快递费"),
            ("qianwuyefei", "欠物业费"),
            ("shengyunfei", "省运费"),
            ("shengkuaidifei", "省快递费"),
            ("shengshouxufei", "省手续费"),
            ("diankuaidifei", "垫快递费"),
            ("dianyunfei", "垫运费"),
            ("dianfangzu", "垫房租"),
            ("baokuaidifei", "包快递费"),
            ("geiwobukuaidifei", "给我补快递费"),
            ("bangwobukuaidifei", "帮我补快递费"),
            ("xuyaobukuaidifei", "需要补快递费"),
            ("buyaobukuaidifei", "不要补快递费"),
            ("geiwofukuaidifei", "给我付快递费"),
            ("geiwotuikuaidifei", "给我退快递费"),
            // 2) 反向对照：合法「不 + 动词/形容词/副词」绝不被误伤
            ("bujiandan", "不简单"),
            ("bumianfei", "不免费"),
            ("butuifei", "不退费"),
            ("bujiaofei", "不交费"),
            ("bushoufei", "不收费"),
            ("bulangfei", "不浪费"),
            ("bukuaidi", "不快地"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }

        // 3) 句中存在融合短语竞争时（如 `给我叫` vs `给我+交`），目标正序动宾也必须进入整句候选池交由端侧大模型裁决
        let gwj = engine.decode("geiwojiaokuaidifei", AppScene::General, "");
        assert!(
            gwj.candidates
                .iter()
                .any(|c| c.consumed_len == "geiwojiaokuaidifei".len() && c.text == "给我交快递费"),
            "geiwojiaokuaidifei 应保留「给我交快递费」在整句候选池: {:?}",
            gwj.candidates
                .iter()
                .filter(|c| c.consumed_len == "geiwojiaokuaidifei".len())
                .map(|c| (&c.text, c.l1_cost))
                .collect::<Vec<_>>()
        );

        // 4) 高产界面/容器名词后缀（栏/框/窗/屏）泛化与副词/数词/颜色/词库整词保护
        for (py, expected) in [
            ("rizhilantaixiaole", "日志栏太小了"),
            ("rizhilan", "日志栏"),
            ("liaotianlantaixiaole", "聊天栏太小了"),
            ("shezhilantaixiaole", "设置栏太小了"),
            ("shaixuanlantaixiaole", "筛选栏太小了"),
            ("lishilantaixiaole", "历史栏太小了"),
            ("rizhikuangtaixiaole", "日志框太小了"),
            ("shaixuankuangtaixiaole", "筛选框太小了"),
            ("biaotikuangtaixiaole", "标题框太小了"),
            ("rizhichuangtaixiaole", "日志窗太小了"),
            ("yulanchuangtaixiaole", "预览窗太小了"),
            ("duihuachuangtaixiaole", "对话窗太小了"),
            // 反向对照：副词/数词/颜色/常规词组绝不被后缀规则误伤
            ("feichanglan", "非常懒"),
            ("tebielan", "特别懒"),
            ("youdianlan", "有点烂"),
            ("shizailan", "实在懒"),
            ("chaojilan", "超级懒"),
            ("tiankonglan", "天空蓝"),
            ("yuanfenglan", "远峰蓝"),
            ("shuangrenchuang", "双人床"),
            ("baowenping", "保温瓶"),
            ("ershiping", "二十瓶"),
            ("gongzuokuang", "工作狂"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }
        assert_ne!(
            engine.decode("henduoping", AppScene::General, "").candidates[0].text,
            "很多屏"
        );
    }

    #[test]
    fn test_preverb_conjunction_action_verb_resultative_complement() {
        let engine = build_test_engine();

        // 1) 「连词/体副词 + 统计验证动作动词 + 结果补语（好/完/好了/完了）」泛化（零硬编码动词表）
        for (py, expected) in [
            ("bingbianyihao", "并编译好"),
            ("bingbianyiwan", "并编译完"),
            ("bingbianyihaole", "并编译好了"),
            ("bingbianyiwanle", "并编译完了"),
            ("bingpeizhihao", "并配置好"),
            ("bingpeizhihaole", "并配置好了"),
            ("bingxiufuhao", "并修复好"),
            ("bingxiufuwanle", "并修复完了"),
            ("binganzhuanghao", "并安装好"),
            ("bingdabaohao", "并打包好"),
            ("bingzhenglihao", "并整理好"),
            ("bingchulihao", "并处理好"),
            ("bingtiaoshihao", "并调试好"),
            ("bingshezhihao", "并设置好"),
            ("bingbushuhao", "并部署好"),
            ("bingxiugaihao", "并修改好"),
            ("binggengxinhao", "并更新好"),
            ("bingbaocunhao", "并保存好"),
            ("bingtijiaowan", "并提交完"),
            ("bingtongbuhao", "并同步好"),
            ("bingyasuohao", "并压缩好"),
            ("bingjieyahao", "并解压好"),
            ("xianbianyihao", "先编译好"),
            ("xianbianyiwan", "先编译完"),
            ("gangbianyihao", "刚编译好"),
            ("yibianyihao", "已编译好"),
            ("yijingbianyihao", "已经编译好"),
            ("yijingxiugaibingbianyihaole", "已经修改并编译好了"),
            ("bianyihao", "编译好"),
            ("bianyiwanle", "编译完了"),
            // 2) 反向对照：介词「在…」、离合动宾/时间动词 +「晚了」、否定词「没…」、地名「西安」、以及词库整词绝不被误伤
            ("zaibaocundeshihou", "在保存的时候"),
            ("zaianzhuangwanyihou", "在安装完以后"),
            ("xiantianqi", "西安天气"),
            ("wobianyiyihou", "我编译以后"),
            ("meibaocunhao", "没保存好"),
            ("tachifanwanle", "他吃饭晚了"),
            ("douchifanwanle", "都吃饭晚了"),
            ("qichuangwanle", "起床晚了"),
            ("shuijiaowanle", "睡觉晚了"),
            ("huijiawanle", "回家晚了"),
            ("chufawanle", "出发晚了"),
            ("zaibianyi", "在编译"),
            ("zaigongzuo", "在工作"),
            ("bingbianbuwei", "病变部位"),
            ("bingbianzuzhi", "病变组织"),
            ("bingliediyi", "并列第一"),
            ("bingbufuhe", "并不符合"),
            ("bingbushi", "并不是"),
            ("bingmeiyou", "并没有"),
            ("tianqihao", "天气好"),
            ("xinqinghao", "心情好"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }
    }

    #[test]
    fn test_dual_class_ka_jianpin_and_two_hop_duration_vo() {
        let engine = build_test_engine();

        // 1) 「卡」兼属名词类后缀与口语状态谓词：无上文时 `tbka -> 特别卡`、`fcka -> 非常卡`，
        //    同时保留「同步卡」在全长候选中供上下文消歧（如「设备 + tbka」vs「电脑 + tbka」）
        let tbka = engine.decode("tbka", AppScene::General, "");
        assert_eq!(tbka.candidates[0].text, "特别卡");
        assert!(
            tbka.candidates.iter().any(|c| c.consumed_len == 4 && c.text == "同步卡"),
            "tbka 应同时召回「同步卡」供上下文消歧"
        );
        let tbka_pc = engine.decode("tbka", AppScene::General, "电脑");
        assert_eq!(tbka_pc.candidates[0].text, "特别卡");
        let tbka_dev = engine.decode("tbka", AppScene::General, "设备");
        assert_eq!(tbka_dev.candidates[0].text, "同步卡");
        assert!(
            tbka_dev.candidates.iter().any(|c| c.consumed_len == 4 && c.text == "特别卡"),
            "设备+tbka 也应保留「特别卡」在全长候选中"
        );

        let fcka = engine.decode("fcka", AppScene::General, "");
        assert_eq!(fcka.candidates[0].text, "非常卡");

        // 2) 成对语境歧义句（窗关了吗 vs 闯关了吗）均须同时召回进入全长候选池
        for ctx in ["出门前记得关窗，", "游戏里最后一关，你"] {
            let out = engine.decode("chuangguanlema", AppScene::General, ctx);
            let full: Vec<&str> = out
                .candidates
                .iter()
                .filter(|c| c.consumed_len == "chuangguanlema".len())
                .map(|c| c.text.as_str())
                .collect();
            assert!(full.contains(&"窗关了吗"), "ctx={ctx} full={full:?}");
            assert!(full.contains(&"闯关了吗"), "ctx={ctx} full={full:?}");
        }

        // 3) 2 段时量补语离合动宾（`V(了) + [数词/半(+个)] + [时量单位] + O`）与量词配对边界
        for (py, expected) in [
            ("youlebanxiaoshiyong", "游了半小时泳"),
            ("shuileliangxiaoshijiao", "睡了两小时觉"),
            ("kailebanxiaoshihui", "开了半小时会"),
            ("liaoleshifenzhongtian", "聊了十分钟天"),
            ("qingleyigeyuejia", "请了一个月假"),
            ("xiulebangeyuejia", "休了半个月假"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }
        assert!(crate::decoder::is_vo_duration_pair("半", "小时"));
        assert!(crate::decoder::is_vo_duration_pair("半个", "小时"));
        assert!(crate::decoder::is_vo_duration_pair("一个", "月"));
        assert!(crate::decoder::is_vo_duration_pair("一", "个月"));
        assert!(!crate::decoder::is_vo_duration_pair("一个", "个月"));
        assert!(!crate::decoder::is_vo_duration_pair("半个", "天"));
        assert!(!crate::decoder::is_vo_duration_pair("一个", "分钟"));

        // 4) 程度副词修饰「卡」不波及非副词或已带句尾助词/存现词的宿主（如 `很多/超过/挺好的/太好了/略有` 不得触发 +2.35）
        let ka_edge = crate::lattice::LatticeEdge {
            start: 0,
            end: 2,
            text: "卡".to_string(),
            code_key: "ka".to_string(),
            kind: crate::lattice::EdgeKind::ChineseChar,
            base_cost: 6.0,
            domain: ime_lexicon::DomainTag::General,
            syllable_count: 1,
            is_fuzzy: false,
            pronunciation_hint: None,
        };
        assert!(crate::decoder::word_pair_collocation_bonus("特别", &ka_edge) > 2.0);
        assert!(crate::decoder::word_pair_collocation_bonus("非常", &ka_edge) > 2.0);
        assert!(crate::decoder::word_pair_collocation_bonus("真的", &ka_edge) > 2.0);
        for non_mod in ["很多", "超过", "挺好的", "太好了", "略有", "太好", "最快"] {
            assert_eq!(
                crate::decoder::word_pair_collocation_bonus(non_mod, &ka_edge),
                0.0,
                "{non_mod}+卡 不应获得副词/后缀加成"
            );
        }

        // 5) 融合词「怎么改」与书面指代词「该 + 名词」（如「该地址」）边界：
        //    不得把「该地址」误拆成情态词「应该 + 地址」获得虚假间接搭配，且「怎么改 + 地址」与「怎么 + 改 + 地址」同享修改构式支撑。
        let kd = engine.decode("kuaidizenmegaidizhi", AppScene::General, "");
        assert_eq!(kd.candidates[0].text, "快递怎么改地址");
        if let Some(gai_dz) = kd.candidates.iter().find(|c| c.text == "快递怎么该地址") {
            assert_eq!(
                gai_dz.l1_inferred_colloc_bonus, 0.0,
                "书面指代词「该地址」不应拆作情态谓词获得间接搭配: {gai_dz:?}"
            );
        }

        // 6) 词库驱动的重叠复合词 / 尾词干回退验证（`0a3` + 晶格打捞 + `0c` 4字词首字修复）：
        //    - 句尾闭合：4 字高频复合词 + 内容单字后缀（如 `垃圾邮件+箱 ← 邮件箱`、`蓝牙耳机+盒 ← 耳机盒`、`蓝牙耳机+壳 ← 耳机壳`、
        //      `消息列表+页 ← 列表页`、`电脑散热+架 ← 散热架`、`垃圾回收+箱 ← 回收箱`）自动消除贪心吞并与孤立单字税，稳居首选；
        //    - 方位词闭合：`垃圾邮件箱里`、`蓝牙耳机盒里` 顺利进入候选池交由模型优选；
        //    - 句中/前缀反例：`垃圾邮件想删除`、`蓝牙耳机和手机`、`蓝牙耳机和充电宝`、`系统设置也可以`、`用户反馈去看看`、`趁现在 AI` 零误伤。
        for (py, expected) in [
            ("lajiyoujianxiang", "垃圾邮件箱"),
            ("dianziyoujianxiang", "电子邮件箱"),
            ("putongyoujianxiang", "普通邮件箱"),
            ("qiyeyoujianxiang", "企业邮件箱"),
            ("lajihuishouxiang", "垃圾回收箱"),
            ("lanyaerjihe", "蓝牙耳机盒"),
            ("wuxianerjihe", "无线耳机盒"),
            ("dianchichongdianhe", "电池充电盒"),
            ("xiaoxiliebiaoye", "消息列表页"),
            ("diannaosanrejia", "电脑散热架"),
            ("lanyaerjike", "蓝牙耳机壳"),
            // 句中与前缀反例必须零退化
            ("lajiyoujianxiangshanchu", "垃圾邮件想删除"),
            ("lanyaerjiheshouji", "蓝牙耳机和手机"),
            ("lanyaerjihechongdianbao", "蓝牙耳机和充电宝"),
            ("xitongshezhiyekeyi", "系统设置也可以"),
            ("yonghufankuiqukankan", "用户反馈去看看"),
            ("chenxianzaiai", "趁现在 AI"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }
        // `垃圾邮件箱里`、`蓝牙耳机盒里`、`系统设置页` 必须进入完整整句候选池（`consumed_len == py.len()`）供 L2 按语境优选
        for (py, target) in [
            ("lajiyoujianxiangli", "垃圾邮件箱里"),
            ("lanyaerjiheli", "蓝牙耳机盒里"),
            ("xitongshezhiye", "系统设置页"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            let full_pool: Vec<&str> = out
                .candidates
                .iter()
                .filter(|c| c.consumed_len == py.len())
                .take(8)
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                full_pool.contains(&target),
                "{py} 整句候选池应包含 {target}，实际: {full_pool:?}",
            );
        }
        // `0c` 不得对 4 字偏正复合词（如 `用户反馈`）拿首字 `用` 错配 `取用`
        let fk = engine.decode("yonghufankuiqu", AppScene::General, "");
        let qu_pos = fk.candidates.iter().position(|c| c.text == "用户反馈区");
        let take_pos = fk.candidates.iter().position(|c| c.text == "用户反馈取");
        assert!(
            qu_pos.is_some() && take_pos.is_none_or(|tp| qu_pos.unwrap() < tp),
            "用户反馈区 应排在 用户反馈取 之前: {:?}",
            fk.candidates.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
        );

        // 7) 仅写报告家族（`0a4` 封闭类时间限定词 `近些/前些` 约束 + 单字副词修饰 VO/动词 + 韵尾防窃取）
        //    与 `[2+2]` 缺失双字词（`在售/快消/场均/切碎`）及 `在+V` 入池平权回归断言
        for (py, expected) in [
            ("jinxiebaogao", "仅写报告"),
            ("jinxiedaima", "仅写代码"),
            ("jinxiewenzhang", "仅写文章"),
            ("jinxianshi", "仅显示"),
            ("jinkaoziji", "仅靠自己"),
            ("jinxienian", "近些年"),
            ("jinxietian", "近些天"),
            ("qianxietian", "前些天"),
            ("kuaixiao", "快消"),
            ("changjun", "场均"),
            ("qiesui", "切碎"),
            ("daquanzaishou", "大权在手"),
            ("meifan", "没饭"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            assert_eq!(out.candidates[0].text, expected, "{py}");
        }
        // `大陆在售`、`在售`、`项目在研`、`新药在研`、`仅收现金` 均须进入完整整句候选池供上下文/大模型优选
        for (py, target) in [
            ("daluzaishou", "大陆在售"),
            ("zaishou", "在售"),
            ("xiangmuzaiyan", "项目在研"),
            ("xinyaozaiyan", "新药在研"),
            ("jinshouxianjin", "仅收现金"),
        ] {
            let out = engine.decode(py, AppScene::General, "");
            let full_pool: Vec<&str> = out
                .candidates
                .iter()
                .filter(|c| c.consumed_len == py.len())
                .take(8)
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                full_pool.contains(&target),
                "{py} 整句候选池应包含 {target}，实际: {full_pool:?}",
            );
        }
        // 单字母简拼不得窃取全拼音节 `jin` 内部韵尾 `-n` 拼出 `几年发消息`
        let jf = engine.decode("jinfaxiaoxi", AppScene::General, "");
        assert!(
            !jf.candidates[0].text.starts_with("几年"),
            "jinfaxiaoxi 不应被韵尾简拼窃取为「几年…」，实际: {:?}",
            jf.candidates.iter().take(4).map(|c| &c.text).collect::<Vec<_>>()
        );
        // 九宫格异构评分池回归守卫：新修好的「带杯咖啡 / 取钱」与既有的「下班顺路买菜 / 明天下班顺路买菜 / 买了点猫粮」必须同时稳进前 8 评分池
        let empty = HashMap::new();
        for (digits, target) in [
            ("22649632423452334", "帮我带杯咖啡"),
            ("6343245293663787426", "没带卡怎么取钱"),
            ("9693663787426", "我怎么取钱"),
            ("942226748658624224", "下班顺路买菜"),
            ("64648426942226748658624224", "明天下班顺路买菜"),
            ("62453342662654264", "买了点猫粮"),
        ] {
            let out = engine.decode_t9_with_pins(digits, AppScene::General, "", &empty, &empty);
            let full_pool: Vec<&str> = out
                .candidates
                .iter()
                .filter(|c| c.consumed_len == digits.len())
                .take(8)
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                full_pool.contains(&target),
                "T9 {digits} 前 8 评分池应包含 {target}，实际: {full_pool:?}",
            );
        }
    }

    #[test]
    fn test_letters_in_front_of_a_pinned_word_always_decode() {
        let engine = build_test_engine();
        let none = HashMap::new();
        let all = |out: DecodeOutput| out.candidates.into_iter().map(|c| (c.text, c.final_score)).collect::<Vec<_>>();
        // d、w、zh 和锁定段开头正好拼成一个音节（dai、wo、zhao）
        for (input, digits, start, end, text) in [
            ("daini", "32464", 1, 3, "爱"),
            ("woni", "9664", 1, 2, "哦"),
            ("zhaoni", "942664", 2, 4, "奥"),
        ] {
            let pins = HashMap::from([(start, (end, text.to_string()))]);
            for t9 in [false, true] {
                let decode = |pins: &HashMap<usize, (usize, String)>| match t9 {
                    true => engine.decode_t9_with_pins(digits, AppScene::General, "", pins, &none),
                    false => engine.decode_with_pins(input, AppScene::General, "", pins),
                };
                let unpinned = all(decode(&none));
                let top = decode(&pins).candidates.into_iter().next().unwrap_or_else(|| panic!("{input} 锁定「{text}」后没有候选"));
                assert_eq!(top.consumed_len, input.len(), "{input}：{}", top.text);
                assert!(top.syllable_spans.iter().any(|s| s.start == start && s.text == text), "{input}：{:?}", top.syllable_spans);
                // 晶格图按输入缓存，补的边不能留在缓存里
                assert_eq!(all(decode(&none)), unpinned, "{input}");
            }
        }
    }

    #[test]
    fn test_pins_that_can_be_reached_leave_the_lattice_alone() {
        let engine = build_test_engine();
        let lattice = engine.get_or_build_lattice("womenquchifan".into());
        for pins in [
            HashMap::new(),
            HashMap::from([(5, (7, "去".to_string()))]),
            HashMap::from([(2, (5, "们".to_string())), (7, (13, "吃饭".to_string()))]),
        ] {
            let same = ImeCoreEngine::lattice_with_pins(lattice.clone(), &pins, |start, end| panic!("不该重建 {start}..{end}"));
            assert!(Arc::ptr_eq(&lattice, &same));
        }
    }
}
