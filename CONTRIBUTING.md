# 参与 E1 Local

本项目聚焦 E1 的本地文件同步和外接麦克风。提交问题时请说明应用版本、构建号、系统版本、连接方式、操作步骤与实际结果。语音问题请区分微信输入法快捷键、录音与暂停键和 MARK 键，注明应用显示的音频通道和按键状态、E1 是否刚锁屏或休眠，以及所选虚拟声卡。隐私和安全问题请按 [安全报告说明](SECURITY.md) 私下联系。

## 分支与提交

`main` 保存发布基线。首次公开后再建立 `develop`。日常功能与修复从 `develop` 创建短期工作分支，以 PR 提交到 `develop`。发布时通过 `develop` 到 `main` 的 PR 汇总验收。不向这两个分支直接提交。发布准备期间只接收当前范围内的阻断问题。

每个改动围绕一个可复现的问题，先提供失败测试或复现步骤，再给出修复与同条件验证。PR 中列明影响范围、已运行的检查、尚待实机验证的部分和回退方法。

## 在 Mac 上验证

使用 Apple 芯片 Mac、Xcode 的 Swift 6 工具链、Rust 1.95.0 和 Python 3.11 或更新版本。首次构建需要下载锁定的源码包，详见[开发说明](docs/native-macos.md#本地构建)。

```sh
desktop/macos/test-runtime.sh
desktop/macos/test.sh --render
desktop/macos/build.sh
E1_TEST_APP="$PWD/desktop/macos/target/release/E1 Local.app" python3.11 desktop/macos/Tests/test_release.py
```

测试使用合成数据和本机回环连接。可选 `--build-hardware` 会额外生成手动调用的硬件测试工具。CI 不使用真实录音笔、辅助功能授权、发行身份或公证凭据。

## 设备和数据

不要让首次启动自动修改设备、安装驱动、开始采音或更换系统默认输入。设备写入需要明确授权、可验证的目标和恢复路径。请勿提交原厂固件、个人路径、网络信息、录音、完整配置、密钥或真实设备截图。复现尽量使用合成样本。不得为测试删除现有录音或覆盖原厂程序。

提交的自有代码遵循项目 [MIT 许可证](LICENSE)。引入依赖时需保留来源、锁定版本及适用的版权和许可原文。
