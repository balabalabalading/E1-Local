# 参与 E1 Local

本项目聚焦 E1 的本地文件同步和外接麦克风。提交问题时请说明应用版本、构建号、系统版本、连接方式、操作步骤与实际结果。语音问题请注明所使用的软件及版本、触发方式、快捷键映射、音频通道、按键接管状态，以及 E1 是否刚锁屏或休眠。隐私和安全问题请按 [安全报告说明](SECURITY.md) 私下联系。

## 分支与提交

`main` 保存发布基线。首次公开后再建立 `develop`。日常功能与修复从 `develop` 创建短期工作分支，以 PR 提交到 `develop`。发布时通过 `develop` 到 `main` 的 PR 汇总验收。不向这两个分支直接提交。发布准备期间只接收当前范围内的阻断问题。

每个改动围绕一个可复现的问题，先提供失败测试或复现步骤，再给出修复与同条件验证。PR 中列明影响范围、已运行的检查、尚待实机验证的部分和回退方法。

## 在 Mac 上验证

使用 Apple 芯片 Mac、Xcode 的 Swift 6 工具链、Rust 1.95.0 和 Python 3.11 或更新版本。首次构建需要下载锁定的源码包，详见[开发说明](docs/development/native-macos.md#本地构建)。

```sh
desktop/macos/test-runtime.sh
desktop/macos/test.sh --render
desktop/macos/build.sh --release
E1_TEST_APP="$PWD/desktop/macos/target/release/E1 Local.app" python3.11 desktop/macos/Tests/test_release.py
```

日常开发使用 `desktop/macos/build.sh`，默认生成含[本机语音日志](docs/development/native-macos.md#debug-语音日志)的 Debug 应用。发行验证必须显式选择 `--release`。

### CI 和本地验收范围

PR 在一台 Mac 上先编译并渲染合成界面，再检查离线协议、状态转换、文件完整性和本机回环通信，最后验证普通构建、临时签名、发行内容和源码导出。CI 使用 `desktop/macos/test-runtime.sh --ci`，覆盖断点续传、取消、身份错误和零时限等功能。

输入法短暂关闭后重新打开时，CI 通过 `desktop/macos/test.sh --ci --render` 检查立即打开、取消待关闭事件、实际关闭回调和重置。提交前本地必跑 `desktop/macos/test.sh --render`，额外用原有的 40、220、280 和 230 毫秒等待检查真实时序。主线程调度延迟会影响这些固定时间点的断言。

提交前在本地必跑不带参数的 `desktop/macos/test-runtime.sh`。它在 CI 范围之外还运行 `local_timing` 组，验证传输模块和任务管理模块各自的五次探测恢复，以及离线重连截止和迟到响应。这四项比较真实休眠与毫秒级时限，云端机器的调度延迟会影响结果。单独复查时，在 `desktop/transfer` 和 `desktop/runtime` 分别执行 `cargo test --locked local_timing::`。

真实录音笔、蓝牙与 Wi-Fi 切换、不同语音输入软件的兼容性和辅助功能授权需要在本地验收。首帧延迟、音频质量、休眠恢复和长时间负载也应在目标设备上测量。可选 `--build-hardware` 仅生成手动调用的硬件测试工具。CI 不使用发行身份或公证凭据。

## 设备和数据

不要让首次启动自动修改设备、安装驱动、开始采音或更换系统默认输入。设备写入需要明确授权、可验证的目标和恢复路径。请勿提交原厂固件、个人路径、网络信息、录音、完整配置、密钥或真实设备截图。复现尽量使用合成样本。不得为测试删除现有录音或覆盖原厂程序。

提交的自有代码遵循项目 [MIT 许可证](LICENSE)。引入依赖时需保留来源、锁定版本及适用的版权和许可原文。
