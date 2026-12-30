# 第三方数据与许可证登记（`data/LICENSES/`）

规则：内置五笔/拼音数据仅使用许可证明确的开源数据；逐项登记来源、修订/版本、文件 SHA-256、许可证、衍生文件与修改说明。许可证不明确的数据不引入。

| 项 | 用途（衍生文件） | 许可证 | 登记文件 |
|---|---|---|---|
| rime/rime-wubi `wubi86.dict.yaml`（rev `3c3ae84`，v0.7） | `data/wubi86/{chars,jian1,jian2,jian3}.tsv` | LGPL-3.0-only | `rime-wubi.md`、`rime-wubi-LICENSE.txt`、`rime-wubi-AUTHORS.txt` |
| 五笔 86 字根助记词（传统公开教学口诀） | `data/wubi86/roots.tsv`（25 键 a–y） | 公有领域知识点（按通行版本自行整理录入） | 本条 |
| rime/rime-pinyin-simp `pinyin_simp.dict.yaml`（rev `615f873`，v0.1；源自 Android Pinyin IME） | `data/pinyin/{syllables,pinyin_words,pinyin_chars}.tsv`；按五笔规则生成 `data/wubi86/phrases.pphr` 与编译期词组表 | Apache-2.0 | `pinyin-simp.md`、`pinyin-simp-LICENSE.txt`、`pinyin-simp-AUTHORS.txt` |
| mozillazg/pinyin-data `pinyin.txt`（rev `5294a27`，v0.16.2） | `data/pinyin/pinyin_chars.tsv` 补 GB2312 缺 14 字 17 行（权重 0）、`data/pinyin/syllables.tsv` 补 12 个音节 | MIT | `pinyin-data.md`、`pinyin-data-LICENSE.txt` |
| BYVoid/OpenCC `ver.1.1.9`（commit `556ed22`）`STCharacters.txt` + `STPhrases.txt` | `data/s2t/s2t.tsv`（安装后 `dict/base_s2t.tsv`） | Apache-2.0 | `opencc.md`、`opencc-LICENSE.txt`、`opencc-AUTHORS.txt` |
| 默认用户词库种子 `defaults.ppjb` / `defaults.ppwb` | `scripts/make-user-seed.sh` 用空 TSV + 固定 `now=1790000000` 现构的合法空用户库快照（0 条词条） | 项目自有生成脚本，无第三方数据 | `scripts/open-seed.sha256`、`scripts/make-user-seed.sh` |

标点映射表 `data/punct.tsv` 为项目自行整理并测试的输入行为基线，不含第三方数据。

## 校验

- `cargo run -p dict-builder -- check-wubi86`：校验 `data/wubi86/` 全部表（格式、码字符合法、长度、一级简码 25 条、二三级简码覆盖与有序、统计）。
- `cargo run -p dict-builder -- check-pinyin`：校验 `data/pinyin/` 三表（音节表规范/别名、单字与词表拼音均为规范音节、词音节数=字数、排序/唯一性、GB2312 汉字 6,763 覆盖、统计）。
 - 简繁表由 `scripts/gen-s2t.py` 从上游抽取并对 `data/s2t/s2t.tsv` 逐条解析校验（键严格升序唯一、首值映射、统计 53,075 条，公开版按仓库审计剔除 1 条无变化的词条）；`pp-core` 单测锁定样例（`头发→頭髮`、`繁体输出→繁體輸出` 等）。
- `cargo test -p pp-dict` / `cargo test -p pp-core`：内嵌表单测锁定数据统计与样本；`pp-dict` 的 `ppwb`/`pppy` 格式与真实数据构建测试（`build-ppwb`/`build-pppy` 输出 meta 含 `source_license`）。
- 词库构建命令：`dict-builder build-ppwb -o data/wubi86.ppwb`、`dict-builder build-pppy -o data/pinyin.pppy`；打包脚本会先校验数据并校验默认空种子哈希。

## 当前不含

- 不包含任何第三方商业输入法的专有词库、皮肤、图标、导出文本或二进制解析器。
- 不包含个人词库、用户配置、使用记录或本机绝对路径。
- 简繁映射仅取 OpenCC 1.1.9 的 `STCharacters` + `STPhrases` 首选映射（不包含区域扩展词表）；`input.traditional` 默认关闭，详见 `opencc.md`。
