# mozillazg/pinyin-data（汉字拼音数据）来源与许可证登记

- 登记日期：2026-12-19（T1.6）；维护：鹏派五笔
- 上游仓库：<https://github.com/mozillazg/pinyin-data>
- 取用修订：`5294a278fbb187bd8fe966b7e83151e0416f22b3`（`master` HEAD，2026-12-19 取）
- 取用文件：

| 上游文件 | 文件内版本 | SHA-256 |
|---|---|---|
| `pinyin.txt`（合并版，44,440 字 / 55,994 条读音，带声调） | `# version: 0.16.2` | `5242bb4fb1efe352a9eeda8276c00cb6a503560f2c4a579382e9e2691e9846dc` |
| `LICENSE`（MIT，存为 `pinyin-data-LICENSE.txt`） | — | `9c048697be2502a16e8bcb282d5d465a07295b2def0ffb05a269c5d39dbe1586` |

## 许可证

- **MIT License**；全文见 `pinyin-data-LICENSE.txt`（Copyright (c) 2016 mozillazg）。
- 上游数据由 Unihan（kMandarin / kHanyuPinyin / kTGHZ2013 / kXHC1983 / kHanyuPinlu 等）与 CC-CEDICT、汉典等整理合并而成；本仓库只取合并输出 `pinyin.txt`。

## 本仓库的用途（补全，不单独成表）

1. **GB2312 缺失字补全**：`pinyin_simp.dict.yaml`（见 `pinyin-simp.md`）单字行覆盖 GB2312 汉字 6,749/6,763，缺 14 字（匚 冫 冖 阝 凵 廾 擗 辶 屮 肀 钅 疒 衤 虍）；从 `pinyin.txt` 取这些字的去调读音（ü→v）共 17 行，以权重 0 并入 `data/pinyin/pinyin_chars.tsv`（标注于文件头）。GB2312 覆盖率因此达到 6,763/6,763。
2. **音节表补充**：`pinyin.txt` 去调读音中的音节与 `pinyin_simp` 出现的音节取并集（pinyin-data 独有 12 个：`biang bong cei din hng len lve nia nun nve rua wong`），并入 `data/pinyin/syllables.tsv`（`lve→lue`、`nve→nue` 映射为规范音节）。

未采用 pinyin-data 的其他内容：其余 44k 字的全部读音（未并入单字表——多音字覆盖与权重以 pinyin_simp 为准；缺拼音的字按「无拼音候选、五笔照常」回退）。

## 加工规则与可复现

- 读音去声调：`ǖǘǚǜü → v`，NFD 去组合符，转小写；同字重复读音保序去重。
- 仅对上述 14 字按 `pinyin.txt` 读音顺序输出行（拼音形式 `a`–`z`），权重 0。
- 数据加工由项目一次性脚本完成；输入文件的 SHA-256 见上表，可按上述规则复现。

## 分发义务

- 随包（或随数据目录）附带本文件与 `pinyin-data-LICENSE.txt`（MIT 要求保留版权与许可声明）。
