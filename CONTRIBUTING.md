# 参与贡献

感谢你关注鹏派五笔。提交 Issue 或 Pull Request 前，请先阅读本指南。

## 报告问题

- 使用 Gitee Issues 报告缺陷，说明 Windows 版本、x64/x86、宿主应用（记事本、浏览器、Office 等）、复现步骤、预期与实际结果。
- 可附日志或截图，但请先移除个人词库内容、用户名、绝对路径、令牌及其它敏感信息。
- 涉及安全漏洞请不要公开细节，按 [SECURITY.md](SECURITY.md) 私下联系维护者。

## 开发环境

- Windows 10/11，Git Bash；
- Rust stable（`rust-toolchain.toml` 给出组件与目标），MSVC Build Tools 与 Windows SDK；
- 可选：Inno Setup 6（仅编译安装包时需要）。

标准的 Visual Studio Build Tools 环境可直接运行 Cargo；如果使用独立解包的 MSVC/SDK，可按 [源码/.cargo/config.toml.example](源码/.cargo/config.toml.example) 在本机创建不提交的 `.cargo/config.toml`，填入你自己的路径。

## 构建与检查

在 Git Bash 中执行：

```bash
cd 源码
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash scripts/check.sh
bash scripts/audit.sh full
```

- 需要真实 TSF 注册的端到端测试见 `源码/scripts/e2e.sh` 与 `PP_RUN_E2E=1 bash scripts/check.sh`；测试会临时注册测试 DLL，请确保了解其对本机输入法注册表的影响，并在测试后恢复正常安装。
- 仅测试/开发时使用 `pp-tsf` 的 `test-overrides` 特性；不要为发布构建开启它。
- 涉及界面/交互的改动请附截图或录屏，并说明验证的宿主、DPI 与 Windows 版本。

## 提交 Pull Request

1. 从默认分支创建主题分支，一次 PR 聚焦一个问题。
2. 遵循现有模块边界与 Rust 风格；不要顺手重构无关代码。
3. 新增或修复行为须附带测试；不能只改文档或只跑 Happy Path。
4. 运行 `bash scripts/check.sh` 并说明结果；如受环境限制未运行某项，明确标注「未验证」。
5. 更新 `源码/CHANGELOG.md` 的 `[未发布]` 小节，说明新增、变更、修复、移除及安全影响。
6. 如有界面变化，更新 README 或帮助文案中的相关描述。

提交信息建议使用 Conventional Commits 风格：`feat:`、`fix:`、`docs:`、`test:`、`refactor:`、`chore:`。

## 版本与发布流程

- 基础版本号遵循语义化版本（SemVer，`MAJOR.MINOR.PATCH`）：
  - 仅包含向后兼容的 bug 修复：升 PATCH（如 `1.0.1`）；
  - 包含向后兼容的新功能：升 MINOR（如 `1.1.0`）；
  - 包含不兼容变更：升 MAJOR（如 `2.0.0`）。
- 发布标签中的 `-open.N` 是公开渠道构建序号，不替代基础版本号；发版前先确定基础版本是否升级，再同步更新版本文件。
- 大版本升级（如 `1.x → 2.x`）须在发布前确认。
- 发布前同步更新：`源码/Cargo.toml` 的 `[workspace.package].version`、`源码/installer/PengPaiWubi.iss` 的默认 `MyAppVersion`（构建脚本会从 Cargo.toml 注入实际版本）、`源码/Cargo.lock`、`源码/fuzz/Cargo.lock`；版本号若改变默认空种子元数据，需重新生成并更新 `源码/scripts/open-seed.sha256`。
- 将 `源码/CHANGELOG.md` 的 `[未发布]` 条目整理为带日期的新版本小节，并在提交/标签中保持一致。
- 运行完整检查、审计与安装包构建；记录产物校验和与已知限制。
- 发布标签建议使用 `vX.Y.Z`，并附对应更新日志。

## 数据与第三方材料

- 新增或替换词表、拼音表、图标、字体等必须说明来源、版本、许可证与修改内容，并更新 `源码/data/LICENSES/README.md` 与 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
- 不要提交来源不明、许可不明或来自第三方商业输入法安装包的词库、皮肤、图标、截图或配置文件。
- 不要提交带测试覆盖/临时 trace 的发布 DLL。
- 新增第三方 Rust 依赖前请说明必要性并保持版本锁定；更新 `源码/Cargo.lock`。

## 许可

除非你明确声明，否则你提交的贡献将按 GPL-3.0-only 许可，与本项目 [LICENSE](LICENSE) 一致。提交即表示你有权按此许可提供该贡献。
