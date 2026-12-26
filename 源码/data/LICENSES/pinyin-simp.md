# rime/rime-pinyin-simp（袖珍简化字拼音词典）来源与许可证登记

- 登记日期：2026-12-19（T1.6）；维护：鹏派五笔
- 上游仓库：<https://github.com/rime/rime-pinyin-simp>（Rime「袖珍简化字拼音」方案）
- 取用修订：`615f87326eb3a03bc529c1e0c63b2f6bd30fa456`（`master` HEAD，2026-12-19 取）
- 取用文件：

| 上游文件 | 文件内版本 | SHA-256 |
|---|---|---|
| `pinyin_simp.dict.yaml` | `version: "0.1"` | `e341598343a0f0f2035bb1aafc34a7f3bb7887deeecb3f60796262aaa2983e6b` |
| `LICENSE`（Apache-2.0 全文，存为 `pinyin-simp-LICENSE.txt`） | — | `cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30` |
| `AUTHORS`（存为 `pinyin-simp-AUTHORS.txt`） | — | `f4cff0fcbca4668ac449c24a53be547e162bc60cce63fdc5d5906801a452edc4` |

## 许可证

- **Apache License 2.0**；全文见 `pinyin-simp-LICENSE.txt`。
- 上游 `AUTHORS` 记载：`pinyin_simp.dict.yaml` **Derived from Android Pinyin IME**（Android Open Source Project，Apache License 2.0）；`pinyin_simp.schema.yaml` 由 Gong Chen 编写（Apache-2.0）。本仓库只取 `pinyin_simp.dict.yaml`，不取 `pinyin_simp.schema.yaml`。
- 版权归上游作者/Android AOSP 所有；按 Apache-2.0 §4 随附 LICENSE 并标注修改说明（见下）。

## 本仓库的衍生文件（`data/pinyin/`）

| 文件 | 内容 | 行数 |
|---|---|---:|
| `pinyin_words.tsv` | 多字词表：`拼音(空格分音节)\t词\t权重`（词长 2–4，音节数=词字数） | 48,078 |
| `pinyin_chars.tsv`（与 pinyin-data 合并） | 单字拼音表：`字\t拼音(去调小写)\t权重`（单字可多行多音） | 17,064（其中本来源 17,047） |
| `syllables.tsv`（与 pinyin-data 合并） | 音节表：`输入音节\t规范音节` | 427（其中本来源 415 个音节） |

## 对上游数据的修改说明（Apache-2.0 §4(b)）

源文件 `pinyin_simp.dict.yaml` 共 65,125 条（单字 17,047 行 / 16,472 字；多字词 48,078 行）。具体加工规则：

1. **拼音规范化**：上游已是去声调小写（`a`–`z`，ü 写作 `v`：`lv/nv/lue/nue`）；本仓库保持原样，不做 `lue→lve` 改写（音节表另收 `lve/nve` 别名映射到 `lue/nue`，见 `syllables.tsv` 规范音节列）。
2. **词表**：取 `len(词)>1` 的全部 48,078 行（47,953 个不同词；其中 125 个多音词各有两种读音、各占两行，如「曝光」`bao guang`/`pu guang`、「银行」`yin hang`）；词全为汉字、长度 2–4，拼音音节数=词字数（实测 0 例外）；权重为源整数（1..373,855）。
3. **单字表**：取 `len(词)==1` 的全部 17,047 行（16,472 字；同一字多音多行，如「行」`xing 35822`/`hang 3209`、「了」`le`/`liao`；同 (字,拼音) 无重复）；权重为源整数，权重 0 的 1,714 行保留（生僻字）。
4. **排序与列格式**：重排为 `拼音\t词\t权重`（词表按 `(拼音, 权重降序, 词码点)`）与 `字\t拼音\t权重`（单字表按 `(字码点, 权重降序, 拼音)`），文件头加 `#` 注释说明来源与规则。
5. **GB2312 缺失补全**：pinyin_simp 单字行覆盖 GB2312 汉字 6,749/6,763，缺 14 字（多为部首变体：匚冫冖阝凵廾辶屮肀钅疒衤虍 及 擗）由 `pinyin-data`（MIT）补 17 行、权重 0，见 `pinyin-data.md`。
6. 数据加工由项目一次性脚本完成；输入文件的 SHA-256 见上表，可按上述规则复现。

## 统计（生成时输出）

- 词表：48,078 行 / 47,953 词；长度 2 字 34,072、3 字 7,379、4 字 6,627；权重 min 1 / 中位 268 / p90 1,791 / max 373,855。
- 单字（本来源）：17,047 行 / 16,472 字；权重 0 的 1,714 行；最大权重 4,828,294（「的」）。
- 音节：本来源 415 个（全部 `^[a-z]+$`，含 `a/o/e` 开头 12 个：a ai an ang ao e ei en eng er o ou；含 `m/n/ng/hm/lo/yo` 等叹词/特殊音节）。
- 常见词样例：`ni hao\t你好\t20728`、`zhong guo\t中国\t106588`、`zhong guo ren min\t中国人民\t1364`、`wu bi\t五笔\t573`、`shu ru fa\t输入法\t2665`、`yin hang\t银行\t21172`。

## 分发义务

- 随包（或随数据目录）附带本文件、`pinyin-simp-LICENSE.txt`、`pinyin-simp-AUTHORS.txt`（Apache-2.0 §4）。
- 修改后的衍生数据继续按 Apache-2.0 分发并标注修改（本文件即说明）。
