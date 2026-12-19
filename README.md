# E1 Local

E1 Local 是常驻菜单栏的 macOS 应用，可通过蓝牙直连或局域网 Wi-Fi 同步搜狗 E1 的录音，也可把 E1 用作微信输入法的麦克风。

适用于 Apple 芯片 Mac，系统需为 macOS 14 或更高版本。实时语音目前仅支持微信输入法。E1 Local 是非官方独立开源项目，与搜狗、腾讯无隶属关系。

<img src="docs/images/menu.png" width="360" alt="E1 Local 菜单栏面板，显示设备、双通道、语音输入和录音库">

## 下载与安装

可在 [GitHub Releases](https://github.com/balabalabalading/E1-Local/releases) 的版本附件中选择 Apple Silicon 的 `.dmg`。打开镜像，将 E1 Local 拖入「应用程序」。

当前 `0.2.0-beta.2`（构建 8）已通过 Developer ID 签名与 Apple 公证，可[直接下载预发布包](https://github.com/balabalabalading/E1-Local/releases/tag/v0.2.0-beta.2)。开发者可以[从源码构建应用](docs/native-macos.md#本地构建)。本文截图使用示例数据。

## 首次连接

用 USB 数据线直连已解锁的 E1，在「使用指南」打开「第一次连接 E1」。在录音笔的「通用设置 → 关于本机」依次点击「MAC 地址」8 下、「SN 号」3 下、「MAC 地址」2 下，再进入「开发者模式 → 基本设置」打开「adb」。指南内也可观看演示。

点「检测 ADB」。出现「ADB 已开启，等待授权」时，点「检查安装计划」，按提示在 E1 上允许本机 USB 调试。显示「ADB 已连通」后，核对设备和变更范围，再确认安装设备服务。配对成功后可日常无线使用。点菜单栏面板底部的「使用指南」可重新打开指南。

<img src="docs/images/guide-connect.png" width="680" alt="首次连接指南，显示 ADB 开启顺序、检测结果和设备设置入口">

## 同步和管理录音

蓝牙直连无需共同局域网。批量传输建议让 Mac 和 E1 接入可互访的同一个 Wi-Fi。在「设置 → 文件与同步」选择 Mac 或外接磁盘上的目录，在「录音库」选中录音并同步。同步会校验副本并保留 E1 原件。「自动同步新录音」默认关闭，开启后只处理此后完成的录音。外接盘离线时暂停写入，重新接入原盘后再试。

在录音库中选中单条已同步录音，可将 Mac 副本移到废纸篓。E1 原件会保留，原件仍在时可手动重新同步。详见[同步与删除](docs/native-macos.md#同步与删除)。

<img src="docs/images/guide-files.png" width="680" alt="文件同步指南，介绍保存位置、导入已有录音和自动同步">

## 语音输入

单独同步录音无需配置麦克风。语音输入请另行安装微信输入法和 [BlackHole 2ch](https://github.com/ExistentialAudio/BlackHole#installation-instructions)，在「设置 → 语音输入」和微信输入法中选择同一通道。如果输入法跟随系统，请在 macOS「声音 → 输入」中选择 BlackHole 2ch，保留原输出设备。

- 用 E1 收音时，在「设置 → 语音输入」打开「微信语音输入快捷键」。键盘快捷键照常使用。只有微信输入法打开所选通道时，E1 才开始传音。
- 要用 E1 控制微信输入法，在「设置 → 实体按键」允许辅助功能，点击「编辑」把录音与暂停键和 MARK 键设成与微信输入法相同的快捷键，再开启「使用 E1 实体按键」。录音与暂停键对应「持续说话」，按一次开始，再按一次结束。MARK 键对应「按住说话」，松开结束。STOP 键默认发送回车（Return）。三个按键都可单独编辑，若要将回车分配给其他按键，请先为 STOP 键选择另一个快捷键。

按键只发送快捷键。要同时用 E1 控制和收音，请打开两个开关。看到「E1 按键由 Mac 接管」后，在指南的「语音输入 → 试一试」文本框里即可测试识别结果。接管期间，除锁屏键外的 E1 按键原机功能会暂停。E1 负责拾音，识别、上屏和文字整理由微信输入法处理。当前只支持微信输入法，后续计划适配更多工具。E1 锁屏后可能仍能输入，失效时先唤醒 E1，等 Mac 重新接管 E1 按键，避免触发原机录音。

<img src="docs/images/guide-voice.png" width="680" alt="语音输入指南，显示两种输入方式和可直接使用的测试框">

## 数据与卸载

E1 Local 不会把实时音频另存为录音，也不会自动切换 macOS 默认音频设备。只移除 Mac 应用不会卸载录音笔上的设备服务。要移除设备服务，请先保留配对资料，再按维护说明操作。报告问题时请勿附带录音、设备标识、配对文件或日志原件。[维护与恢复](docs/native-macos.md#维护与恢复)

[完整使用与构建说明](docs/native-macos.md) · [验证记录](docs/native-validation.md) · [贡献指南](CONTRIBUTING.md) · [安全报告](SECURITY.md) · [变更记录](CHANGELOG.md)

© 2026 huuuuuuho。项目自有代码采用 [MIT 许可证](LICENSE)。[第三方声明](docs/third-party-native.md)随应用提供。
