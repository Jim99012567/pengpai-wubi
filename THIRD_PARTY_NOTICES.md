# 第三方数据与组件声明

鹏派五笔 1.0.1 的源代码以 GPL-3.0-only 发布。下列第三方作品按各自许可证分发；本项目不改变其原有许可。

## 随程序分发的数据

| 作品 | 使用方式 | 许可证 | 完整声明 |
|---|---|---|---|
| rime/rime-wubi `wubi86.dict.yaml`（rev `3c3ae84`，v0.7） | 派生 `源码/data/wubi86/{chars,jian1,jian2,jian3}.tsv`，构建期打包进 TSF 引擎 | LGPL-3.0-only | [说明](源码/data/LICENSES/rime-wubi.md)、[许可证](源码/data/LICENSES/rime-wubi-LICENSE.txt)、[作者](源码/data/LICENSES/rime-wubi-AUTHORS.txt) |
| 五笔 86 字根助记词（传统公开教学口诀） | `源码/data/wubi86/roots.tsv` 按通行版本自行整理 | 公有领域知识点 | [数据许可登记](源码/data/LICENSES/README.md) |
| rime/rime-pinyin-simp `pinyin_simp.dict.yaml`（rev `615f873`，v0.1） | `源码/data/pinyin/{syllables,pinyin_words,pinyin_chars}.tsv` 的主要来源；并按五笔规则生成四码词组表 | Apache-2.0 | [说明](源码/data/LICENSES/pinyin-simp.md)、[许可证](源码/data/LICENSES/pinyin-simp-LICENSE.txt)、[作者](源码/data/LICENSES/pinyin-simp-AUTHORS.txt) |
| mozillazg/pinyin-data `pinyin.txt`（rev `5294a27`，v0.16.2） | 补充 `pinyin_chars.tsv` 的 GB2312 缺字及 `syllables.tsv` 的音节 | MIT | [说明](源码/data/LICENSES/pinyin-data.md)、[许可证](源码/data/LICENSES/pinyin-data-LICENSE.txt) |
| BYVoid/OpenCC `ver.1.1.9`（commit `556ed22`）`STCharacters.txt` + `STPhrases.txt` | 派生 `源码/data/s2t/s2t.tsv`（安装后 `dict/base_s2t.tsv`），按首选值提供简体→繁体映射 | Apache-2.0 | [说明](源码/data/LICENSES/opencc.md)、[许可证](源码/data/LICENSES/opencc-LICENSE.txt)、[作者](源码/data/LICENSES/opencc-AUTHORS.txt) |
| 默认用户词库种子 | 由 `源码/scripts/make-user-seed.sh` 以空输入与固定时间戳生成（0 条词条） | 项目自有生成脚本；无第三方内容 | [数据许可登记](源码/data/LICENSES/README.md) |

标点映射表 `源码/data/punct.tsv` 为项目自行整理与测试的输入行为基线，不含第三方数据。

## Rust 依赖组件

以下为 Cargo 解析出的第三方组件（仅列出实际参与 workspace 构建的版本），源代码可通过 Cargo.lock 复现并从 crates.io 获取。

| 组件 | 版本 | 许可证 | 上游仓库 |
|---|---|---|---|
| cfg-if | 1.0.5 | MIT OR Apache-2.0 | https://github.com/rust-lang/cfg-if |
| core_detect | 1.0.0 | MIT OR Apache-2.0 | https://github.com/thomcc/core_detect |
| crc32fast | 1.5.6 | MIT OR Apache-2.0 | https://github.com/srijs/rust-crc32fast |
| encoding_rs | 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause | https://github.com/hsivonen/encoding_rs |
| libc | 0.2.191 | MIT OR Apache-2.0 | https://github.com/rust-lang/libc |
| memmap2 | 0.9.12 | MIT OR Apache-2.0 | https://github.com/RazrFalcon/memmap2-rs |
| multiversion_no_op | 1.0.0 | Apache-2.0 OR MIT | https://github.com/hsivonen/multiversion_no_op |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 | https://github.com/dtolnay/proc-macro2 |
| quote | 1.0.47 | MIT OR Apache-2.0 | https://github.com/dtolnay/quote |
| rustversion | 1.0.23 | MIT OR Apache-2.0 | https://github.com/dtolnay/rustversion |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 | https://github.com/bluss/scopeguard |
| simdutf8 | 0.1.5 | MIT OR Apache-2.0 | https://github.com/rusticstuff/simdutf8 |
| syn | 2.0.119 | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| syn | 3.0.10 | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| thiserror | 2.0.21 | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | https://github.com/dtolnay/unicode-ident |
| webview2-com | 0.39.1 | MIT | https://github.com/wravery/webview2-rs |
| webview2-com-macros | 0.8.1 | MIT | https://github.com/wravery/webview2-rs |
| webview2-com-sys | 0.39.1 | MIT | https://github.com/wravery/webview2-rs |
| windows | 0.62.2 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-collections | 0.3.2 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-core | 0.62.2 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-future | 0.3.2 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-implement | 0.60.2 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-interface | 0.59.3 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-link | 0.2.1 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-numerics | 0.3.1 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-result | 0.4.1 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-strings | 0.5.1 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-threading | 0.2.1 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |

> `webview2-com*` 仅用于开发测试宿主 `tsf-host`，不进入正式安装包。其余依赖的版权与许可全文以各 crate 源码包内的 LICENSE/COPYING 文件为准。

## 构建与打包工具（不随发行物分发）

- Rust 工具链、Cargo、clippy、rustfmt（MIT / Apache-2.0）
- Inno Setup（打包安装器时使用，其自身许可证适用于该工具）
- cargo-fuzz / libFuzzer（仅开发期模糊测试）

## 许可证全文位置

- GNU GPL v3：项目根目录 [LICENSE](LICENSE)
- rime-wubi LGPL-3.0-only：`源码/data/LICENSES/rime-wubi-LICENSE.txt`
- rime-pinyin-simp Apache-2.0：`源码/data/LICENSES/pinyin-simp-LICENSE.txt`
- pinyin-data MIT：`源码/data/LICENSES/pinyin-data-LICENSE.txt`
- OpenCC Apache-2.0：`源码/data/LICENSES/opencc-LICENSE.txt`
- 其它通用许可证全文可从对应上游仓库获取；如需随二进制再分发，请保留本声明及相应许可证文本。
