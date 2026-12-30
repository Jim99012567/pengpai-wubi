#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""生成 data/s2t/s2t.tsv（OpenCC 1.1.9 STPhrases + STCharacters 的首选映射）。

用法：python scripts/gen-s2t.py <OpenCC 1.1.9 data/dictionary 目录> <输出 tsv>
"""
import sys
from pathlib import Path

SHA_CHARS = 'ed1d268e0ad028511dcf5b0089faed0a980ad332449ec11d481ceefde6879f41'
SHA_PHRASES = '17fece21a28f3db2dc32397abd73d21ae73261c3f295fa6a3fe64b5e8d8b554b'


def read_mapping(path: Path):
    rows = []
    for lineno, raw in enumerate(path.read_text(encoding='utf-8-sig').splitlines(), 1):
        line = raw.rstrip('\r')
        if not line or line.startswith('#'):
            continue
        fields = line.split('\t')
        if len(fields) != 2:
            raise SystemExit(f'{path.name}:{lineno}: 应为 2 列')
        key, values = fields[0].strip(), fields[1].strip()
        if not key or not values:
            raise SystemExit(f'{path.name}:{lineno}: 空键或空值')
        if any(ord(c) < 128 for c in key):
            raise SystemExit(f'{path.name}:{lineno}: 键含 ASCII: {key!r}')
        rows.append((key, values.split()[0]))
    return rows


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    src_dir, out_path = Path(sys.argv[1]), Path(sys.argv[2])
    chars = read_mapping(src_dir / 'STCharacters.txt')
    phrases = read_mapping(src_dir / 'STPhrases.txt')
    mapping = {}
    for key, value in chars + phrases:
        if key in mapping:
            raise SystemExit(f'重复键: {key!r}')
        mapping[key] = value
    items = sorted(mapping.items(), key=lambda kv: kv[0])
    lines = [
        '# 鹏派五笔简繁映射表（衍生数据，Apache-2.0）',
        '# 来源：BYVoid/OpenCC ver.1.1.9 (commit 556ed22496d650bd0b13b6c163be9814637970ae)',
        '# STCharacters.txt SHA-256: ' + SHA_CHARS,
        '# STPhrases.txt SHA-256: ' + SHA_PHRASES,
        '# 规则：合并 STPhrases + STCharacters；多候选取首个值；按 Unicode 码点升序；两列（简体<TAB>繁体）',
    ]
    lines.extend(f'{k}\t{v}' for k, v in items)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text('\n'.join(lines) + '\n', encoding='utf-8', newline='\n')
    print(f'chars={len(chars)} phrases={len(phrases)} total={len(items)} -> {out_path} ({out_path.stat().st_size} bytes)')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
