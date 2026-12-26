#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""候选可见性审计：找出“字典里存在且权重靠前，但混输/五笔前 N 页找不到”的字/词。

用法（在 源码 目录）：
  python scripts/audit_candidate_visibility.py --pages 3 --top 8 --kind all
  python scripts/audit_candidate_visibility.py --kind pinyin --pages 3 --top 10 --json report.json
  python scripts/audit_candidate_visibility.py --kind pinyin-words --word-keys 300 --pages 3
  python scripts/audit_candidate_visibility.py --kind wubi --wubi-codes 500 --pages 3

说明：只读调用 dict-builder，不修改用户数据；默认使用 PP_PINYIN_DICT 或 target/audit/base_pinyin.pppy，可用 --dict 指定。
pinyin-single 用 sim-mixed 模拟完整混输静态排序（不含用户 recent.tsv）；pinyin-words 用带撇号全拼输入；
wubi 用 query-wubi 检查纯五笔候选顺序。每类默认只看权重最高的若干基准项，可用参数调整范围。
"""
import argparse
import collections
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_BUILDER = os.path.join(ROOT, "target", "x86_64-pc-windows-msvc", "release", "dict-builder.exe")
DEFAULT_DICT = os.environ.get("PP_PINYIN_DICT", os.path.join(ROOT, "target", "audit", "base_pinyin.pppy"))

def read_tsv(path, min_cols=3):
    rows = []
    with open(path, "r", encoding="utf-8-sig") as f:
        for line in f:
            line = line.rstrip("\r\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) >= min_cols:
                rows.append(parts)
    return rows

def run(builder, args):
    p = subprocess.run([builder] + args, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30)
    return p.returncode, p.stdout, p.stderr

def parse_mixed_pages(builder, dict_path, input_key, pages):
    keys = "\\c" + input_key + "=" * pages
    rc, out, err = run(builder, ["sim-mixed", "--keys", keys, "--dict", dict_path])
    if rc != 0:
        return None, err.strip() or out[-200:]
    texts = []
    seen = set()
    for line in out.splitlines():
        if ("buf=" + json.dumps(input_key, ensure_ascii=False)) not in line:
            continue
        m = re.search(r"cands=\[([^\]]*)\]", line)
        if not m:
            continue
        for token in m.group(1).split():
            text = token.rsplit(":", 1)[0]
            if text and text not in seen:
                seen.add(text)
                texts.append(text)
    return texts, None

def parse_wubi(builder, code, limit=100):
    rc, out, err = run(builder, ["query-wubi", code, "--limit", str(limit)])
    if rc != 0:
        return None, err.strip() or out[-200:]
    rows = []
    for line in out.splitlines():
        if not line or line.startswith("#") or line.startswith("idx") or line.startswith("用法") or line.startswith("错误"):
            continue
        parts = line.split("\t")
        if len(parts) >= 5 and parts[0].isdigit():
            try:
                rows.append((parts[2], int(parts[4]), parts[1]))
            except ValueError:
                pass
    return rows, None

def audit_pinyin_single(args):
    rows = read_tsv(os.path.join(ROOT, "data", "pinyin", "pinyin_chars.tsv"))
    groups = collections.defaultdict(list)
    for ch, key, weight in rows:
        groups[key].append((ch, int(weight)))
    findings = []
    checked = 0
    errors = []
    for key in sorted(groups):
        if not (args.min_len <= len(key) <= args.max_len):
            continue
        expected = sorted(groups[key], key=lambda x: (-x[1], x[0]))[: args.top]
        texts, err = parse_mixed_pages(args.builder, args.dict, key, args.pages)
        checked += 1
        if texts is None:
            errors.append({"input": key, "error": err})
            continue
        positions = {t: i for i, t in enumerate(texts)}
        for rank, (ch, weight) in enumerate(expected, 1):
            pos = positions.get(ch)
            if pos is None or pos >= args.pages * args.page_size:
                findings.append({"kind": "pinyin-single", "input": key, "text": ch, "weight": weight,
                                 "dict_rank": rank, "position": pos, "pages": args.pages})
        # 同时检查高权重五笔简码（如 qie→销 99M）是否被拼音候选挤到前 N 页之后。
        # z 开头音节会触发 Z 通配，其 wubi-j* 是通配展开结果，不计入短码检查。
        if not key.startswith("z"):
            wrows, _werr = parse_wubi(args.builder, key)
            for text, weight, src in (wrows or []):
                if src in ("wubi-j1", "wubi-j2", "wubi-j3") and weight >= 30_000_000:
                    pos = positions.get(text)
                    if pos is None or pos >= args.pages * args.page_size:
                        findings.append({"kind": "mixed-short-code", "input": key, "text": text, "weight": weight,
                                         "dict_rank": 0, "position": pos, "pages": args.pages})
    return findings, checked, errors

def audit_pinyin_words(args):
    rows = read_tsv(os.path.join(ROOT, "data", "pinyin", "pinyin_words.tsv"))
    groups = collections.defaultdict(list)
    for key, word, weight in rows:
        groups[key].append((word, int(weight)))
    # 每个全拼键取权重最高的若干词；优先审计全局高频词所在的键。
    key_items = []
    for key, items in groups.items():
        items = sorted(items, key=lambda x: (-x[1], x[0]))[: args.word_top]
        key_items.append((items[0][1], key, items))
    key_items.sort(key=lambda x: (-x[0], x[1]))
    if args.word_keys > 0:
        key_items = key_items[: args.word_keys]
    findings = []
    checked = 0
    errors = []
    for _, key, expected in key_items:
        input_key = key.replace(" ", "'")
        texts, err = parse_mixed_pages(args.builder, args.dict, input_key, args.pages)
        checked += 1
        if texts is None:
            errors.append({"input": input_key, "error": err})
            continue
        positions = {t: i for i, t in enumerate(texts)}
        for rank, (word, weight) in enumerate(expected, 1):
            pos = positions.get(word)
            if pos is None or pos >= args.pages * args.page_size:
                findings.append({"kind": "pinyin-word", "input": input_key, "text": word, "weight": weight,
                                 "dict_rank": rank, "position": pos, "pages": args.pages})
    return findings, checked, errors

def audit_wubi(args):
    # 以运行时 query-wubi 实际索引为准，取每个码权重最高的若干候选作为基准，检查是否落在前 N 页。
    # 不直接用 data/wubi86/chars.tsv：源表含运行时索引已过滤的极生僻扩展字，会制造误报。
    codes = []
    if args.wubi_codes > 0:
        # 先按源表权重挑选最多 wubi_codes 个高频码，再以运行时结果做可见性判断。
        rows = read_tsv(os.path.join(ROOT, "data", "wubi86", "chars.tsv"))
        groups = collections.defaultdict(list)
        for ch, code, weight in rows:
            if 1 <= len(code) <= 4 and all("a" <= c <= "y" for c in code):
                groups[code].append((ch, int(weight)))
        ranked = sorted(((max(w for _, w in v), code) for code, v in groups.items()), key=lambda x: (-x[0], x[1]))
        codes = [code for _, code in ranked[: args.wubi_codes]]
    else:
        # 0=全部：从源表提取所有合法码。
        rows = read_tsv(os.path.join(ROOT, "data", "wubi86", "chars.tsv"))
        codes = sorted({code for _, code, _ in rows if 1 <= len(code) <= 4 and all("a" <= c <= "y" for c in code)})
    findings = []
    checked = 0
    errors = []
    for code in codes:
        rows, err = parse_wubi(args.builder, code)
        checked += 1
        if rows is None:
            errors.append({"input": code, "error": err})
            continue
        texts = [t for t, _, _ in rows]
        positions = {t: i for i, t in enumerate(texts)}
        expected = sorted(rows, key=lambda x: (-x[1], x[0]))[: args.wubi_top]
        for rank, (ch, weight, _src) in enumerate(expected, 1):
            pos = positions.get(ch)
            if pos is None or pos >= args.pages * args.page_size:
                findings.append({"kind": "wubi", "input": code, "text": ch, "weight": weight,
                                 "dict_rank": rank, "position": pos, "pages": args.pages})
    return findings, checked, errors

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--builder", default=DEFAULT_BUILDER)
    ap.add_argument("--dict", default=os.environ.get("PP_PINYIN_DICT", DEFAULT_DICT))
    ap.add_argument("--pages", type=int, default=3, help="判定为不可见的最大页数（前 N 页内必须找到）")
    ap.add_argument("--page-size", type=int, default=8)
    ap.add_argument("--top", type=int, default=8, help="每个拼音音节审计的字典高频单字数")
    ap.add_argument("--min-len", type=int, default=2)
    ap.add_argument("--max-len", type=int, default=4)
    ap.add_argument("--kind", choices=["all", "pinyin", "pinyin-words", "wubi"], default="all")
    ap.add_argument("--word-top", type=int, default=2, help="每个全拼键审计的字典高频词数")
    ap.add_argument("--word-keys", type=int, default=200, help="最多审计多少个高频全拼键（0=全部）")
    ap.add_argument("--wubi-top", type=int, default=5, help="每个五笔码审计的字典高频单字数")
    ap.add_argument("--wubi-codes", type=int, default=500, help="最多审计多少个高频五笔码（0=全部）")
    ap.add_argument("--limit-report", type=int, default=80)
    ap.add_argument("--json", default="", help="可选 JSON 报告路径")
    args = ap.parse_args()
    if not os.path.isfile(args.builder):
        raise SystemExit("找不到 dict-builder: " + args.builder)
    if not os.path.isfile(args.dict):
        raise SystemExit("找不到拼音词典: " + args.dict)
    all_findings = []
    stats = {}
    if args.kind in ("all", "pinyin"):
        f, n, e = audit_pinyin_single(args)
        all_findings += f; stats["pinyin-single"] = {"checked": n, "findings": len(f), "errors": len(e)}
        for x in e[:5]: print("[error pinyin-single]", x, file=sys.stderr)
    if args.kind in ("all", "pinyin-words"):
        f, n, e = audit_pinyin_words(args)
        all_findings += f; stats["pinyin-words"] = {"checked": n, "findings": len(f), "errors": len(e)}
        for x in e[:5]: print("[error pinyin-words]", x, file=sys.stderr)
    if args.kind in ("all", "wubi"):
        f, n, e = audit_wubi(args)
        all_findings += f; stats["wubi"] = {"checked": n, "findings": len(f), "errors": len(e)}
        for x in e[:5]: print("[error wubi]", x, file=sys.stderr)
    print("== 候选可见性审计：前 %d 页（每页 %d，共 %d 个位置）==" % (args.pages, args.page_size, args.pages * args.page_size))
    print(json.dumps(stats, ensure_ascii=False))
    for x in all_findings[: args.limit_report]:
        pos = "未在前%d页" % args.pages if x["position"] is None else "第%d页第%d位" % (x["position"] // args.page_size + 1, x["position"] % args.page_size + 1)
        print("[%s] 输入=%s 期望=%s 字典高频第%d(权重%d) 实际=%s" % (x["kind"], x["input"], x["text"], x["dict_rank"], x["weight"], pos))
    if len(all_findings) > args.limit_report:
        print("... 还有 %d 条，使用 --limit-report 或 --json 查看" % (len(all_findings) - args.limit_report))
    if args.json:
        with open(args.json, "w", encoding="utf-8") as f:
            json.dump({"stats": stats, "findings": all_findings}, f, ensure_ascii=False, indent=2)
    return 1 if all_findings else 0

if __name__ == "__main__":
    sys.exit(main())
