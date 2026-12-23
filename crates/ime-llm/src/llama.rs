//! llama.cpp 后端：通过 `shim/ime_llm_shim.h` 定义的窄 C ABI 调用，Rust 一侧只持有一个不透明句柄。

use crate::backend::{BackendLimits, BatchItem, CancelFlag, DecodeOutcome, GenerateOptions, LmBackend};
use crate::scorer::LlmOptions;
use crate::LlmError;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::Arc;

/// 必须与 `ime_llm_shim.h` 中的 `IME_LLM_ABI_VERSION` 一致
const SHIM_ABI_VERSION: i32 = 6;

const FLAG_VERBOSE: u32 = 1;
const FLAG_NO_MMAP: u32 = 2;
const FLAG_REPACK: u32 = 4;

const DECODE_OK: i32 = 0;
const DECODE_NO_SLOT: i32 = 1;
const DECODE_ABORTED: i32 = 2;
const DECODE_BAD_INPUT: i32 = -1;
const ERR_ARGS: i32 = -100;

const GEN_ERR_ARGS: i32 = -100;
const GEN_ERR_EXCEPTION: i32 = -101;
const GEN_ERR_CONTEXT: i32 = -102;
const GEN_ERR_ABORTED: i32 = -103;
const GEN_ERR_OVERFLOW: i32 = -104;
const GEN_ERR_LORA: i32 = -105;
const GEN_ERR_DECODE: i32 = -106;

#[repr(C)]
struct RawHandle {
    _opaque: [u8; 0],
}

type AbortFn = unsafe extern "C" fn(user: *mut c_void) -> bool;

#[cfg(not(feature = "llama-dlopen"))]
mod sys {
    use super::{c_char, c_void, AbortFn, RawHandle};

    extern "C" {
        fn ime_llm_abi_version() -> i32;
        fn ime_llm_load(
            model_path: *const c_char,
            n_ctx: i32,
            n_threads: i32,
            n_gpu_layers: i32,
            n_seq_max: i32,
            n_outputs_max: i32,
            flags: u32,
            err: *mut c_char,
            err_cap: i32,
        ) -> *mut RawHandle;
        #[cfg(test)]
        pub(super) fn ime_llm_resolve_limits(n_ctx: i32, n_seq_max: *mut i32, n_outputs_max: *mut i32) -> i32;
        #[cfg(test)]
        pub(super) fn ime_llm_draft_advance(
            draft: *const i32,
            n_draft: i32,
            at: i32,
            token: i32,
            is_punct: i32,
        ) -> i32;
        fn ime_llm_free(h: *mut RawHandle);
        fn ime_llm_release_context(h: *mut RawHandle);
        fn ime_llm_restore_context(h: *mut RawHandle, err: *mut c_char, err_cap: i32) -> i32;
        #[cfg(test)]
        pub(super) fn ime_llm_context_released(h: *const RawHandle) -> i32;
        fn ime_llm_n_ctx(h: *const RawHandle) -> i32;
        fn ime_llm_n_batch(h: *const RawHandle) -> i32;
        fn ime_llm_n_seq_max(h: *const RawHandle) -> i32;
        fn ime_llm_n_seq_ids(h: *const RawHandle) -> i32;
        fn ime_llm_n_outputs_max(h: *const RawHandle) -> i32;
        fn ime_llm_set_abort_callback(h: *mut RawHandle, cb: Option<AbortFn>, user: *mut c_void);
        fn ime_llm_tokenize(h: *const RawHandle, text: *const c_char, text_len: i32, out: *mut i32, cap: i32) -> i32;
        fn ime_llm_kv_clear(h: *mut RawHandle);
        fn ime_llm_kv_seq_rm(h: *mut RawHandle, seq: i32, p0: i32, p1: i32) -> i32;
        fn ime_llm_kv_seq_cp(h: *mut RawHandle, src: i32, dst: i32, p0: i32, p1: i32);
        fn ime_llm_kv_seq_move(h: *mut RawHandle, src: i32, dst: i32) -> i32;
        fn ime_llm_decode(
            h: *mut RawHandle,
            tokens: *const i32,
            pos: *const i32,
            seq: *const i32,
            n_seq: *const i32,
            want: *const u8,
            n: i32,
        ) -> i32;
        fn ime_llm_logprobs(h: *mut RawHandle, batch_index: i32, targets: *const i32, n_targets: i32, out: *mut f64)
            -> i32;
        fn ime_llm_row_keep(h: *mut RawHandle, batch_index: i32, seq: i32) -> i32;
        fn ime_llm_row_logprobs(h: *const RawHandle, seq: i32, targets: *const i32, n_targets: i32, out: *mut f64)
            -> i32;
        fn ime_llm_generate(
            h: *mut RawHandle,
            fixed_prefix: *const c_char,
            fixed_prefix_len: i32,
            prompt: *const c_char,
            prompt_len: i32,
            draft: *const c_char,
            draft_len: i32,
            n_ctx: i32,
            max_tokens: i32,
            stop_str: *const c_char,
            lora_path: *const c_char,
            lora_scale: f32,
            out_utf8: *mut c_char,
            out_cap: i32,
            err: *mut c_char,
            err_cap: i32,
        ) -> i32;
        fn ime_llm_phys_footprint() -> u64;
    }

    pub(super) struct ShimApi;

    static INSTANCE: ShimApi = ShimApi;

    impl ShimApi {
        pub(super) fn get() -> Result<&'static Self, String> {
            Ok(&INSTANCE)
        }

        pub(super) unsafe fn abi_version(&self) -> i32 {
            unsafe { ime_llm_abi_version() }
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) unsafe fn load(
            &self,
            model_path: *const c_char,
            n_ctx: i32,
            n_threads: i32,
            n_gpu_layers: i32,
            n_seq_max: i32,
            n_outputs_max: i32,
            flags: u32,
            err: *mut c_char,
            err_cap: i32,
        ) -> *mut RawHandle {
            unsafe {
                ime_llm_load(
                    model_path,
                    n_ctx,
                    n_threads,
                    n_gpu_layers,
                    n_seq_max,
                    n_outputs_max,
                    flags,
                    err,
                    err_cap,
                )
            }
        }

        pub(super) unsafe fn free(&self, h: *mut RawHandle) {
            unsafe { ime_llm_free(h) }
        }

        pub(super) unsafe fn release_context(&self, h: *mut RawHandle) {
            unsafe { ime_llm_release_context(h) }
        }

        pub(super) unsafe fn restore_context(&self, h: *mut RawHandle, err: *mut c_char, err_cap: i32) -> i32 {
            unsafe { ime_llm_restore_context(h, err, err_cap) }
        }

        pub(super) unsafe fn n_ctx(&self, h: *const RawHandle) -> i32 {
            unsafe { ime_llm_n_ctx(h) }
        }

        pub(super) unsafe fn n_batch(&self, h: *const RawHandle) -> i32 {
            unsafe { ime_llm_n_batch(h) }
        }

        pub(super) unsafe fn n_seq_max(&self, h: *const RawHandle) -> i32 {
            unsafe { ime_llm_n_seq_max(h) }
        }

        pub(super) unsafe fn n_seq_ids(&self, h: *const RawHandle) -> i32 {
            unsafe { ime_llm_n_seq_ids(h) }
        }

        pub(super) unsafe fn n_outputs_max(&self, h: *const RawHandle) -> i32 {
            unsafe { ime_llm_n_outputs_max(h) }
        }

        pub(super) unsafe fn set_abort_callback(&self, h: *mut RawHandle, cb: Option<AbortFn>, user: *mut c_void) {
            unsafe { ime_llm_set_abort_callback(h, cb, user) }
        }

        pub(super) unsafe fn tokenize(
            &self,
            h: *const RawHandle,
            text: *const c_char,
            text_len: i32,
            out: *mut i32,
            cap: i32,
        ) -> i32 {
            unsafe { ime_llm_tokenize(h, text, text_len, out, cap) }
        }

        pub(super) unsafe fn kv_clear(&self, h: *mut RawHandle) {
            unsafe { ime_llm_kv_clear(h) }
        }

        pub(super) unsafe fn kv_seq_rm(&self, h: *mut RawHandle, seq: i32, p0: i32, p1: i32) -> i32 {
            unsafe { ime_llm_kv_seq_rm(h, seq, p0, p1) }
        }

        pub(super) unsafe fn kv_seq_cp(&self, h: *mut RawHandle, src: i32, dst: i32, p0: i32, p1: i32) {
            unsafe { ime_llm_kv_seq_cp(h, src, dst, p0, p1) }
        }

        pub(super) unsafe fn kv_seq_move(&self, h: *mut RawHandle, src: i32, dst: i32) -> i32 {
            unsafe { ime_llm_kv_seq_move(h, src, dst) }
        }

        pub(super) unsafe fn decode(
            &self,
            h: *mut RawHandle,
            tokens: *const i32,
            pos: *const i32,
            seq: *const i32,
            n_seq: *const i32,
            want: *const u8,
            n: i32,
        ) -> i32 {
            unsafe { ime_llm_decode(h, tokens, pos, seq, n_seq, want, n) }
        }

        pub(super) unsafe fn logprobs(
            &self,
            h: *mut RawHandle,
            batch_index: i32,
            targets: *const i32,
            n_targets: i32,
            out: *mut f64,
        ) -> i32 {
            unsafe { ime_llm_logprobs(h, batch_index, targets, n_targets, out) }
        }

        pub(super) unsafe fn row_keep(&self, h: *mut RawHandle, batch_index: i32, seq: i32) -> i32 {
            unsafe { ime_llm_row_keep(h, batch_index, seq) }
        }

        pub(super) unsafe fn row_logprobs(
            &self,
            h: *const RawHandle,
            seq: i32,
            targets: *const i32,
            n_targets: i32,
            out: *mut f64,
        ) -> i32 {
            unsafe { ime_llm_row_logprobs(h, seq, targets, n_targets, out) }
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) unsafe fn generate(
            &self,
            h: *mut RawHandle,
            fixed_prefix: *const c_char,
            fixed_prefix_len: i32,
            prompt: *const c_char,
            prompt_len: i32,
            draft: *const c_char,
            draft_len: i32,
            n_ctx: i32,
            max_tokens: i32,
            stop_str: *const c_char,
            lora_path: *const c_char,
            lora_scale: f32,
            out_utf8: *mut c_char,
            out_cap: i32,
            err: *mut c_char,
            err_cap: i32,
        ) -> i32 {
            unsafe {
                ime_llm_generate(
                    h, fixed_prefix, fixed_prefix_len, prompt, prompt_len, draft, draft_len, n_ctx, max_tokens, stop_str,
                    lora_path, lora_scale, out_utf8, out_cap, err, err_cap,
                )
            }
        }
    }

    pub(super) fn phys_footprint_bytes() -> Option<u64> {
        // SAFETY: 无参数、无前置条件的查询函数
        let bytes = unsafe { ime_llm_phys_footprint() };
        (bytes > 0).then_some(bytes)
    }
}

#[cfg(feature = "llama-dlopen")]
mod sys {
    use super::{c_char, c_void, AbortFn, CStr, RawHandle};
    use std::sync::OnceLock;

    const RTLD_LAZY: i32 = 0x1;
    const RTLD_LOCAL: i32 = 0x4;
    const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;

    extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    pub(super) struct ShimApi {
        abi_version_fn: unsafe extern "C" fn() -> i32,
        load_fn: unsafe extern "C" fn(
            *const c_char,
            i32,
            i32,
            i32,
            i32,
            i32,
            u32,
            *mut c_char,
            i32,
        ) -> *mut RawHandle,
        free_fn: unsafe extern "C" fn(*mut RawHandle),
        release_context_fn: unsafe extern "C" fn(*mut RawHandle),
        restore_context_fn: unsafe extern "C" fn(*mut RawHandle, *mut c_char, i32) -> i32,
        n_ctx_fn: unsafe extern "C" fn(*const RawHandle) -> i32,
        n_batch_fn: unsafe extern "C" fn(*const RawHandle) -> i32,
        n_seq_max_fn: unsafe extern "C" fn(*const RawHandle) -> i32,
        n_seq_ids_fn: unsafe extern "C" fn(*const RawHandle) -> i32,
        n_outputs_max_fn: unsafe extern "C" fn(*const RawHandle) -> i32,
        set_abort_callback_fn: unsafe extern "C" fn(*mut RawHandle, Option<AbortFn>, *mut c_void),
        tokenize_fn: unsafe extern "C" fn(*const RawHandle, *const c_char, i32, *mut i32, i32) -> i32,
        kv_clear_fn: unsafe extern "C" fn(*mut RawHandle),
        kv_seq_rm_fn: unsafe extern "C" fn(*mut RawHandle, i32, i32, i32) -> i32,
        kv_seq_cp_fn: unsafe extern "C" fn(*mut RawHandle, i32, i32, i32, i32),
        kv_seq_move_fn: unsafe extern "C" fn(*mut RawHandle, i32, i32) -> i32,
        decode_fn: unsafe extern "C" fn(
            *mut RawHandle,
            *const i32,
            *const i32,
            *const i32,
            *const i32,
            *const u8,
            i32,
        ) -> i32,
        logprobs_fn: unsafe extern "C" fn(*mut RawHandle, i32, *const i32, i32, *mut f64) -> i32,
        row_keep_fn: unsafe extern "C" fn(*mut RawHandle, i32, i32) -> i32,
        row_logprobs_fn: unsafe extern "C" fn(*const RawHandle, i32, *const i32, i32, *mut f64) -> i32,
        generate_fn: unsafe extern "C" fn(
            *mut RawHandle,
            *const c_char,
            i32,
            *const c_char,
            i32,
            *const c_char,
            i32,
            i32,
            i32,
            *const c_char,
            *const c_char,
            f32,
            *mut c_char,
            i32,
            *mut c_char,
            i32,
        ) -> i32,
    }

    unsafe impl Send for ShimApi {}
    unsafe impl Sync for ShimApi {}

    static LOADED: OnceLock<Result<ShimApi, String>> = OnceLock::new();

    unsafe fn lookup<T>(lib: *mut c_void, name: &'static CStr) -> Result<T, String> {
        let ptr = unsafe { dlsym(lib, name.as_ptr()) };
        if ptr.is_null() {
            return Err(format!("缺少符号 {}", name.to_string_lossy()));
        }
        debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
    }

    fn open_shim() -> Result<ShimApi, String> {
        // 1. 单元测试 / 评测宿主若已直接链接 AIPinyinAux，直接从进程符号表读取
        let lib = unsafe {
            let probe = dlsym(RTLD_DEFAULT, c"ime_llm_abi_version".as_ptr());
            if !probe.is_null() {
                RTLD_DEFAULT
            } else {
                let candidates = [
                    c"@rpath/AIPinyinAux.framework/AIPinyinAux",
                    c"@executable_path/../../Frameworks/AIPinyinAux.framework/AIPinyinAux",
                    c"@executable_path/Frameworks/AIPinyinAux.framework/AIPinyinAux",
                ];
                let mut handle = std::ptr::null_mut();
                for candidate in candidates {
                    handle = dlopen(candidate.as_ptr(), RTLD_LAZY | RTLD_LOCAL);
                    if !handle.is_null() {
                        break;
                    }
                }
                if handle.is_null() {
                    let err_ptr = dlerror();
                    let detail = if err_ptr.is_null() {
                        "找不到 AIPinyinAux.framework".to_string()
                    } else {
                        CStr::from_ptr(err_ptr).to_string_lossy().into_owned()
                    };
                    return Err(format!("无法加载本地模型运行库: {detail}"));
                }
                handle
            }
        };

        unsafe {
            Ok(ShimApi {
                abi_version_fn: lookup(lib, c"ime_llm_abi_version")?,
                load_fn: lookup(lib, c"ime_llm_load")?,
                free_fn: lookup(lib, c"ime_llm_free")?,
                release_context_fn: lookup(lib, c"ime_llm_release_context")?,
                restore_context_fn: lookup(lib, c"ime_llm_restore_context")?,
                n_ctx_fn: lookup(lib, c"ime_llm_n_ctx")?,
                n_batch_fn: lookup(lib, c"ime_llm_n_batch")?,
                n_seq_max_fn: lookup(lib, c"ime_llm_n_seq_max")?,
                n_seq_ids_fn: lookup(lib, c"ime_llm_n_seq_ids")?,
                n_outputs_max_fn: lookup(lib, c"ime_llm_n_outputs_max")?,
                set_abort_callback_fn: lookup(lib, c"ime_llm_set_abort_callback")?,
                tokenize_fn: lookup(lib, c"ime_llm_tokenize")?,
                kv_clear_fn: lookup(lib, c"ime_llm_kv_clear")?,
                kv_seq_rm_fn: lookup(lib, c"ime_llm_kv_seq_rm")?,
                kv_seq_cp_fn: lookup(lib, c"ime_llm_kv_seq_cp")?,
                kv_seq_move_fn: lookup(lib, c"ime_llm_kv_seq_move")?,
                decode_fn: lookup(lib, c"ime_llm_decode")?,
                logprobs_fn: lookup(lib, c"ime_llm_logprobs")?,
                row_keep_fn: lookup(lib, c"ime_llm_row_keep")?,
                row_logprobs_fn: lookup(lib, c"ime_llm_row_logprobs")?,
                generate_fn: lookup(lib, c"ime_llm_generate")?,
            })
        }
    }

    impl ShimApi {
        pub(super) fn get() -> Result<&'static Self, String> {
            LOADED.get_or_init(open_shim).as_ref().map_err(Clone::clone)
        }

        pub(super) unsafe fn abi_version(&self) -> i32 {
            unsafe { (self.abi_version_fn)() }
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) unsafe fn load(
            &self,
            model_path: *const c_char,
            n_ctx: i32,
            n_threads: i32,
            n_gpu_layers: i32,
            n_seq_max: i32,
            n_outputs_max: i32,
            flags: u32,
            err: *mut c_char,
            err_cap: i32,
        ) -> *mut RawHandle {
            unsafe {
                (self.load_fn)(
                    model_path,
                    n_ctx,
                    n_threads,
                    n_gpu_layers,
                    n_seq_max,
                    n_outputs_max,
                    flags,
                    err,
                    err_cap,
                )
            }
        }

        pub(super) unsafe fn free(&self, h: *mut RawHandle) {
            unsafe { (self.free_fn)(h) }
        }

        pub(super) unsafe fn release_context(&self, h: *mut RawHandle) {
            unsafe { (self.release_context_fn)(h) }
        }

        pub(super) unsafe fn restore_context(&self, h: *mut RawHandle, err: *mut c_char, err_cap: i32) -> i32 {
            unsafe { (self.restore_context_fn)(h, err, err_cap) }
        }

        pub(super) unsafe fn n_ctx(&self, h: *const RawHandle) -> i32 {
            unsafe { (self.n_ctx_fn)(h) }
        }

        pub(super) unsafe fn n_batch(&self, h: *const RawHandle) -> i32 {
            unsafe { (self.n_batch_fn)(h) }
        }

        pub(super) unsafe fn n_seq_max(&self, h: *const RawHandle) -> i32 {
            unsafe { (self.n_seq_max_fn)(h) }
        }

        pub(super) unsafe fn n_seq_ids(&self, h: *const RawHandle) -> i32 {
            unsafe { (self.n_seq_ids_fn)(h) }
        }

        pub(super) unsafe fn n_outputs_max(&self, h: *const RawHandle) -> i32 {
            unsafe { (self.n_outputs_max_fn)(h) }
        }

        pub(super) unsafe fn set_abort_callback(&self, h: *mut RawHandle, cb: Option<AbortFn>, user: *mut c_void) {
            unsafe { (self.set_abort_callback_fn)(h, cb, user) }
        }

        pub(super) unsafe fn tokenize(
            &self,
            h: *const RawHandle,
            text: *const c_char,
            text_len: i32,
            out: *mut i32,
            cap: i32,
        ) -> i32 {
            unsafe { (self.tokenize_fn)(h, text, text_len, out, cap) }
        }

        pub(super) unsafe fn kv_clear(&self, h: *mut RawHandle) {
            unsafe { (self.kv_clear_fn)(h) }
        }

        pub(super) unsafe fn kv_seq_rm(&self, h: *mut RawHandle, seq: i32, p0: i32, p1: i32) -> i32 {
            unsafe { (self.kv_seq_rm_fn)(h, seq, p0, p1) }
        }

        pub(super) unsafe fn kv_seq_cp(&self, h: *mut RawHandle, src: i32, dst: i32, p0: i32, p1: i32) {
            unsafe { (self.kv_seq_cp_fn)(h, src, dst, p0, p1) }
        }

        pub(super) unsafe fn kv_seq_move(&self, h: *mut RawHandle, src: i32, dst: i32) -> i32 {
            unsafe { (self.kv_seq_move_fn)(h, src, dst) }
        }

        pub(super) unsafe fn decode(
            &self,
            h: *mut RawHandle,
            tokens: *const i32,
            pos: *const i32,
            seq: *const i32,
            n_seq: *const i32,
            want: *const u8,
            n: i32,
        ) -> i32 {
            unsafe { (self.decode_fn)(h, tokens, pos, seq, n_seq, want, n) }
        }

        pub(super) unsafe fn logprobs(
            &self,
            h: *mut RawHandle,
            batch_index: i32,
            targets: *const i32,
            n_targets: i32,
            out: *mut f64,
        ) -> i32 {
            unsafe { (self.logprobs_fn)(h, batch_index, targets, n_targets, out) }
        }

        pub(super) unsafe fn row_keep(&self, h: *mut RawHandle, batch_index: i32, seq: i32) -> i32 {
            unsafe { (self.row_keep_fn)(h, batch_index, seq) }
        }

        pub(super) unsafe fn row_logprobs(
            &self,
            h: *const RawHandle,
            seq: i32,
            targets: *const i32,
            n_targets: i32,
            out: *mut f64,
        ) -> i32 {
            unsafe { (self.row_logprobs_fn)(h, seq, targets, n_targets, out) }
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) unsafe fn generate(
            &self,
            h: *mut RawHandle,
            fixed_prefix: *const c_char,
            fixed_prefix_len: i32,
            prompt: *const c_char,
            prompt_len: i32,
            draft: *const c_char,
            draft_len: i32,
            n_ctx: i32,
            max_tokens: i32,
            stop_str: *const c_char,
            lora_path: *const c_char,
            lora_scale: f32,
            out_utf8: *mut c_char,
            out_cap: i32,
            err: *mut c_char,
            err_cap: i32,
        ) -> i32 {
            unsafe {
                (self.generate_fn)(
                    h, fixed_prefix, fixed_prefix_len, prompt, prompt_len, draft, draft_len, n_ctx, max_tokens, stop_str,
                    lora_path, lora_scale, out_utf8, out_cap, err, err_cap,
                )
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(super) fn phys_footprint_bytes() -> Option<u64> {
        #[repr(C)]
        #[derive(Default)]
        struct TaskVmInfo {
            virtual_size: u64,
            region_count: i32,
            page_size: i32,
            resident_size: u64,
            resident_size_peak: u64,
            rest: [u64; 15],
            tail: [u64; 32],
        }
        const TASK_VM_INFO: i32 = 22;
        extern "C" {
            static mach_task_self_: u32;
            fn task_info(target_task: u32, flavor: i32, info_out: *mut TaskVmInfo, count: *mut u32) -> i32;
        }
        let mut info = TaskVmInfo::default();
        let mut count = (std::mem::size_of::<TaskVmInfo>() / std::mem::size_of::<i32>()) as u32;
        let kr = unsafe { task_info(mach_task_self_, TASK_VM_INFO, &mut info, &mut count) };
        if kr == 0 && count >= 38 {
            let bytes = info.rest[14];
            (bytes > 0).then_some(bytes)
        } else {
            None
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    pub(super) fn phys_footprint_bytes() -> Option<u64> {
        None
    }
}

pub(crate) fn phys_footprint_bytes() -> Option<u64> {
    sys::phys_footprint_bytes()
}

/// llama.cpp 计算过程中反复调用的中止回调。只做原子读取，不会恐慌。
unsafe extern "C" fn abort_trampoline(user: *mut c_void) -> bool {
    if user.is_null() {
        return false;
    }
    // SAFETY: `user` 是 `LlamaBackend::cancel` 持有的 `Arc<CancelFlag>` 的地址，
    // 在回调被撤销（`Drop` / 重新安装）之前一直有效
    let flag = unsafe { &*(user as *const CancelFlag) };
    flag.should_abort()
}

pub(crate) struct LlamaBackend {
    shim: &'static sys::ShimApi,
    handle: NonNull<RawHandle>,
    limits: BackendLimits,
    /// 中止回调读取的取消标记；必须活得比回调的注册更久
    cancel: Option<Arc<CancelFlag>>,
    buf_tokens: Vec<i32>,
    buf_pos: Vec<i32>,
    buf_seq: Vec<i32>,
    buf_n_seq: Vec<i32>,
    buf_want: Vec<u8>,
}

// SAFETY: 句柄只通过 `&mut self` 访问（外层有互斥锁），llama.cpp 的上下文可以在线程间移动；
// 中止回调读取的是原子变量
unsafe impl Send for LlamaBackend {}

impl LlamaBackend {
    pub fn load(model_path: &Path, options: &LlmOptions) -> Result<Self, LlmError> {
        let path_str = model_path
            .to_str()
            .ok_or_else(|| LlmError::Load(format!("模型路径不是合法的 UTF-8: {}", model_path.display())))?;
        if !model_path.is_file() {
            return Err(LlmError::Load(format!("模型文件不存在: {path_str}")));
        }
        let shim = sys::ShimApi::get().map_err(LlmError::Load)?;
        // SAFETY: 无参数的版本查询
        let abi = unsafe { shim.abi_version() };
        if abi != SHIM_ABI_VERSION {
            return Err(LlmError::Load(format!("垫片 ABI 版本不匹配：期望 {SHIM_ABI_VERSION}，实际 {abi}")));
        }
        let c_path = CString::new(path_str).map_err(|_| LlmError::Load("模型路径包含 NUL 字符".to_string()))?;

        let clamp = |v: u32| v.clamp(1, i32::MAX as u32) as i32;
        let mut flags = 0u32;
        if options.verbose {
            flags |= FLAG_VERBOSE;
        }
        if !options.use_mmap {
            flags |= FLAG_NO_MMAP;
        }
        if options.repack_weights {
            flags |= FLAG_REPACK;
        }
        let mut err = [0 as c_char; 512];
        // SAFETY: `c_path` 以 NUL 结尾；`err` 的容量如实传入，垫片保证写入以 NUL 结尾的字符串
        let raw = unsafe {
            shim.load(
                c_path.as_ptr(),
                clamp(options.context_size),
                options.threads.min(i32::MAX as u32) as i32,
                options.gpu_layers,
                clamp(options.max_parallel),
                clamp(options.max_outputs),
                flags,
                err.as_mut_ptr(),
                err.len() as i32,
            )
        };
        let Some(handle) = NonNull::new(raw) else {
            // SAFETY: 垫片写入的内容以 NUL 结尾；数组初始全 0，即使未写入也是合法的空串
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            return Err(LlmError::Load(if msg.is_empty() { "未知错误".to_string() } else { msg }));
        };
        // SAFETY: `handle` 刚由 `ime_llm_load` 返回，非空且有效
        let limits = unsafe {
            BackendLimits {
                n_ctx: shim.n_ctx(handle.as_ptr()).max(0) as usize,
                n_batch: shim.n_batch(handle.as_ptr()).max(0) as usize,
                n_seq_max: shim.n_seq_max(handle.as_ptr()).max(0) as usize,
                n_seq_ids: shim.n_seq_ids(handle.as_ptr()).max(0) as usize,
                n_outputs_max: shim.n_outputs_max(handle.as_ptr()).max(0) as usize,
            }
        };
        Ok(Self {
            shim,
            handle,
            limits,
            cancel: None,
            buf_tokens: Vec::new(),
            buf_pos: Vec::new(),
            buf_seq: Vec::new(),
            buf_n_seq: Vec::new(),
            buf_want: Vec::new(),
        })
    }
}

impl Drop for LlamaBackend {
    fn drop(&mut self) {
        // SAFETY: 句柄有效且此后不再使用；先撤销回调，再释放
        unsafe {
            self.shim.set_abort_callback(self.handle.as_ptr(), None, std::ptr::null_mut());
            self.shim.free(self.handle.as_ptr());
        }
    }
}

impl LmBackend for LlamaBackend {
    fn limits(&self) -> BackendLimits {
        self.limits
    }

    fn tokenize(&mut self, text: &str) -> Result<Vec<i32>, LlmError> {
        if text.len() > i32::MAX as usize / 2 {
            return Err(LlmError::Tokenize("文本过长".to_string()));
        }
        // token 数不会超过字节数；留一点余量，不够时按返回的所需数量重试一次
        let mut out = vec![0i32; text.len() + 8];
        for _ in 0..2 {
            // SAFETY: 指针与长度来自同一个切片 / Vec，垫片不会越界写
            let n = unsafe {
                self.shim.tokenize(
                    self.handle.as_ptr(),
                    text.as_ptr() as *const c_char,
                    text.len() as i32,
                    out.as_mut_ptr(),
                    out.len() as i32,
                )
            };
            if n >= 0 {
                out.truncate(n as usize);
                return Ok(out);
            }
            if n == i32::MIN {
                break;
            }
            out.resize(n.unsigned_abs() as usize, 0);
        }
        Err(LlmError::Tokenize("llama_tokenize 失败".to_string()))
    }

    fn kv_clear(&mut self) {
        // SAFETY: 句柄有效，独占访问
        unsafe { self.shim.kv_clear(self.handle.as_ptr()) }
    }

    fn kv_seq_rm(&mut self, seq: i32, p0: i32, p1: i32) -> bool {
        // SAFETY: 句柄有效，独占访问；越界的序列号由垫片拒绝
        unsafe { self.shim.kv_seq_rm(self.handle.as_ptr(), seq, p0, p1) != 0 }
    }

    fn kv_seq_cp(&mut self, src: i32, dst: i32, p0: i32, p1: i32) {
        // SAFETY: 同上
        unsafe { self.shim.kv_seq_cp(self.handle.as_ptr(), src, dst, p0, p1) }
    }

    fn kv_seq_move(&mut self, src: i32, dst: i32) -> Result<(), LlmError> {
        // SAFETY: 同上
        match unsafe { self.shim.kv_seq_move(self.handle.as_ptr(), src, dst) } {
            0 => Ok(()),
            r => Err(LlmError::Backend(format!("把序列 {src} 搬成 {dst} 失败，返回值 {r}"))),
        }
    }

    fn decode(&mut self, batch: &[BatchItem]) -> Result<DecodeOutcome, LlmError> {
        self.buf_tokens.clear();
        self.buf_pos.clear();
        self.buf_seq.clear();
        self.buf_n_seq.clear();
        self.buf_want.clear();
        for item in batch {
            self.buf_tokens.push(item.token);
            self.buf_pos.push(item.pos);
            self.buf_seq.push(item.seq);
            self.buf_n_seq.push(item.n_seq);
            self.buf_want.push(item.want_logits as u8);
        }
        // SAFETY: 五个数组长度都等于 `batch.len()`；垫片先做范围检查再交给 llama.cpp
        let r = unsafe {
            self.shim.decode(
                self.handle.as_ptr(),
                self.buf_tokens.as_ptr(),
                self.buf_pos.as_ptr(),
                self.buf_seq.as_ptr(),
                self.buf_n_seq.as_ptr(),
                self.buf_want.as_ptr(),
                batch.len().min(i32::MAX as usize) as i32,
            )
        };
        match r {
            DECODE_OK => Ok(DecodeOutcome::Ok),
            DECODE_NO_SLOT => Ok(DecodeOutcome::NoKvSlot),
            DECODE_ABORTED => Ok(DecodeOutcome::Aborted),
            DECODE_BAD_INPUT => Err(LlmError::Backend("llama_decode 拒绝了输入批（位置或序列号不一致）".to_string())),
            ERR_ARGS => Err(LlmError::Backend("解码批超出垫片层的容量检查".to_string())),
            other => Err(LlmError::Backend(format!("llama_decode 失败，返回值 {other}"))),
        }
    }

    fn logprobs(&mut self, batch_index: usize, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError> {
        if out.len() < targets.len() || batch_index > i32::MAX as usize || targets.len() > i32::MAX as usize {
            return Err(LlmError::Backend("logprobs 参数不合法".to_string()));
        }
        // SAFETY: `out` 至少能容纳 `targets.len()` 个元素；行号与 token 范围由垫片检查
        let r = unsafe {
            self.shim.logprobs(
                self.handle.as_ptr(),
                batch_index as i32,
                targets.as_ptr(),
                targets.len() as i32,
                out.as_mut_ptr(),
            )
        };
        if r == 0 {
            Ok(())
        } else {
            Err(LlmError::Backend(format!("读取第 {batch_index} 行 logits 失败，返回值 {r}")))
        }
    }

    fn keep_row(&mut self, batch_index: usize, seq: i32) -> Result<bool, LlmError> {
        let batch_index = batch_index.min(i32::MAX as usize) as i32;
        // SAFETY: 句柄有效，独占访问；行号和序列号由垫片检查
        match unsafe { self.shim.row_keep(self.handle.as_ptr(), batch_index, seq) } {
            0 => Ok(false),
            1 => Ok(true),
            r => Err(LlmError::Backend(format!("留下第 {batch_index} 行概率失败，返回值 {r}"))),
        }
    }

    fn row_logprobs(&mut self, seq: i32, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError> {
        if out.len() < targets.len() || targets.len() > i32::MAX as usize {
            return Err(LlmError::Backend("row_logprobs 参数不合法".to_string()));
        }
        let n = targets.len() as i32;
        // SAFETY: `out` 至少能容纳 `targets.len()` 个元素；序列号与 token 范围由垫片检查
        match unsafe { self.shim.row_logprobs(self.handle.as_ptr(), seq, targets.as_ptr(), n, out.as_mut_ptr()) } {
            0 => Ok(()),
            r => Err(LlmError::Backend(format!("读取序列 {seq} 留着的概率失败，返回值 {r}"))),
        }
    }

    fn install_cancel(&mut self, flag: Arc<CancelFlag>) {
        let user = Arc::as_ptr(&flag) as *mut c_void;
        // SAFETY: 句柄有效；`flag` 随后存入 `self.cancel`，生命周期覆盖回调的整个注册期
        unsafe { self.shim.set_abort_callback(self.handle.as_ptr(), Some(abort_trampoline), user) };
        // 旧标记在新回调生效之后才释放
        self.cancel = Some(flag);
    }

    fn release_context(&mut self) {
        // SAFETY: 句柄有效，独占访问；模型与中止回调的注册保持不变
        unsafe { self.shim.release_context(self.handle.as_ptr()) };
        // 批缓冲也一并还掉，下次 decode 时按需重新分配
        self.buf_tokens = Vec::new();
        self.buf_pos = Vec::new();
        self.buf_seq = Vec::new();
        self.buf_n_seq = Vec::new();
        self.buf_want = Vec::new();
    }

    fn restore_context(&mut self) -> Result<(), LlmError> {
        let mut err = [0 as c_char; 512];
        // SAFETY: 句柄有效，独占访问；`err` 的容量如实传入
        let r = unsafe { self.shim.restore_context(self.handle.as_ptr(), err.as_mut_ptr(), err.len() as i32) };
        if r == 0 {
            return Ok(());
        }
        // SAFETY: 垫片写入的内容以 NUL 结尾；数组初始全 0
        let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        Err(LlmError::Backend(if msg.is_empty() { format!("重建推理上下文失败，返回值 {r}") } else { msg }))
    }

    fn generate(&mut self, prompt: &str, options: &GenerateOptions) -> Result<String, LlmError> {
        let fixed_prefix = options.fixed_prefix.as_deref().unwrap_or("");
        let draft = options.draft.as_deref().unwrap_or("");
        let total_len = fixed_prefix.len() + prompt.len();
        if total_len == 0 || total_len.max(draft.len()) > i32::MAX as usize / 2 {
            return Err(LlmError::Backend("生成提示词为空或过长".to_string()));
        }
        let max_tokens = options.max_tokens.clamp(1, 1024) as i32;
        let n_ctx = options.context_size.min(2048) as i32;
        let c_stop = match options.stop.as_deref() {
            Some(s) if !s.is_empty() => {
                Some(CString::new(s).map_err(|_| LlmError::Backend("停止串包含 NUL 字符".to_string()))?)
            }
            _ => None,
        };
        let c_lora = match options.lora_path.as_deref() {
            Some(path) => {
                let s = path
                    .to_str()
                    .ok_or_else(|| LlmError::Backend(format!("LoRA 路径不是合法的 UTF-8: {}", path.display())))?;
                if s.is_empty() {
                    None
                } else {
                    Some(CString::new(s).map_err(|_| LlmError::Backend("LoRA 路径包含 NUL 字符".to_string()))?)
                }
            }
            None => None,
        };

        // 单个中文 token 最多约 6–12 字节；预留充裕输出缓冲（上限 32 KiB）
        let out_cap = ((max_tokens as usize) * 16 + 256).clamp(1024, 32 * 1024);
        let mut out_buf = vec![0u8; out_cap];
        let mut err_buf = [0 as c_char; 512];

        // 垫片会释放原打分上下文，批缓冲随之清空以释放内存
        self.buf_tokens = Vec::new();
        self.buf_pos = Vec::new();
        self.buf_seq = Vec::new();
        self.buf_n_seq = Vec::new();
        self.buf_want = Vec::new();

        // SAFETY: 所有指针与容量均在本次调用期间有效，垫片保证写入 NUL 结尾与合法 UTF-8 前缀
        let r = unsafe {
            self.shim.generate(
                self.handle.as_ptr(),
                fixed_prefix.as_ptr() as *const c_char,
                fixed_prefix.len() as i32,
                prompt.as_ptr() as *const c_char,
                prompt.len() as i32,
                draft.as_ptr() as *const c_char,
                draft.len() as i32,
                n_ctx,
                max_tokens,
                c_stop.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                c_lora.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                options.lora_scale,
                out_buf.as_mut_ptr() as *mut c_char,
                out_cap as i32,
                err_buf.as_mut_ptr(),
                err_buf.len() as i32,
            )
        };
        if r >= 0 {
            let written = (r as usize).min(out_cap.saturating_sub(1));
            let text = String::from_utf8_lossy(&out_buf[..written]).into_owned();
            return Ok(text);
        }
        // SAFETY: 垫片保证 err_buf 以 NUL 结尾
        let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }.to_string_lossy().into_owned();
        let detail = |fallback: &str| {
            if msg.is_empty() {
                fallback.to_string()
            } else {
                msg.clone()
            }
        };
        match r {
            GEN_ERR_ABORTED => Err(LlmError::Cancelled),
            GEN_ERR_OVERFLOW => Err(LlmError::ContextOverflow {
                needed: total_len,
                capacity: if n_ctx <= 0 { 768 } else { n_ctx as usize },
            }),
            GEN_ERR_LORA => Err(LlmError::Backend(format!("LoRA 适配器加载失败: {}", detail("未知错误")))),
            GEN_ERR_CONTEXT => Err(LlmError::Backend(format!("创建生成上下文失败: {}", detail("未知错误")))),
            GEN_ERR_DECODE => Err(LlmError::Backend(format!("生成解码失败: {}", detail("未知错误")))),
            GEN_ERR_ARGS => Err(LlmError::Backend(format!("生成参数非法: {}", detail("未知错误")))),
            GEN_ERR_EXCEPTION => Err(LlmError::Backend(format!("生成过程捕获异常: {}", detail("未知错误")))),
            other => Err(LlmError::Backend(format!("本地生成失败（{other}）: {}", detail("未知错误")))),
        }
    }
}

#[cfg(all(test, not(feature = "llama-dlopen")))]
impl LlamaBackend {
    fn context_released(&self) -> bool {
        // SAFETY: 句柄有效
        unsafe { sys::ime_llm_context_released(self.handle.as_ptr()) != 0 }
    }
}

#[cfg(all(test, not(feature = "llama-dlopen")))]
mod tests {
    use super::*;

    /// 垫片对（上下文长度，并行序列数，logits 行数）的收敛结果
    fn resolve(n_ctx: i32, n_seq_max: i32, n_outputs_max: i32) -> Option<(i32, i32)> {
        let (mut seq, mut outputs) = (n_seq_max, n_outputs_max);
        // SAFETY: 两个指针指向本函数栈上的有效整数
        let ok = unsafe { sys::ime_llm_resolve_limits(n_ctx, &mut seq, &mut outputs) };
        (ok == 1).then_some((seq, outputs))
    }

    /// llama.cpp 创建上下文时断言 `max(n_outputs_max, n_seq_max) <= n_outputs_max`，失败即 abort 整个进程：
    /// 垫片收敛后的参数必须对任何输入都满足 `n_seq_max <= n_outputs_max <= n_ctx`
    #[test]
    fn shim_limits_never_ask_for_more_sequences_than_outputs() {
        // 默认配置原样通过
        assert_eq!(resolve(256, 8, 8), Some((8, 8)));
        // 上下文比并行序列数还小：序列数跟着降下来（原先得到 n_seq_max 8、n_outputs_max 4，加载时进程中止）
        assert_eq!(resolve(4, 8, 8), Some((4, 4)));
        assert_eq!(resolve(1, 8, 1), Some((1, 1)));
        // logits 行数不小于并行序列数
        assert_eq!(resolve(256, 8, 1), Some((8, 8)));
        assert_eq!(resolve(256, 2, 5), Some((2, 5)));
        // 也不超过上下文长度
        assert_eq!(resolve(16, 4, 100), Some((4, 16)));
        // 序列号一共 256 个，解码最多用一半，另一半留给引擎占住算过的 token
        assert_eq!(resolve(4096, 1000, 8), Some((128, 128)));
        for n_ctx in [1, 2, 3, 4, 7, 8, 9, 63, 64, 256, 4096] {
            for n_seq in [1, 2, 7, 8, 9, 64, 1000, i32::MAX] {
                for n_out in [1, 2, 8, 9, 64, 1000, i32::MAX] {
                    let (seq, outputs) = resolve(n_ctx, n_seq, n_out).expect("参数合法");
                    assert!(1 <= seq && seq <= outputs && outputs <= n_ctx, "({n_ctx}, {n_seq}, {n_out}) -> ({seq}, {outputs})");
                    assert!(seq <= n_seq, "序列数只会被调小");
                }
            }
        }
        // 非正数参数被拒绝
        assert_eq!(resolve(0, 8, 8), None);
        assert_eq!(resolve(256, 0, 8), None);
        assert_eq!(resolve(256, 8, -1), None);
    }

    /// iOS 上引擎到动态框架里按名字找垫片的函数，链接器不知道有人要用它们：工程里没有逐个点名（`-u`）的会被去掉，
    /// 到了手机上 AI 就整个不可用
    #[test]
    fn the_ios_project_keeps_every_function_looked_up_by_name() {
        let project = concat!(env!("CARGO_MANIFEST_DIR"), "/../../platforms/ios/project.yml");
        let project = std::fs::read_to_string(project).expect("读 platforms/ios/project.yml");
        let names: Vec<&str> =
            include_str!("llama.rs").split("lookup(lib, c\"").skip(1).filter_map(|rest| rest.split('"').next()).collect();
        assert!(names.contains(&"ime_llm_decode") && names.contains(&"ime_llm_row_keep"), "{names:?}");
        let missing: Vec<&str> =
            names.into_iter().filter(|name| !project.contains(&format!("-u,_{name},"))).collect();
        assert!(missing.is_empty(), "platforms/ios/project.yml 的 OTHER_LDFLAGS 里没有 {missing:?}");
    }

    /// 草稿指针：模型依次写出 `written`（`true` 表示标点），返回每一步之后该猜草稿里的第几个
    fn follow_draft(draft: &[i32], written: &[(i32, bool)]) -> Vec<i32> {
        let mut at = 0;
        written
            .iter()
            .map(|&(token, punct)| {
                // SAFETY: 指针与长度来自同一个切片；函数不读别的内存
                at = unsafe { sys::ime_llm_draft_advance(draft.as_ptr(), draft.len() as i32, at, token, punct as i32) };
                at
            })
            .collect()
    }

    /// 语音整理的输出大多照抄原话，但会删口头禅、改标点、换错字：指针要跟得上，跟丢了也要能回来
    #[test]
    fn draft_pointer_follows_what_the_model_keeps_from_the_source() {
        const COMMA: i32 = 900;
        const PERIOD: i32 = 901;
        let word = |t: i32| (t, false);
        let mark = |t: i32| (t, true);
        // 逐字照抄：一直前进，抄完停在末尾
        assert_eq!(follow_draft(&[1, 2, COMMA, 3], &[word(1), word(2), mark(COMMA), word(3), word(4)]), [1, 2, 3, 4, 4]);
        // 删掉中间的「2 3」：从模型接着写的那个词后面继续
        assert_eq!(follow_draft(&[1, 2, 3, 4, 5], &[word(1), word(4), word(5)]), [1, 4, 5]);
        // 模型加了一个标点：原地不动。后面 3 个词以外正好有逗号，也不能跳过去
        assert_eq!(follow_draft(&[1, 2, 3, COMMA, 4], &[word(1), mark(COMMA), word(2)]), [1, 1, 2]);
        // 逗号换成句号：下一个词对上以后接着走
        assert_eq!(follow_draft(&[1, COMMA, 2, 3], &[word(1), mark(PERIOD), word(2), word(3)]), [1, 1, 3, 4]);
        // 换了一个字（草稿里没有）：同样是下一个字对上
        assert_eq!(follow_draft(&[1, 2, 3, 4], &[word(1), word(77), word(3), word(4)]), [1, 1, 3, 4]);
        // 只往后找 12 个：更远的同一个词多半是巧合
        let mut far: Vec<i32> = (0..20).collect();
        assert_eq!(follow_draft(&far, &[word(12)]), [13]);
        assert_eq!(follow_draft(&far, &[word(13)]), [0]);
        far.clear();
        // 没有草稿、位置越界：不再猜
        assert_eq!(follow_draft(&far, &[word(1)]), [0]);
        // SAFETY: 长度与切片一致
        assert_eq!(unsafe { sys::ime_llm_draft_advance([1, 2].as_ptr(), 2, -1, 1, 0) }, 2);
        assert_eq!(unsafe { sys::ime_llm_draft_advance(std::ptr::null(), 2, 0, 1, 0) }, 2);
    }

    /// 像 llama.cpp 那样问一次中止回调；传的地址与 `install_cancel` 注册回调时相同
    fn ask_abort(flag: &Arc<CancelFlag>) -> bool {
        // SAFETY: 指针指向 `flag` 持有的 `CancelFlag`，调用期间一直有效
        unsafe { abort_trampoline(Arc::as_ptr(flag) as *mut c_void) }
    }

    /// llama.cpp 计算中途反复调用的中止回调只看 `should_abort`，不看 `is_cancelled`：已取消的请求在不可中止区段
    /// （公共前缀的每一块）里照常算完，离开区段后才中止。引擎与假后端的测试都不经过这个回调，
    /// 所以在这里直接调用它（不需要模型）
    #[test]
    fn abort_trampoline_aborts_only_when_should_abort_says_so() {
        let flag = Arc::new(CancelFlag::new());
        flag.begin(flag.ticket());
        assert!(!ask_abort(&flag), "没有被取消的请求不中止");

        // 请求被取消，但在不可中止区段里：这一块照常算完
        flag.cancel();
        flag.set_shielded(true);
        assert!(flag.is_cancelled());
        assert!(!ask_abort(&flag), "不可中止区段里即使已被取消也不中止");
        // 离开区段：同一个取消让计算中止
        flag.set_shielded(false);
        assert!(ask_abort(&flag), "不可中止区段外，已被取消的请求应当中止");

        // `user` 是空指针（`install_cancel` 不会这样注册，回调里是防御性的判空）：不中止
        // SAFETY: 回调先判空，空指针不会被解引用
        assert!(!unsafe { abort_trampoline(std::ptr::null_mut()) }, "空指针不中止");
    }

    /// 释放 / 重建上下文的垫片状态（需要真实模型，默认跳过）：释放后 KV 操作是无操作，decode 自动重建
    #[test]
    fn release_and_restore_context_round_trip() {
        let Some(path) = std::env::var_os("IME_LLM_TEST_MODEL").filter(|p| !p.is_empty()) else {
            eprintln!("跳过模型测试：未设置 IME_LLM_TEST_MODEL");
            return;
        };
        let mut backend = LlamaBackend::load(Path::new(&path), &LlmOptions::default()).expect("加载模型");
        assert!(!backend.context_released());
        backend.release_context();
        assert!(backend.context_released());
        backend.release_context(); // 重复释放无害
        // 释放后 KV 操作不崩溃：缓存本来就是空的
        backend.kv_clear();
        assert!(backend.kv_seq_rm(0, 0, -1));
        backend.kv_seq_cp(0, 1, 0, -1);
        backend.restore_context().expect("重建上下文");
        assert!(!backend.context_released());
        backend.restore_context().expect("已存在时直接成功");

        // decode 自动重建
        backend.release_context();
        let tokens = backend.tokenize("你好").unwrap();
        assert!(!tokens.is_empty());
        let batch: Vec<BatchItem> = tokens
            .iter()
            .enumerate()
            .map(|(i, &t)| BatchItem { token: t, pos: i as i32, seq: 0, n_seq: 1, want_logits: i + 1 == tokens.len() })
            .collect();
        assert_eq!(backend.decode(&batch).unwrap(), DecodeOutcome::Ok);
        assert!(!backend.context_released());
    }

    /// 几个序列共用的 token：只算一次，和各算各的分数相同；这一批被中止时，每个序列都要退回原来的位置
    /// （llama.cpp 只替其中一个序列撤，其余由垫片撤；没撤干净的话，再算同一批会因为位置不连续被拒绝）
    #[test]
    fn shared_tokens_score_the_same_and_roll_back_with_real_model() {
        let Some(path) = std::env::var_os("IME_LLM_TEST_MODEL").filter(|p| !p.is_empty()) else {
            eprintln!("跳过模型测试：未设置 IME_LLM_TEST_MODEL");
            return;
        };
        let mut backend = LlamaBackend::load(Path::new(&path), &LlmOptions::default()).expect("加载模型");
        let flag = Arc::new(CancelFlag::new());
        backend.install_cancel(Arc::clone(&flag));
        flag.begin(flag.ticket());

        let text = backend.tokenize("今天天气不错").unwrap();
        let next = backend.tokenize("，我们一起去公园").unwrap();
        assert!(text.len() >= 2 && next.len() >= 3, "{text:?} {next:?}");
        let item = |token, pos: usize, seq, n_seq| BatchItem { token, pos: pos as i32, seq, n_seq, want_logits: true };
        let last = text.len() - 1;
        let prefix: Vec<BatchItem> = (0..last).map(|i| item(text[i], i, 0, 1)).collect();
        // 三个序列共用一个 token，再分成 0 和 1、2 两支
        let shared = [item(text[last], last, 0, 3), item(next[0], last + 1, 0, 1), item(next[1], last + 1, 1, 2)];
        // 同样的内容，每个序列各算各的
        let separate: Vec<BatchItem> = (0..3)
            .flat_map(|s| [item(text[last], last, s, 1), item(next[usize::from(s > 0)], last + 1, s, 1)])
            .collect();
        let start = |backend: &mut LlamaBackend| {
            backend.kv_clear();
            assert_eq!(backend.decode(&prefix).unwrap(), DecodeOutcome::Ok);
            backend.kv_seq_cp(0, 1, -1, -1);
            backend.kv_seq_cp(0, 2, -1, -1);
        };

        start(&mut backend);
        flag.cancel();
        assert_eq!(backend.decode(&shared).unwrap(), DecodeOutcome::Aborted);
        flag.begin(flag.ticket());
        assert_eq!(backend.decode(&shared).unwrap(), DecodeOutcome::Ok, "中止的那一批没有撤干净");
        let (mut merged, mut alone) = ([0.0], [0.0]);
        let mut lines = Vec::new();
        for (row, separate_row) in [(0, 0), (1, 1), (2, 3)] {
            backend.logprobs(row, &[next[2]], &mut merged).unwrap();
            lines.push((separate_row, merged[0]));
        }
        start(&mut backend);
        assert_eq!(backend.decode(&separate).unwrap(), DecodeOutcome::Ok);
        for (row, merged) in lines {
            backend.logprobs(row, &[next[2]], &mut alone).unwrap();
            assert!((alone[0] - merged).abs() < 1.0, "第 {row} 行：各算各的 {}，共用 {merged}", alone[0]);
        }
        // 至少属于一个序列，也不能超出序列数上限
        let limit = backend.limits().n_seq_max as i32;
        assert!(backend.decode(&[item(next[0], last + 2, 0, 0)]).is_err());
        assert!(backend.decode(&[item(next[0], last + 2, 1, limit)]).is_err());
    }

    /// 引擎把算过的 token 一个一个分开留着（[`crate::tree`]）：留着的概率和现读的一样；搬到最前面再拼回去，
    /// 接着算出来的和没搬过时逐位相同（需设置 IME_LLM_TEST_MODEL）
    #[test]
    fn kept_rows_and_moved_cells_score_the_same_with_real_model() {
        let Some(path) = std::env::var_os("IME_LLM_TEST_MODEL").filter(|p| !p.is_empty()) else {
            eprintln!("跳过模型测试：未设置 IME_LLM_TEST_MODEL");
            return;
        };
        let mut backend = LlamaBackend::load(Path::new(&path), &LlmOptions::default()).expect("加载模型");
        let text = backend.tokenize("今天天气不错，我们一起去公园").unwrap();
        let (&next, text) = text.split_last().unwrap();
        let n = text.len() as i32;
        let limits = backend.limits();
        assert!(n >= 6 && limits.n_seq_ids as i32 > 100 + 2 * n, "{text:?} {limits:?}");
        let targets = [next, text[0], text[1], text[2]];
        let read = |out: Result<(), LlmError>, values: [f64; 4]| out.map(|()| values);
        let row = |backend: &mut LlamaBackend, row: usize| {
            let mut out = [0.0; 4];
            read(backend.logprobs(row, &targets, &mut out), out)
        };
        let kept = |backend: &mut LlamaBackend, seq: i32| {
            let mut out = [0.0; 4];
            read(backend.row_logprobs(seq, &targets, &mut out), out)
        };
        let item = |token, pos, seq, want_logits| BatchItem { token, pos, seq, n_seq: 1, want_logits };

        // 单元 0、1、2 先占着，这句话从单元 3 起；只要最后四个 token 之后的概率
        backend.decode(&[item(next, 0, 1, true), item(next, 1, 1, true), item(next, 2, 1, true)]).unwrap();
        let batch: Vec<BatchItem> = (0..n).map(|i| item(text[i as usize], i, 0, i >= n - 4)).collect();
        backend.decode(&batch).unwrap();
        let mut worst = 0.0f64;
        for i in 0..n {
            backend.kv_seq_cp(0, 100 + i, i, i + 1);
            if i < n - 4 {
                assert!(backend.keep_row(i as usize, 100 + i).is_err(), "没有请求 logits 的行");
                continue;
            }
            let fresh = row(&mut backend, i as usize).unwrap();
            assert!(backend.keep_row(i as usize, 100 + i).unwrap(), "这个模型留不了概率");
            for (a, b) in fresh.iter().zip(kept(&mut backend, 100 + i).unwrap()) {
                worst = worst.max((a - b).abs());
            }
        }
        println!("[rows] 留着的和现读的概率最大相差 {worst:e} nat");
        assert!(worst < 0.05, "{worst}");
        backend.decode(&[item(next, n, 0, true)]).unwrap();
        let in_place = row(&mut backend, 0).unwrap();
        let last_row = kept(&mut backend, 100 + n - 1).unwrap();

        // 前三个单元空出来，这句话挨个搬过去，再拼回序列 0 接着算
        backend.kv_seq_rm(0, -1, -1);
        backend.kv_seq_rm(1, -1, -1);
        for i in 0..n {
            backend.kv_seq_move(100 + i, 100 + n + i).unwrap();
            backend.kv_seq_cp(100 + n + i, 0, -1, -1);
            backend.kv_seq_rm(0, -1, -1);
        }
        assert_eq!(kept(&mut backend, 100 + 2 * n - 1).unwrap(), last_row, "概率没有跟着走");
        for i in 0..n {
            backend.kv_seq_cp(100 + n + i, 0, -1, -1);
        }
        backend.decode(&[item(next, n, 0, true)]).unwrap();
        assert_eq!(row(&mut backend, 0).unwrap(), in_place, "搬过之后接着算，结果变了");

        // 参数不对、没留过、释放之后：报错，不给出一个数
        for (src, dst) in [(0, 200), (200, 0), (200, 200), (200, limits.n_seq_ids as i32), (-1, 200)] {
            assert!(backend.kv_seq_move(src, dst).is_err(), "{src} → {dst}");
        }
        assert!(kept(&mut backend, 99).is_err() && kept(&mut backend, -1).is_err());
        assert!(backend.keep_row(0, limits.n_seq_ids as i32).is_err() && backend.keep_row(1, 100).is_err());
        backend.release_context();
        assert!(kept(&mut backend, 100 + n).is_err());
        assert!(backend.keep_row(0, 100).is_err() && backend.kv_seq_move(100 + n, 100).is_err());
    }

    /// 真实模型生成 + 打分上下文自动恢复验证（需设置 IME_LLM_TEST_MODEL）
    #[test]
    fn generate_round_trip_and_scoring_recovery_with_real_model() {
        use crate::LlmScorer;
        let Some(path) = std::env::var_os("IME_LLM_TEST_MODEL").filter(|p| !p.is_empty()) else {
            eprintln!("跳过模型生成测试：未设置 IME_LLM_TEST_MODEL");
            return;
        };
        let scorer = LlmScorer::load(Path::new(&path), LlmOptions::default()).expect("加载模型");
        let cands = ["誓言", "食盐", "试验"];
        let scores_before = scorer.score("我对天发誓这是我的", &cands).expect("生成前打分");

        let prompt = "<|im_start|>system\n你是中文语音文本整理器，只输出整理后的文本。<|im_end|>\n\
                      <|im_start|>user\n原文：嗯那个我明天下午三点到公司<|im_end|>\n\
                      <|im_start|>assistant\n";
        let opts = GenerateOptions {
            context_size: 512,
            max_tokens: 48,
            stop: Some("<|im_end|>".to_string()),
            ..GenerateOptions::default()
        };
        let out = scorer.generate(prompt, &opts).expect("本地文本生成");
        assert!(!out.trim().is_empty(), "生成结果不应为空");

        // 不存在的 LoRA 路径应返回错误且不污染模型状态
        let bad_lora_opts = GenerateOptions {
            lora_path: Some("/nonexistent/voice-polish-lora.gguf".into()),
            ..opts.clone()
        };
        assert!(scorer.generate(prompt, &bad_lora_opts).is_err());

        // 固定开头留着复用：第一次（现算）、第二次（复用）、只准备过再用、被打分打断后重算，结果都一样
        let (head, tail) = prompt.split_at(prompt.find("原文：").unwrap());
        let kept = GenerateOptions { fixed_prefix: Some(head.to_string()), ..opts.clone() };
        let first = scorer.generate(tail, &kept).expect("固定开头现算");
        assert!(!first.trim().is_empty());
        assert_eq!(scorer.generate(tail, &kept).expect("复用固定开头"), first);
        scorer.release_context();
        assert_eq!(scorer.generate("", &kept).expect("只准备固定开头"), "");
        assert_eq!(scorer.generate(tail, &kept).expect("准备好之后再生成"), first);
        scorer.score("我对天发誓这是我的", &cands).expect("留着生成会话时打分");
        assert_eq!(scorer.generate(tail, &kept).expect("打分之后重建"), first);
        let other = GenerateOptions { fixed_prefix: Some(head.replace("整理", "校对")), ..opts.clone() };
        assert!(!scorer.generate(tail, &other).expect("换了固定开头").trim().is_empty());
        assert_eq!(scorer.generate(tail, &kept).expect("换回来"), first);

        // 生成结束后再次打分，上下文自动按需重建，排序不变
        let scores_after = scorer.score("我对天发誓这是我的", &cands).expect("生成后恢复打分");
        assert_eq!(
            ime_ai::choose_by_exact_scores(&scores_before, true),
            ime_ai::choose_by_exact_scores(&scores_after, true)
        );
    }

    /// 写什么由模型决定，草稿只让它更快：这句话模型每一步都很有把握，照抄的、半对半错的、毫不相干的草稿，
    /// 写出来都和不给草稿时一样（拿不准的地方可能不同，见 ime_llm_shim.h）
    /// （需设置 IME_LLM_TEST_MODEL）
    #[test]
    fn draft_does_not_change_the_generated_text_with_real_model() {
        use crate::LlmScorer;
        let Some(path) = std::env::var_os("IME_LLM_TEST_MODEL").filter(|p| !p.is_empty()) else {
            eprintln!("跳过草稿测试：未设置 IME_LLM_TEST_MODEL");
            return;
        };
        let scorer = LlmScorer::load(Path::new(&path), LlmOptions::default()).expect("加载模型");
        let head = "<|im_start|>system\n把用户的话原样重复一遍，只输出这句话。<|im_end|>\n<|im_start|>user\n";
        let source = "明天下午三点我们在公司门口集合，然后一起坐车去机场。记得带上护照和充电器。";
        let prompt = format!("{source}<|im_end|>\n<|im_start|>assistant\n");
        let plain = GenerateOptions { max_tokens: 64, fixed_prefix: Some(head.to_string()), ..GenerateOptions::default() };
        let expected = scorer.generate(&prompt, &plain).expect("不给草稿");
        assert!(expected.contains("机场"), "这个用例要求输出大段照抄原文：{expected}");
        let drafts = [
            source,
            "明天下午三点我们去公司，然后坐车去机场，记得带护照。",
            "春眠不觉晓，处处闻啼鸟。",
            "<|im_end|>",
            "",
        ];
        for draft in drafts {
            let with_draft = GenerateOptions { draft: Some(draft.to_string()), ..plain.clone() };
            assert_eq!(scorer.generate(&prompt, &with_draft).expect("给了草稿"), expected, "草稿「{draft}」");
        }
        // 限制了字数时，草稿也不能让输出多写或少写
        for max_tokens in 1..=6 {
            let short = GenerateOptions { max_tokens, ..plain.clone() };
            let with_draft = GenerateOptions { draft: Some(source.to_string()), ..short.clone() };
            assert_eq!(
                scorer.generate(&prompt, &with_draft).expect("给了草稿"),
                scorer.generate(&prompt, &short).expect("不给草稿"),
                "最多 {max_tokens} 个 token"
            );
        }
        // 停止串落在一次收下的几个词中间：照样停在它前面
        let stopping = GenerateOptions { stop: Some("公司".to_string()), ..plain.clone() };
        let with_draft = GenerateOptions { draft: Some(source.to_string()), ..stopping.clone() };
        let stopped = scorer.generate(&prompt, &stopping).expect("不给草稿");
        assert!(!stopped.contains("公司"));
        assert_eq!(scorer.generate(&prompt, &with_draft).expect("给了草稿"), stopped);
    }
}
