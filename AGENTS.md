# WinCenter 开发指南

WinCenter 是用 Rust 和 CPUI 编写的 Windows 桌面工具。Cargo 项目位于 `rust/`，应用入口为 `rust/src/main.rs`。

## 代码组织

- `view.rs` 和 `dialogs.rs` 绘制主界面和对话框。`model.rs` 处理界面状态和操作，`worker.rs` 在后台扫描和调整窗口。
- `desktop.rs` 管理单实例、托盘、热键和开机启动。`win32.rs` 封装窗口与显示器操作，`icons.rs` 读取应用图标。
- `config.rs` 管理配置、预设和尺寸计算，`history.rs` 管理撤销与重做。集成测试通过 `lib.rs` 访问共用模块。
- `rust/build.rs` 将根目录的 `wincenter.ico` 嵌入可执行文件，`main.rs` 通过 `include_bytes!` 嵌入 `rust/ui/wincenter.png` 作为窗口和托盘图标。

使用四个空格缩进，函数和变量用 `snake_case`，类型用 `UpperCamelCase`。注释、文档和界面文案使用中文。

## 构建与验证

在 Windows 桌面环境中安装 Rust、Cargo 和对应的链接器及资源编译器。从托盘退出 WinCenter 后，在仓库根目录用 PowerShell 运行以下命令。

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File rust\build.ps1
cargo test --locked --manifest-path rust\Cargo.toml --target-dir rust\target\cpui -- --test-threads=1
.\rust\target\cpui\release\WinCenter-CPUI.exe --selftest | Out-Host
```

修改窗口定位、尺寸、DPI 或热键逻辑后，运行上述测试和自检。将计算与状态的边界用例加入对应模块的单元测试。需要真实窗口的用例放在 `rust/tests/geometry.rs`，在独立桌面上操作测试创建的窗口。

用 `.\WinCenter-CPUI.bat` 手动验证界面。启动器仅在可执行文件缺失时自动构建，修改源码后请先重新构建。

## 提交与评审

提交说明用简短的中文概括改动。提交依赖变更时同步更新 `rust/Cargo.lock`。本地工具链 `.tools/`、构建产物 `rust/target/` 和运行时配置 `config.json` 均由 Git 忽略。

拉取请求中说明用户可见的变化、测试结果和手动验证步骤，关联相关问题。修改界面时附上截图。
