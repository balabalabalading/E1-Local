# 本机 Debug 安装

普通开发构建 `desktop/macos/build.sh --debug` 在构建目录临时签名，不调用个人证书。需要在本机跨版本复用辅助功能授权时，请先退出所有 E1 Local 实例，在仓库根目录运行以下命令。

```sh
desktop/macos/build.sh --install-debug
open "$HOME/Applications/E1 Local Debug.app"
```

此命令仅用于本机受信任的源码。它要求 `/Applications/E1 Local.app` 是有效的 Developer ID 版本，并且钥匙串可用对应的签名私钥。脚本按正式版的证书指纹签名、校验身份，再替换个人应用目录中的 Debug 版。签名失败不会降级为临时签名。正式版不变，不提交公证或发布。Debug 包含本机语音日志和调试符号，请勿分发。

两版使用同一应用标识和用户配置，不要同时运行。相同的签名要求有助于保留已有授权，不会授予新权限。首次使用实体按键时，若应用提示未授权，请在系统设置的「隐私与安全性 → 辅助功能」中允许此开发版。仅使用语音输入软件的键盘快捷键无需辅助功能权限。

每个输出位置仅保留一个由脚本管理的上一版备份，存放在应用旁的隐藏目录 `.<应用文件名>.previous` 中。如需恢复，退出应用后将其中的 `previous.bundle-backup` 复制到原位置，并恢复原应用文件名。历史构建脚本遗留的目录不会自动删除。

## 本机检查安装镜像

在 Apple 芯片 Mac 上从仓库根目录运行以下命令。首次打包需要 SwiftPM 下载 [SwiftyDMG](https://github.com/chocoford/SwiftyDMG) 使用的 Finder 布局库 [DSStoreKit](Tools/Installer/THIRD-PARTY.md)。打包工具固定依赖版本，在本机绘制背景并写入图标位置。应用本身不链接该库。

```sh
desktop/macos/build.sh --release
bash desktop/macos/Tests/test_installer.sh
```

测试仅创建临时签名的镜像，压缩后以只读方式重新挂载，检查窗口、背景别名、图标位置、应用内容与签名、应用程序文件夹链接、使用指南和 SHA-256 校验和。测试结束后卸载并清理临时镜像。脚本不会打开 Finder 窗口或安装应用。

需要留存本地审查包时，仍使用 `desktop/macos/package-local.sh 新输出目录` 并设置 `E1_SIGN_IDENTITY`。该流程要求 Developer ID 签名，不会自动提交公证或发布。
