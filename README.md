# E1 Local

E1 Local 是一款常驻菜单栏的 macOS 应用，可通过蓝牙直连或局域网 Wi-Fi 同步搜狗 E1 的录音，将 E1 用作无线麦克风，并将实体按键映射为键盘快捷键。

适用于 Apple 芯片 Mac，系统需为 macOS 14 或更高版本。开发版通过 BlackHole 2ch 虚拟声卡提供语音输入，可配合支持该通道的语音输入软件使用。E1 Local 是非官方独立开源项目，与搜狗、腾讯无隶属关系。

<img src="docs/images/menu.png" width="360" alt="E1 Local 菜单栏面板，显示设备、双通道、语音输入和录音库">

## 下载与安装

可在 [GitHub Releases](https://github.com/balabalabalading/E1-Local/releases) 的版本附件中选择 Apple Silicon 的 `.dmg`。打开镜像，将 E1 Local 拖入「应用程序」。

当前 `0.2.0-beta.2`（构建 8）已通过 Developer ID 签名与 Apple 公证，可[直接下载预发布包](https://github.com/balabalabalading/E1-Local/releases/tag/v0.2.0-beta.2)。开发者可以[从源码构建应用](docs/development/native-macos.md#本地构建)。下文说明和示例截图对应开发版。已发布的构建 8 仍只跟随微信输入法收音。独立仓库包含原生 Mac 应用的构建入口，无需本机父目录中的历史原型。

## 首次连接

用 USB 数据线直连已解锁的 E1，在「使用指南」打开「第一次连接 E1」。在录音笔的「通用设置 → 关于本机」依次点击「MAC 地址」8 下、「SN 号」3 下、「MAC 地址」2 下，再进入「开发者模式 → 基本设置」打开「adb」。指南内也可观看演示。

点「检测 ADB」。出现「ADB 已开启，等待授权」时，点「检查安装计划」，按提示在 E1 上允许本机 USB 调试。显示「ADB 已连通」后，核对设备和变更范围，再确认安装设备服务。配对成功后可日常无线使用。点菜单栏面板底部的「使用指南」可重新打开指南。

<img src="docs/images/guide-connect.png" width="680" alt="首次连接指南，显示 ADB 开启顺序、检测结果和设备设置入口">

## 同步和管理录音

蓝牙直连无需共同局域网。批量传输建议让 Mac 和 E1 接入可互访的同一个 Wi-Fi。在「设置 → 文件与同步」选择 Mac 或外接磁盘上的目录，在「录音库」选中录音并同步。同步会校验副本并保留 E1 原件。「自动同步新录音」默认关闭，开启后只处理此后完成的录音。外接盘离线时暂停写入，重新接入原盘后再试。

在录音库中选中单条已同步录音，可将 Mac 副本移到废纸篓。E1 原件会保留，原件仍在时可手动重新同步。详见[同步与删除](docs/development/native-macos.md#同步与删除)。

<img src="docs/images/guide-files.png" width="680" alt="文件同步指南，介绍保存位置、导入已有录音和自动同步">

## 语音输入

单独同步录音无需配置麦克风。如需使用 E1 收音，请安装 [BlackHole 2ch](https://github.com/ExistentialAudio/BlackHole#installation-instructions)，并在 E1 Local 和语音输入软件中选择同一通道。如果软件使用系统默认麦克风，请在 macOS「声音 → 输入」中选择 BlackHole 2ch，保留原输出设备。

- 在「设置 → 语音输入」开启「语音输入快捷键」，即可通过语音输入软件原有的键盘快捷键触发收音。
- 如需通过 E1 实体按键控制语音输入，请在「设置 → 实体按键」允许辅助功能，将对应按键映射为语音输入软件的快捷键，再开启「使用 E1 实体按键」。以微信输入法为例，可将录音与暂停键映射为「持续说话」，STOP 键映射为回车，MARK 键映射为「按住说话」。左侧音量加、减键也可单独映射，默认不发送快捷键。

按键只发送快捷键。要同时用 E1 控制和收音，请打开两个开关。看到「E1 按键由 Mac 接管」后，在指南的「语音输入 → 试一试」文本框里即可测试识别结果。接管期间，除锁屏键外的 E1 按键原机功能会暂停。E1 负责收音，E1 Local 负责音频传输和按键映射。语音识别、文字上屏和文字整理由所使用的软件负责。E1 锁屏后可能仍能输入，失效时先唤醒 E1，等 Mac 重新接管 E1 按键，避免触发原机录音。

从仅支持微信输入法的版本升级后，如需继续使用 E1 收音，请重新开启「语音输入快捷键」。新版会响应任何软件对所选通道的读取。原有配对、声卡选择和实体按键设置保留。

部分软件会持续占用麦克风，即使当前没有进行语音识别，E1 也可能持续收音。实际表现取决于软件对麦克风的使用方式。

<img src="docs/images/guide-voice.png" width="680" alt="语音输入指南，显示两种输入方式和可直接使用的测试框">

## 数据与卸载

E1 Local 不会把实时音频另存为录音，也不会自动切换 macOS 默认音频设备。只移除 Mac 应用不会卸载录音笔上的设备服务。要移除设备服务，请先保留配对资料，再按维护说明操作。报告问题时请勿附带录音、设备标识、配对文件或日志原件。[维护与恢复](docs/development/native-macos.md#维护与恢复)

[文档索引](docs/README.md) · [完整使用与构建说明](docs/development/native-macos.md) · [验证记录](docs/validation/native-validation.md) · [贡献指南](CONTRIBUTING.md) · [安全报告](SECURITY.md) · [变更记录](CHANGELOG.md)

© 2026 huuuuuuho。项目自有代码采用 [MIT 许可证](LICENSE)。[第三方声明](docs/legal/third-party-native.md)随应用提供。
