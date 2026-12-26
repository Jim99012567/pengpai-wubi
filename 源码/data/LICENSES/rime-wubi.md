# rime/rime-wubi（五笔 86 单字码表）来源与许可证登记

- 登记日期：2026-12-19（T1.2）；维护：鹏派五笔
- 上游仓库：<https://github.com/rime/rime-wubi>（【五筆字型】輸入方案）
- 取用修订：`3c3ae84262477f41dadb20aff6bc2b39fa3b38de`（`master` HEAD，2026-12-19 取）
- 取用文件：

| 上游文件 | 文件内版本 | SHA-256 |
|---|---|---|
| `wubi86.dict.yaml` | `version: "0.7"` | `f833d86b72341fe82e069a425b6625f29ef85f1bc0f34f6fb7975fe514888b5a` |
| `LICENSE`（LGPL-3.0 全文，存为 `rime-wubi-LICENSE.txt`） | — | `da7eabb7bafdf7d3ae5e9f223aa5bdc1eece45ac569dc21b3b037520b4464768` |
| `AUTHORS`（存为 `rime-wubi-AUTHORS.txt`） | — | `4e4ca0e3ae6763a7cd5913f92c3b28091a7ec97d5cf4fc96c8f1a294e43f2839` |

## 许可证

- **GNU Lesser General Public License, version 3 only（LGPL-3.0-only）**；全文见 `rime-wubi-LICENSE.txt`。
- 上游 `AUTHORS` 记载：`wubi86.dict.yaml` 源自 Yu Yuwei（acevery）的 ibus-table 工作（LGPL）以及王永民（Wang Yongmin）的原始五笔字型工作（Public Domain）；Gong Chen 转为 Rime 词典格式并维护。Debian `rime-wubi` 包 copyright 同样标注 LGPL-3.0。
- 版权归上游作者所有（见 `rime-wubi-AUTHORS.txt`）。

## 本仓库的衍生文件（`data/wubi86/`，均按 LGPL-3.0-only 分发）

| 文件 | 内容 | 行数 |
|---|---|---:|
| `chars.tsv` | 单字全码表：`字\t全码(3–4 位 a–y)\t权重(u32)` | 70,391 |
| `jian1.tsv` | 一级简码表：`简码(1 位)\t字\t权重` | 25 |
| `jian2.tsv` | 二级简码表：`简码(2 位)\t字\t权重` | 616 |
| `jian3.tsv` | 三级简码表：`简码(3 位)\t字\t权重` | 3,570 |

（`roots.tsv` 字根助记词不来自 rime，见 `README.md`。）

## 对上游数据的修改说明（LGPL-3.0 §2 要求标注）

源文件 `wubi86.dict.yaml` 含单字 70,944 字与词组 61,220 条（含 662 条含 `z` 的反查/笔画码单字条目）。本任务只取**单字**条目生成上表，具体加工规则：

1. **仅取单字条目**（`len(词)==1`）；词组条目本任务未纳入（后续词库任务另行登记）。
2. **丢弃码含 `z` 的条目**（662 条；`z` 为万能键，非五笔 86 合法编码）。
3. **全码 = 该字最长码**（4 位优先，其次 3 位）；同一字同长度存在多个候选码时（411 字，如「齰」`hbaj`/`hwwj`、「與」`vgnw`/`wfgw`）取**权重高者**，权重相同取**码字典序小者**；其余候选码不收录。
4. **权重**：上游为 Google 词频浮点（最大 4,250,000,000，个别 450.5），四舍五入为 `u32`。
5. **简码表**：
   - `jian1.tsv`：1 位码单字条目（25 条，键 a–y 各一，对应 86 标准一级简码「工了以在有地一上不是中国同民为这我的要和产发人经主」）。其中 7 字（以/不/有/为/这/民/发）按 86 传统取首笔规则，**不是**其全码前缀。
   - `jian2.tsv`：2 位码单字条目（616 条，每个 2 码唯一对应 1 字，全部为全码前缀）。
   - `jian3.tsv`：3 位码单字条目中，仅保留「该字全码为 4 位且以该 3 码为严格前缀」的条目（3,570 条，3,568 个不同码；同码可 1–2 字重码）。另有 17 条非前缀的 3 码（如「卌」`glk` 对全码 `fjfh`）属变体码，不列入三级简码。
6. **排序与列格式**重排为 `字\t全码\t权重` / `简码\t字\t权重`，按 `(码, 权重降序, 字码点)` 升序；文件头加 `#` 注释说明来源与规则。
7. 数据加工不改变原条目的码与权重数值语义；由项目一次性脚本按上述规则生成，输入文件的 SHA-256 见上表。

## 统计（生成时输出）

- `chars`：70,391 字；全码 4 位 66,965 / 3 位 3,426；全码重码组 13,625、单码最大重码 45 字；权重为 0 的 42,885 字（生僻字）；非 BMP 字 42,870。
- `jian1` 25 / `jian2` 616 / `jian3` 3,570（详见 `data/wubi86/*.tsv` 与 `dict-builder check-wubi86` 输出）。

## 分发义务

- 随包（或随数据目录）附带本文件、`rime-wubi-LICENSE.txt`、`rime-wubi-AUTHORS.txt`。
- 若修改 `data/wubi86/*.tsv`，修改后的数据须继续按 LGPL-3.0-only 发布（本仓库即对应源码）。
