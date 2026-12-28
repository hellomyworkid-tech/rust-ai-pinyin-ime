"""星语输入法速度基准：直接调用星语 librime API 逐键输入并计时。

用法：
  python tools/perf/xingyu_speed_bench.py --keys xnmktauobwlcuifascvozile \
      --target 小明说他被老师罚扫桌子了 --trials 6
"""
import argparse
import ctypes
import os
import statistics
import time
from ctypes import (CFUNCTYPE, POINTER, Structure, c_char_p, c_int, c_size_t,
                    c_void_p, create_string_buffer)


class RimeTraits(Structure):
    _fields_ = [
        ('data_size', c_int),
        ('shared_data_dir', c_char_p),
        ('user_data_dir', c_char_p),
        ('distribution_name', c_char_p),
        ('distribution_code_name', c_char_p),
        ('distribution_version', c_char_p),
        ('app_name', c_char_p),
        ('modules', POINTER(c_char_p)),
        ('min_log_level', c_int),
        ('log_dir', c_char_p),
        ('prebuilt_data_dir', c_char_p),
        ('staging_dir', c_char_p),
    ]


class RimeComposition(Structure):
    _fields_ = [('length', c_int), ('cursor_pos', c_int),
                ('sel_start', c_int), ('sel_end', c_int),
                ('preedit', c_char_p)]


class RimeCandidate(Structure):
    _fields_ = [('text', c_char_p), ('comment', c_char_p),
                ('reserved', c_void_p)]


class RimeMenu(Structure):
    _fields_ = [
        ('page_size', c_int), ('page_no', c_int),
        ('is_last_page', c_int), ('highlighted_candidate_index', c_int),
        ('num_candidates', c_int), ('candidates', POINTER(RimeCandidate)),
        ('select_keys', c_char_p),
    ]


class RimeContext(Structure):
    _fields_ = [
        ('data_size', c_int), ('composition', RimeComposition),
        ('menu', RimeMenu), ('commit_text_preview', c_char_p),
        ('select_labels', POINTER(c_char_p)),
    ]


class RimeApi(Structure):
    # data_size=788 == 4 + 98 pointers，与已安装 rime.dll 一致
    _fields_ = [('data_size', c_int)] + [(f'f{i}', c_void_p) for i in range(98)]


FN = {
    'setup': (0, CFUNCTYPE(None, POINTER(RimeTraits))),
    'notify': (1, CFUNCTYPE(None, c_void_p, c_void_p)),
    'init': (2, CFUNCTYPE(None, POINTER(RimeTraits))),
    'final': (3, CFUNCTYPE(None)),
    'maint': (4, CFUNCTYPE(c_int, c_int)),
    'maint_mode': (5, CFUNCTYPE(c_int)),
    'join': (6, CFUNCTYPE(None)),
    'create': (13, CFUNCTYPE(c_size_t)),
    'destroy': (15, CFUNCTYPE(c_int, c_size_t)),
    'process_key': (18, CFUNCTYPE(c_int, c_size_t, c_int, c_int)),
    'commit': (19, CFUNCTYPE(c_int, c_size_t)),
    'get_commit': (21, CFUNCTYPE(c_int, c_size_t, c_void_p)),
    'get_context': (23, CFUNCTYPE(c_int, c_size_t, POINTER(RimeContext))),
    'free_context': (24, CFUNCTYPE(c_int, POINTER(RimeContext))),
    'get_status': (25, CFUNCTYPE(c_int, c_size_t, c_void_p)),
    'set_option': (27, CFUNCTYPE(None, c_size_t, c_char_p, c_int)),
    'get_option': (28, CFUNCTYPE(c_int, c_size_t, c_char_p)),
    'set_property': (29, CFUNCTYPE(None, c_size_t, c_char_p, c_char_p)),
    'get_property': (30, CFUNCTYPE(c_int, c_size_t, c_char_p, c_char_p, c_size_t)),
    'select_schema': (34, CFUNCTYPE(c_int, c_size_t, c_char_p)),
    'simulate': (47, CFUNCTYPE(c_int, c_size_t, c_char_p)),
    'get_input': (69, CFUNCTYPE(c_char_p, c_size_t)),
    'get_version': (72, CFUNCTYPE(c_char_p)),
    'set_input': (91, CFUNCTYPE(c_int, c_size_t, c_char_p)),
}


def load_dll(path):
    rime = ctypes.CDLL(path)
    rime.rime_get_api.restype = POINTER(RimeApi)
    api_p = rime.rime_get_api()
    api = api_p.contents
    fn = {name: proto(getattr(api, f'f{idx}'))
          for name, (idx, proto) in FN.items()}
    return rime, api, fn


def init_rime(fn, shared, user, logdir=None):
    traits = RimeTraits()
    traits.data_size = ctypes.sizeof(RimeTraits) - 4
    traits.shared_data_dir = shared.encode()
    traits.user_data_dir = user.encode()
    traits.distribution_name = b'IME speed bench'
    traits.distribution_code_name = b'Weasel'
    traits.distribution_version = b'1.0'
    traits.app_name = b'rime.ime-speed-bench'
    traits.min_log_level = 3
    traits.log_dir = (logdir or '').encode()
    traits.prebuilt_data_dir = (os.path.join(shared, 'build')).encode()
    traits.staging_dir = (os.path.join(user, 'build')).encode()
    fn['setup'](ctypes.byref(traits))
    fn['init'](ctypes.byref(traits))
    if fn['maint'](0):
        fn['join']()


def read_ctx(fn, sess, ctx):
    if not fn['get_context'](sess, ctypes.byref(ctx)):
        return None
    n = min(ctx.menu.num_candidates, 10)
    return [ctx.menu.candidates[i].text.decode('utf-8', 'replace')
            for i in range(n)]


def bench(fn, args):
    per_key, to_first, to_target, found, per_trial = [], [], [], 0, []
    last_texts = None
    for trial in range(args.trials):
        sess = fn['create']()
        if not sess:
            raise RuntimeError('create_session failed')
        fn['select_schema'](sess, args.schema.encode())
        for opt in ('zrm', 'flypy', 'mspy', 'sogou', 'quanpin'):
            fn['set_option'](sess, opt.encode(), 1 if opt == args.mode else 0)
        if args.context_prop:
            fn['set_property'](sess, args.context_prop.encode(), b'-')

        t_start = time.perf_counter()
        marks = []
        for ch in args.keys:
            fn['process_key'](sess, ord(ch), 0)
            marks.append(time.perf_counter())
        t_last = marks[-1] if marks else t_start
        per_key.append((t_last - t_start) * 1000)

        ctx = RimeContext()
        ctx.data_size = ctypes.sizeof(RimeContext) - 4
        deadline = t_last + args.poll_ms / 1000.0
        hit = None
        first_seen = None
        while True:
            texts = read_ctx(fn, sess, ctx)
            now = time.perf_counter()
            if texts:
                if first_seen is None:
                    first_seen = (now - t_last) * 1000
                if args.target in texts:
                    hit = (now - t_last) * 1000
                    found += 1
                    last_texts = texts
                    break
            if now >= deadline:
                last_texts = texts
                break
            time.sleep(0.001)
        if first_seen is not None:
            to_first.append(first_seen)
        if hit is not None:
            to_target.append(hit)
        per_trial.append((time.perf_counter() - t_start) * 1000)
        fn['free_context'](ctypes.byref(ctx))
        fn['destroy'](sess)

    def stat(xs):
        if not xs:
            return 'n/a'
        return (f'min={min(xs):.1f} p50={statistics.median(xs):.1f} '
                f'avg={statistics.mean(xs):.1f} max={max(xs):.1f} ms')

    print(f'keys         : {args.keys} ({len(args.keys)} keys)')
    print(f'target       : {args.target}')
    print(f'librime      : {args.dll}')
    print(f'schema/opts  : {args.schema}, {args.mode}')
    print(f'trials       : {args.trials}, hit={found}')
    print(f'per-key total: {stat(per_key)}')
    print(f'last->first  : {stat(to_first)}')
    print(f'last->target : {stat(to_target)}')
    print(f'whole trial  : {stat(per_trial)}')
    print(f'final top10  : {last_texts}')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dll', default=r'C:/Program Files/Nova/nova-1.0.6.99/rime.dll')
    ap.add_argument('--shared', default=r'C:/Program Files/Nova/nova-1.0.6.99/data')
    ap.add_argument('--user', default=r'C:/Users/ABC/AppData/Roaming/Nova')
    ap.add_argument('--schema', default='nova')
    ap.add_argument('--mode', default='flypy', choices=['zrm', 'flypy', 'mspy', 'sogou', 'quanpin'])
    ap.add_argument('--keys', default='xnmktauobwlcuifascvozile')
    ap.add_argument('--target', default='小明他说被老师罚扫桌子了')
    ap.add_argument('--context-prop', default='nova_lm_history')
    ap.add_argument('--trials', type=int, default=6)
    ap.add_argument('--poll-ms', type=float, default=3000)
    ap.add_argument('--log', default='')
    args = ap.parse_args()
    rime, api, fn = load_dll(args.dll)
    print('api data_size:', api.data_size, 'version:', fn['get_version']())
    init_rime(fn, args.shared, args.user, args.log)
    bench(fn, args)
    fn['final']()


if __name__ == '__main__':
    main()
