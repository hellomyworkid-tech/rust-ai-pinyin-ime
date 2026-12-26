#!/usr/bin/env python3
"""把量化好的 Qwen2.5 GGUF 改写成 App 下载的模型文件：裁小词表，写上来源和改动说明。
由 package-local-model.sh 调用，只用标准库；同样的输入每次得到逐字节相同的文件。

原词表有 15 万个词，三分之一是外语和代码。词表要整个建在内存里，每打一次分还要把每个词都算一遍，所以只留用得到的。
留不留只看词里是什么字，不靠词库和名单：

- 汉字、标点、符号、表情，包括首尾是半个汉字的；
- 英文字母，前面可以带空格，或者一个写中文、英文时会用的符号（open-source、R&D、it’s、25°C、.com）；
- 最常用的一万个词里其余的英文符号（词号越小越常用）；
- 单个的希腊字母、带声调的拼音字母、假名，256 个单字节，控制符。

一段话切出来的词只要都留着，裁过以后的切法就和原来一样，所以中文、英文、表情的结果不变。英文要留全：语音整理得照抄
夹在中文里的英文词，切法一变就容易抄错。外语和代码没有丢，只是切得更碎。
留下的词词向量逐字节照抄，其余权重一个字节不动。

用法：finish-local-model.py <量化好的.gguf> <输出.gguf> <版本>
"""
import re
import struct
import sys

# ---- GGUF 的读写 ----

SCALARS = {0: '<B', 1: '<b', 2: '<H', 3: '<h', 4: '<I', 5: '<i', 6: '<f', 7: '<?', 10: '<Q', 11: '<q', 12: '<d'}
UINT32, TEXT, ARRAY = 4, 8, 9
ALIGNMENT = 32


def number(f, fmt):
    return struct.unpack(fmt, f.read(struct.calcsize(fmt)))[0]


def text(f):
    return f.read(number(f, '<Q'))


def value(f, kind):
    if kind == TEXT:
        return text(f)
    if kind == ARRAY:
        item, count = number(f, '<I'), number(f, '<Q')
        return item, [value(f, item) for _ in range(count)]
    return number(f, SCALARS[kind])


def encoded(kind, data):
    if kind == TEXT:
        return struct.pack('<Q', len(data)) + data
    if kind == ARRAY:
        item, items = data
        return struct.pack('<IQ', item, len(items)) + b''.join(encoded(item, x) for x in items)
    return struct.pack(SCALARS[kind], data)


def string(s):
    return TEXT, s.encode()


def padded(n):
    return -(-n // ALIGNMENT) * ALIGNMENT


# ---- 词表 ----

NORMAL, UNUSED = 1, 5
COMMON = 10_000
# 词表把每个字节写成一个可见字符（GPT-2 的写法）
VISIBLE = [*range(33, 127), *range(161, 173), *range(174, 256)]
HIDDEN = [b for b in range(256) if b not in VISIBLE]
BYTE_OF = {**{chr(b): b for b in VISIBLE}, **{chr(256 + i): b for i, b in enumerate(HIDDEN)}}

# 中文里会用到的符号和表情
SYMBOLS = ('\u00a0-\u00bf\u00d7\u00f7\u2000-\u2bff\u2e80-\u303f\ufe0e-\ufe6f\uff00-\uff65\uffe0-\uffee'
           '\U0001f000-\U0001faff')
HAN = '\u3100-\u312f\u3190-\u9fff\uf900-\ufaff\U00020000-\U0003ffff'
# 半个汉字按字节算：surrogateescape 把落单的字节变成 U+DC80–DCFF，E2–E9、EF、F0 是汉字、标点、表情的头一个字节
HALF = '\udc80-\udcbf\udce2-\udce9\udcef\udcf0'
ENGLISH = re.compile(
    f"[-' &/+@#{SYMBOLS}]?[A-Za-z]+"        # Python，open-source、R&D、km/h、@gmail、it’s、25°C 的两截
    r'|\.[A-Za-z]{1,5}'                     # .com、.docx；更长的多半是代码里的方法名
    r'| ?([!-/:-@\[-`{-~])\1+')             # !!!、~~~~
CHINESE = re.compile(
    f'[\\s!-/:-@\\[-`{{-~{SYMBOLS}{HAN}{HALF}]+'
    '| ?[\u00c0-\u01dc\u0391-\u03c9\u3041-\u30fe]')     # 单个的带声调的拼音字母、希腊字母、假名


def is_useful(i, token, kind):
    if kind != NORMAL:
        return kind != UNUSED
    word = bytes(BYTE_OF[c] for c in token).decode(errors='surrogateescape')
    if i < 256 or ENGLISH.fullmatch(word):
        return True
    return i < 256 + COMMON if word.isascii() else bool(CHINESE.fullmatch(word))


def kept(tokens, kinds, merges):
    """要留的词号，从小到大"""
    index = {token: i for i, token in enumerate(tokens)}
    halves = {merge.replace(' ', '', 1): merge.split(' ') for merge in merges}  # 每个词只有一种拼法
    found, stack = set(), [i for i, token in enumerate(tokens) if is_useful(i, token, kinds[i])]
    while stack:  # 连同拼出它要经过的中间词
        i = stack.pop()
        if i not in found:
            found.add(i)
            stack += [index[half] for half in halves.get(tokens[i], ())]
    return sorted(found)


# ---- 改写 ----

UPSTREAM = 'https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct'
Q8_0, BLOCK, BLOCK_BYTES = 8, 32, 34
EMBEDDING = b'token_embd.weight'  # 输入和输出共用这一份


def notice(version, before, after):
    """Apache-2.0 第 4 条要求改过的文件带说明"""
    return {
        'general.name': string('Qwen2.5 0.5B Instruct'),
        'general.version': string(version),
        'general.description': string(
            'Modified file, not an official Qwen release. Qwen2.5-0.5B-Instruct by the Qwen team (Alibaba Cloud), '
            'Apache License 2.0, converted to GGUF and re-quantized for the AI Pinyin keyboard: token embedding and '
            'attention Q8_0, ffn_gate/ffn_up Q4_0, ffn_down Q4_K, calibrated with an importance matrix from Chinese '
            f'sentences. The vocabulary was reduced from {before} to {after} tokens (Chinese, English, symbols and emoji), '
            'so token ids differ from the original. The weights were not trained further.'),
        'general.basename': string('Qwen2.5'),
        'general.finetune': string('Instruct'),
        'general.license': string('apache-2.0'),
        'general.license.name': string('Apache License 2.0'),
        'general.license.link': string(UPSTREAM + '/blob/main/LICENSE'),
        'general.repo_url': string('https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime'),
        'general.source.repo_url': string(UPSTREAM),
        'general.base_model.count': (UINT32, 1),
        'general.base_model.0.name': string('Qwen2.5 0.5B Instruct'),
        'general.base_model.0.organization': string('Qwen'),
        'general.base_model.0.repo_url': string(UPSTREAM),
        'general.languages': (ARRAY, (TEXT, [b'zh', b'en'])),
        'quantize.imatrix.dataset': string('machine-generated colloquial Chinese sentences, 120 chunks of 512 tokens'),
    }


def finish(source, target, version):
    f = open(source, 'rb')
    assert f.read(4) == b'GGUF' and number(f, '<I') == 3
    tensor_count, field_count = number(f, '<Q'), number(f, '<Q')
    fields = {}
    for _ in range(field_count):
        key, kind = text(f).decode(), number(f, '<I')
        fields[key] = kind, value(f, kind)
    tensors = []
    for _ in range(tensor_count):
        name = text(f)
        shape = [number(f, '<Q') for _ in range(number(f, '<I'))]
        tensors.append((name, shape, number(f, '<I'), number(f, '<Q')))
    data, end = padded(f.tell()), f.seek(0, 2)
    assert b'output.weight' not in [name for name, *_ in tensors]

    # 词表
    tokens, merges = ([x.decode() for x in fields['tokenizer.ggml.' + k][1][1]] for k in ('tokens', 'merges'))
    kinds = fields['tokenizer.ggml.token_type'][1][1]
    ids = kept(tokens, kinds, merges)
    new_id = {old: new for new, old in enumerate(ids)}
    kept_tokens = {tokens[i] for i in ids}
    kept_merges = [merge.encode() for merge in merges if merge.replace(' ', '', 1) in kept_tokens]
    for key, items in {'tokens': [tokens[i].encode() for i in ids], 'token_type': [kinds[i] for i in ids],
                       'merges': kept_merges}.items():
        kind, (item, _) = fields['tokenizer.ggml.' + key]
        fields['tokenizer.ggml.' + key] = kind, (item, items)
    for key, (kind, old) in fields.items():
        if key.endswith('_token_id'):
            fields[key] = kind, new_id[old]
    # 一轮对话的结束符。不写的话 llama.cpp 会按哈希表的顺序在它和 <|endoftext|> 里碰上哪个算哪个
    fields['tokenizer.ggml.eot_token_id'] = UINT32, new_id[tokens.index('<|im_end|>')]

    # 文件头：架构、类型放最前，说明随后，其余（模型参数、词表）照抄
    about = notice(version, len(tokens), len(ids))
    ordered = {key: fields.pop(key) for key in ('general.architecture', 'general.type')}
    ordered.update(about)
    ordered.update({k: v for k, v in fields.items() if k not in about and k != 'quantize.imatrix.file'})
    head = b'GGUF' + struct.pack('<IQQ', 3, tensor_count, len(ordered))
    for key, (kind, content) in ordered.items():
        head += encoded(*string(key)) + struct.pack('<I', kind) + encoded(kind, content)

    # 权重：词向量只抄留下的行，别的整块照抄
    ends = dict(zip(sorted(start for *_, start in tensors), [*sorted(start for *_, start in tensors)[1:], end - data]))
    blocks, offset = [], 0
    for name, shape, kind, start in tensors:
        rows, size = None, ends[start] - start
        if name == EMBEDDING:
            rows = shape[0] // BLOCK * BLOCK_BYTES
            assert kind == Q8_0 and shape[1] == len(tokens)
            shape, size = [shape[0], len(ids)], rows * len(ids)
        head += encoded(TEXT, name) + struct.pack(f'<I{len(shape)}QIQ', len(shape), *shape, kind, offset)
        blocks.append((start, size, rows))
        offset += padded(size)
    with open(target, 'wb') as out:
        out.write(head.ljust(padded(len(head)), b'\0'))
        for start, size, rows in blocks:
            f.seek(data + start)
            if rows:
                whole = f.read(rows * len(tokens))
                block = b''.join(whole[i * rows:(i + 1) * rows] for i in ids)
            else:
                block = f.read(size)
            assert len(block) == size
            out.write(block.ljust(padded(size), b'\0'))
        total = out.tell()
    print(f'词表 {len(tokens)} → {len(ids)}，合并规则 {len(merges)} → {len(kept_merges)}，文件 {end} → {total} 字节')


if __name__ == '__main__':
    finish(*sys.argv[1:])
