# 参与贡献

winMoos 仍是早期预览项目。先阅读 [README](README.md) 的安全边界和已知问题。安全漏洞请按 [SECURITY.md](SECURITY.md) 处理，不在公开 Issue / PR 中披露利用细节。

## 提问与修改

- 普通问题请提供应用版本、Windows 10 / 11 版本、目标应用及版本、最小复现步骤、预期与实际结果，并说明是否使用同类滚轮工具。
- 不要公开整份配置、原始输入记录、用户名、个人路径、窗口内容、令牌或凭据。截图及最小配置片段先脱敏；无需提交诊断文件即可报告问题。
- 修改应聚焦单一问题；涉及行为、兼容性或配置 schema 的变化，先讨论边界并更新测试与文档。不要将尚未复现或验证的静态问题标记为已修复。
- 不提交 `target`、本机产物、个人配置及诊断数据。第三方代码、字体或资源需保留对应许可证和通知。

## 本地验证

需要 Windows x64、Rust MSVC（以 `rust-toolchain.toml` 为准）、Microsoft C++ Build Tools 和 Windows SDK。在项目根目录执行：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build.ps1 -Action verify
# 打包 / 元数据契约测试：不构建、不联网、不启动 GUI
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-package.ps1
```

该入口依次执行 rustfmt、严格 Clippy、单元测试和 Release 构建，使用锁文件。修改依赖后用 `-Action sync` 更新 `Cargo.lock` 并检查差异；首次安装工具链或获取依赖需要联网。

```powershell
# 隔离配置的设置窗口 / IPC 冒烟；不代替真实鼠标体验验收
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\smoke.ps1

# 先退出所有现有 winMoos 进程；用实际构建文件路径替换参数占位值
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-upgrade.ps1 -PreviousExe '旧exe完整路径' -UpdatedExe '新exe完整路径'
```

升级演练使用隔离 APPDATA、固定测试路径，检查退出、替换及配置哈希，不修改真实自启动项；存在已有进程时不要运行。真实手感、排除策略、管理员窗口、锁屏 / 休眠及长时间运行需另外人工验证。更新模块单元测试应使用受控响应，不依赖真实 GitHub；未配置仓库时必须零联网。

PR 中写明实际执行的命令、结果和未执行项，不把模拟结果写成真实在线或桌面验收。

## 版本与发布

1. `Cargo.toml` 的 `package.version` 是唯一手工维护的应用版本；同步锁文件并将 Unreleased 归档为对应 CHANGELOG 版本，说明兼容性变化。遵循 SemVer，预发布使用 `-rc.N` 等后缀。
2. 确认 `[package.metadata.winmoos] github-repository` 为官方仓库 `Uyoahz26/winMoos`；版本、文件资源和 `--version` 应一致。
3. 运行完整验证，再执行 `scripts\package.ps1`。默认验证后打包到 `artifacts\<version>\`；默认离线，显式 `-AllowNetwork` 仅允许本次构建 / 许可生成联网，不会安装缺失工具。固定 cargo-about `0.9.3`，需单独运行 `scripts\install-release-tools.ps1` 下载并校验（安装命令会联网）；可用 `-CargoAboutPath` 指定工具，`-OutputRoot` 指定输出根目录，`-VerifyOnly` 校验已有包。
4. 解压检查包内固定 `winMoos.exe`、README、CHANGELOG、LICENSE、`THIRD-PARTY-LICENSES.html`，人工核对许可和嵌入字体通知。复算 `SHA256SUMS.txt` 中最终 zip 的哈希，确认无配置、诊断数据或本机信息。
5. 创建与 Cargo 版本对应的 `v<version>` tag 后，工作流只生成 Draft Release，预发布标签应标为 prerelease。检查资产、版本、说明及升级路径后，再手动公开；不要静默替换已公开资产。
