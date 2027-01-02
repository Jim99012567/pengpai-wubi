# 鹏派五笔（PengPai Wubi）

## 简介 / Introduction

鹏派五笔是面向 Windows 10/11 的免费开源 86 版五笔输入法，使用 Rust 编写并以 TSF 文本服务方式同时提供 x64 与 x86 支持。内置 70,391 字五笔 86 字表（含一至三级简码共 74,602 条）、113,124 条拼音词条与 53,075 条简繁映射，支持五笔拼音混输、动态调频、造词面板、可拖动候选窗与状态栏、软键盘、托盘和本地词库管理（学习、导入导出、自定义扩展包，卸载默认保留）。完全离线运行，无需账号，无广告、无弹窗、无遥测、无云同步或自动更新，不收集或上传输入。

PengPai Wubi is a free, open-source 86-style Wubi input method for Windows 10/11, written in Rust as a TSF text service with x64 and x86 support. It ships with a built-in 86-Wubi table of 70,391 characters (74,602 entries including level 1–3 short codes), 113,124 Pinyin entries, and 53,075 Simplified–Traditional mappings. It offers mixed Wubi–Pinyin input, adaptive frequency ranking, a phrase-building panel, draggable candidate and status windows, an on-screen keyboard, a tray icon, and local dictionary management (learning, import/export, custom extension packs, and user data kept by default on uninstall). It runs fully offline with no account, ads, pop-ups, telemetry, cloud sync, or auto-update, and does not collect or upload user input; settings and user dictionaries are stored locally in `%APPDATA%\PengPaiWubi`. Licensed under GPL-3.0-only; the primary repository is on Gitee with a synchronized GitHub mirror.

- 当前版本：**1.0.2**
- 开源许可证：[GPL-3.0-only](https://gitee.com/coolglay/pengpai-wubi/blob/master/LICENSE)
- 项目仓库：<https://gitee.com/coolglay/pengpai-wubi>
- 更新日志：[CHANGELOG.md](CHANGELOG.md)
- 参与贡献：[CONTRIBUTING.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/CONTRIBUTING.md)
- 隐私说明：[PRIVACY.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/PRIVACY.md) · 安全报告：[SECURITY.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/SECURITY.md)

> 本仓库当前托管于 Gitee。Windows 10 为目标兼容平台，但 1.0.2 的完整实测环境为 Windows 11 x64；详见「已知限制」。

## 界面截图 / Screenshots

以下截图来自公开源码构建的鹏派五笔设置程序；截图中的本机配置路径已脱敏。

![设置程序 · 常规设置](assets/screenshots/settings-general.png)

![设置程序 · 候选设置](assets/screenshots/settings-candidates.png)

## 为什么选择鹏派五笔 / Why PengPai Wubi

下表列出部分流行输入法中常见的痛点（不代表所有产品），并对照鹏派五笔的设计选择：

| 常见输入法痛点 | 鹏派五笔的做法 |
|---|---|
| 广告弹窗、资讯推送、热搜或推荐词干扰输入 | 无广告、无弹窗、无资讯流、无热搜或推荐词，界面只服务于输入与设置 |
| 输入内容或习惯被记录、上传，用于画像或广告分析 | 不联网、无账号、无遥测、无云同步，不收集或上传输入；本地调频与最近记录只保存在本机词库，可导出或清空 |
| 云端候选、后台服务、联网分析造成等待、卡顿和资源占用 | 纯本地 TSF 输入法，候选、调频与上屏在本地同步完成，不等待网络；无广告、分析或自动更新后台服务 |
| 字库与词库不足，生僻字、词组或简体转繁体支持欠缺 | 内置 70,391 字五笔 86 字表（含一至三级简码共 74,602 条）、四码词组表、113,124 条拼音词条与 53,075 条简繁映射 |
| 输入丢失：明明打了却没上屏，合法前缀被误清空 | 本地状态机同步处理输入与上屏，不依赖云端返回；由单元测试与真实 TSF 宿主测试覆盖，合法可续写前缀不会被误清空 |
| 自动更新或热更新改变行为、强制升级、捆绑安装 | 无自动更新、无捆绑软件；升级由用户自行下载安装，变化记录在公开更新日志 |
| 用户词库难导出、换机丢失、卸载即清空 | 用户词库支持文本与 `.ppwb` 扩展包导入导出；卸载默认保留 `%APPDATA%\PengPaiWubi`，仅在明确选择时删除 |
| 账号登录、会员付费、皮肤或云词库付费墙 | GPL-3.0-only 免费开源，无账号、无会员、无付费墙；源码与 CI 公开可查 |

The same points in English:

- **No ads or distractions:** no ads, pop-ups, news feeds, trending searches, or promotional suggestions.
- **Private by design:** fully offline, with no account, telemetry, cloud sync, or upload of input; local learning data stays in your own dictionary and can be exported or cleared.
- **Local and responsive:** candidate lookup, ranking, and commit run locally without waiting for the network; no background ad, analytics, or auto-update service.
- **Built-in data:** a 70,391-character Wubi 86 table (74,602 entries including level 1–3 short codes), four-code phrases, 113,124 Pinyin entries, and 53,075 Simplified–Traditional mappings.
- **Input stays predictable:** local state machine and automated tests cover composition, prefix handling, and commit; valid prefixes can continue to be typed.
- **No lock-in:** user dictionaries can be imported/exported as text or `.ppwb` packs, and uninstall keeps `%APPDATA%\PengPaiWubi` by default.
- **Free and open source:** GPL-3.0-only, no account, membership, or paywall; source and CI are public.

## 功能特性

- **五笔 86**：全码、一至三级简码、四码词组、Z 万能键；使用开放许可的 rime-wubi 字表，并按五笔规则从开放拼音词表生成词组表。
- **五笔拼音混输**：输入五笔短码时同时给出五笔与全拼/简拼/单字候选；支持 `'` 分隔音节与 32 字符缓冲；可通过设置关闭混输回到纯五笔。
- **候选与选词**：数字键选词、`-`/`=` 翻页、`;`/`'` 二/三候选、退格改码、Esc 取消、可配置的回车行为与四码首选上屏。
- **动态调频**：按「累计选中次数优先、最近使用次之」排序；五笔/混输等模式分别学习，重启与跨进程合并后保留；可在设置中关闭。
- **造词面板**：`Ctrl+Shift+Z` 打开，支持混输选字、自动生成五笔与拼音编码、手动修改编码、保存前查重。
- **输入状态与标点**：中英切换、中英标点、全/半角切换、CapsLock 字母直通、中文标点自动配对等；括号/引号配对后光标落在闭符号之前，覆盖 Win32 EDIT/RichEdit/WebView2 等常见宿主。
- **繁体输出**：设置「常规 → 繁体输出」或默认 `Ctrl+Shift+F` 切换；基于 OpenCC 1.1.9 的简体→繁体词组最长匹配 + 单字映射（数据随 `dict/base_s2t.tsv` 分发）；候选窗、上屏与造词面板同步转换，学习/自动造词仍保存简体，标点/ASCII 不变。
- **界面**：无激活候选窗、可拖动并记忆位置的候选窗与状态栏、软键盘、语言栏菜单、系统托盘图标。
- **设置与词库**：五页设置程序；词库页按「内置只读 / 用户个人 / 自定义 .ppwb 扩展包」三卡片分区说明；用户词库支持学习、合并、搜索/新增/删除单条、导出文本（词/编码/权重）、导出 `.ppwb` 扩展包与清空；通用文本词库导入（UTF-8 / UTF-16 BOM / GB18030）；自定义 `.ppwb` 列表支持导入、另存副本、排序、启停与移除，启用的包按列表顺序进入五笔/混输五笔候选，重装后可用个人导出的包恢复。
- **本地数据**：配置、用户词库与最近使用记录保存在当前用户目录，不修改系统输入法之外的其他设置。

## 当前版本的数据与隐私

1.0.2 是本地离线输入法：**无需注册或登录，不包含广告、遥测、云同步或自动更新模块**。配置、用户词库与最近使用记录默认保存在：

```text
%APPDATA%\PengPaiWubi
```

卸载程序会询问是否保留用户词库与配置（默认保留）；保留后会再次显示词库目录并可立即打开查看/备份；只有明确选择删除或显式使用清理选项才会删除。完整说明见 [PRIVACY.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/PRIVACY.md)。

## 系统要求

| 项 | 说明 |
|---|---|
| 系统 | Windows 11 x64（1.0.2 实测）；Windows 10 22H2 为兼容目标，未单独做完整实测 |
| 架构 | x64 与 x86（WOW64）；x64 系统同时安装两套 TSF DLL |
| 权限 | 安装/注册输入法需要管理员权限；日常输入不需要管理员 |
| 运行时 | 不依赖额外运行库或网络（C/C++ 运行库已静态链接） |
| 处理器 | 建议支持 SSE4.2（无则自动使用兼容 CRC 回退，功能一致） |

## 安装与卸载

仓库不提交编译产物与安装包；可从 [Gitee Releases](https://gitee.com/coolglay/pengpai-wubi/releases) 下载安装版（Setup EXE）或便携版（portable ZIP），并核对发布页与 `RELEASE-SHA256SUMS.txt` 中的 SHA-256；也可以从源码构建。

> **安全扫描说明（1.0.1-open.6）**：本版本安装包与便携包在发布前已通过火绒安全软件 6.0.13.5 本地扫描，未发现病毒或恶意代码（0 个威胁，2027-01-01）。鹏派五笔是完全离线的开源输入法，不联网、无广告、无遥测，不收集或上传输入内容；欢迎从官方发行页下载安装，并可核对 `RELEASE-SHA256SUMS.txt` 中的 SHA-256 以确认文件完整。

- **安装包**：Inno Setup 编译产物，默认安装到 `%ProgramFiles%\PengPaiWubi`，写入 TSF COM/注册表并向当前用户注册键盘布局。
- **便携/暂存目录**：运行目录内的 `pengpai-installer.exe install`（管理员），或用 `--source`、`--dest` 指定目录。
- **卸载**：系统「应用和功能」、开始菜单卸载项，或 `pengpai-installer.exe uninstall`。Inno Setup 卸载程序会询问是否保留 `%APPDATA%\PengPaiWubi` 中的用户词库与配置（默认保留；选否需二次确认），保留后显示目录并可选择打开该目录备份；静默卸载默认保留。命令行 `--purge-user` 可显式清理。
- **升级**：安装器会替换程序文件并重新注册；已被其它进程载入的旧版 DLL 需对应应用重启或重新登录后才能生效，无需重启电脑。
- **代码签名**：当前发布版本均未签名（尚未取得代码签名证书）；请以发行页与 `RELEASE-SHA256SUMS.txt` 核对 SHA-256。详见 [Code signing policy](#code-signing-policy)。

## Code signing policy

PengPai Wubi does not currently have a code signing certificate; all releases are unsigned. Release artifacts are built from the public source and identified by the SHA-256 checksums in the release notes and `RELEASE-SHA256SUMS.txt`.

- **Committers and reviewers:** [coolglay on Gitee](https://gitee.com/coolglay) / [@Jim99012567 on GitHub](https://github.com/Jim99012567) — project owner and maintainer
- **Approvers:** [coolglay on Gitee](https://gitee.com/coolglay) / [@Jim99012567 on GitHub](https://github.com/Jim99012567)
- **Privacy policy:** [https://gitee.com/coolglay/pengpai-wubi/blob/master/PRIVACY.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/PRIVACY.md) — PengPai Wubi runs offline and does not transfer user input or other information to networked systems.

If code signing is added in the future, the publisher and policy will be updated here before signed artifacts are released.

## 使用速查

| 操作 | 默认按键 / 行为 |
|---|---|
| 五笔输入 | `a`–`y`；`z` 为万能键（单键 z 通配，zz 双通配） |
| 选词 / 翻页 | 数字 `1`–`8`；`-` / `=` 翻页；`;` 第二候选、`'` 第三候选 |
| 取消 / 原码 | Esc 取消；退格删除编码；回车行为可配置 |
| 中/英切换 | 默认单击左 Ctrl，或语言栏/状态栏按钮 |
| 标点 / 全半角 | `Ctrl+.` 切中英标点；`Shift+Space` 切全/半角 |
| 简繁输出 | `Ctrl+Shift+F` 切换（按键页「简繁切换键」可改）；设置常规页「繁体输出」也可开关 |
| 混输 | 直接键入全拼、简拼或分隔音节（如 `xi'an`） |
| 造词面板 | `Ctrl+Shift+Z` 开关；Enter 保存，Tab 切换编码字段，Esc 关闭 |
| 状态条 | `Ctrl+Shift+S` 显隐；可拖动并记忆位置；支持软键盘与设置入口 |
| 设置 | 运行 `PengPaiSettings.exe`，或 `--page=dict` 打开词库页 |
| 词库工具 | `ppwb-convert.exe --help` 查看 import/export/build/verify/report |
| CapsLock | 大写锁定开启时字母与 ASCII 标点直通，关闭后恢复中文输入 |

更多配置项见 下文「从源码构建」。

## 从源码构建与测试

### 环境

- Windows 10/11 + Git Bash；
- Rust stable（组件与目标见 `rust-toolchain.toml`：rustfmt、clippy、x86_64-pc-windows-msvc、i686-pc-windows-msvc）；
- MSVC Build Tools 与 Windows SDK。标准 Visual Studio 环境可直接 Cargo 构建；独立解包工具链可参考 `.cargo/config.toml.example` 创建本机 `.cargo/config.toml`（已忽略，不提交）；
- 打包安装器还需要 Inno Setup 6（`ISCC.exe` 可通过环境变量 `ISCC` 指定，或在 PATH 中）。

### 常用命令

```bash
# 格式、Clippy、单元测试、x64/x86 release 构建、fuzz 回归与候选可见性审计
bash scripts/check.sh

# 仅快速检查（跳过双架构构建与体积文档校验）
bash scripts/check.sh --quick

# 候选可见性审计（quick/full）
bash scripts/audit.sh quick
bash scripts/audit.sh full

# 真实 TSF 端到端测试（会临时注册测试 DLL；详见脚本说明）
bash scripts/e2e.sh --no-window
# 或完整检查期间临时构建 test-overrides 并自动恢复原注册：
PP_RUN_E2E=1 bash scripts/check.sh

# 生成 target/dist/PengPaiWubi 暂存目录、校验和并尝试编译安装包
bash installer/build-installer.sh
# 已有 release 产物时：
bash installer/build-installer.sh --no-build
```

- 发布构建默认 `pp-tsf` 不启用 `test-overrides`；`PP_*` 路径覆盖与临时 trace 开关只在测试构建生效。
- 完整检查会校验 `README.md` 中声明的 TSF DLL 体积与实际 release 产物一致；如体积变化，请同步更新两处声明。
- 端到端脚本会临时改动当前用户的 TSF 注册，请先阅读脚本并确保可在测试后恢复原注册；普通用户不建议在日常工作机上随意运行。

### 参考构建体积

以下数值由 1.0.2 发布前的 release 构建产生（之后随代码变化可能不同）；完整检查脚本会校验本 README 的两处声明与当前产物一致。

- TSF DLL 体积 x64 1,276,928 B（x86_64-pc-windows-msvc，release）/ x86 1,072,128 B（i686-pc-windows-msvc，release）。

| 产物 | 实测大小 |
|---|---|
| TSF DLL x64 / x86 | **1,276,928 B / 1,072,128 B** |

## 数据与许可证

- 内置五笔/拼音/简繁数据来自 rime-wubi（LGPL-3.0-only）、rime-pinyin-simp（Apache-2.0）、pinyin-data（MIT）与 OpenCC（Apache-2.0），来源、修订与修改说明见 `data/LICENSES/README.md`。
- 默认用户词库种子为 0 条词条的可复现空库，由 `scripts/make-user-seed.sh` 生成，哈希锁定在 `scripts/open-seed.sha256`。
- 隐私说明、安全报告、第三方组件声明、品牌使用说明与贡献指南见仓库根目录对应文档（<https://gitee.com/coolglay/pengpai-wubi>）。

## 已知限制

- Windows 10 22H2 为目标平台但未单独完整实测；干净虚拟机矩阵未覆盖。
- 1.0.2 不包含账号、云备份、自动更新与多设备同步；后续若加入联网能力，将同步更新隐私说明与更新日志。
- 当前没有代码签名证书，已发布版本均未签名；请核对发行页与 `RELEASE-SHA256SUMS.txt` 中的 SHA-256（见「安装与卸载」）。
- 繁简转换使用 OpenCC 1.1.9 标准首选映射（单字 + 词组，不含香港/台湾区域扩展词表）；歧义字以词表上下文为准，个别专名/用语可能需用户词条覆盖。
- 第三方宿主（不同版本 Windows、Office、浏览器、安全桌面等）兼容性存在差异；具体限制随版本记录在更新日志中。
- 安装/卸载注册表与文件回滚已做自动化与隔离演练，但真实多账户提升卸载等边界场景仍需更多实机验证。

## 许可证与第三方

本项目源代码以 **GNU General Public License v3.0 only（GPL-3.0-only）** 发布，详见 [LICENSE](LICENSE)。第三方数据与依赖保持各自许可证，详见 [THIRD_PARTY_NOTICES.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/THIRD_PARTY_NOTICES.md) 与 [data/LICENSES/README.md](data/LICENSES/README.md)。

项目名称、品牌图标与标识的使用规则见 [BRANDING.md](https://gitee.com/coolglay/pengpai-wubi/blob/master/BRANDING.md)。
