#!/usr/bin/env python3
"""把 nova-eval.tsv 的全拼列转成小鹤双拼按键，生成可用 rust-replay xiaohe 模式回放的 TSV。

规则严格复刻 crates/ime-core/src/shuangpin.rs 的 XIAOHE + encode()：
- zh=v / ch=i / sh=u
- 零声母 Auto：双字母韵母照全拼原样打（ai/an/er/ou...），其余用韵母首字母+韵母键
- j/q/x/y 后的 ü 写作 u
"""
import sys
from pathlib import Path

XIAOHE = {
    'a':'a','o':'o','e':'e','i':'i','u':'u','v':'v',
    'ai':'d','ei':'w','ao':'c','ou':'z','er':'r',
    'an':'j','en':'f','ang':'h','eng':'g',
    'ia':'x','ie':'p','iao':'n','iu':'q','ian':'m',
    'in':'b','iang':'l','ing':'k','iong':'s','ong':'s',
    'ua':'x','uo':'o','uai':'k','ui':'v','uan':'r',
    'un':'y','uang':'l','ue':'t','ve':'t','van':'r','vn':'y',
}
ZH, CH, SH = 'v', 'i', 'u'
ZERO_FINALS = {'a','ai','an','ang','ao','e','ei','en','eng','er','o','ou'}
INITIALS = set('bpmfdtnlgkhjqxrzcsyw')


def canonical(s):
    return {'lue':'lve','nue':'nve'}.get(s, s)


def split_initial(s):
    for pre in ('zh','ch','sh'):
        if s.startswith(pre):
            return pre, s[len(pre):]
    if s and s[0] in INITIALS:
        return s[0], s[1:]
    return '', s


def encode(syl):
    syl = canonical(syl)
    ini, fin = split_initial(syl)
    if ini == '':
        if fin in ZERO_FINALS:
            if len(fin) == 2:
                return fin[0] + fin[1]
            return fin[0] + XIAOHE.get(fin, '?')
        return XIAOHE.get(fin, '?') * 2
    k1 = ZH if ini == 'zh' else CH if ini == 'ch' else SH if ini == 'sh' else ini
    if fin not in XIAOHE:
        return '?' + k1
    return k1 + XIAOHE[fin]


def main():
    src = Path(sys.argv[1])
    dst = Path(sys.argv[2])
    cols = None
    out = []
    bad = 0
    for i, line in enumerate(src.open(encoding='utf-8')):
        line = line.rstrip('\n')
        if i == 0:
            cols = line.split('\t')
            out.append(line)
            continue
        f = line.split('\t')
        pinyin = f[5].split()
        keys = ''
        for syl in pinyin:
            enc = encode(syl)
            if '?' in enc:
                bad += 1
            keys += enc
        f[4] = keys  # 覆盖 zrm 列
        out.append('\t'.join(f))
    if cols is None:
        raise SystemExit('empty file')
    dst.write_text('\n'.join(out) + '\n', encoding='utf-8')
    print(f'wrote {dst}, rows={len(out)-1}, unencodable_syllables={bad}')


if __name__ == '__main__':
    main()
