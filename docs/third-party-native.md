# 原生 Mac 版第三方声明

E1 Local 自有的 Swift、Rust 和设备服务代码采用 [MIT 许可证](../LICENSE)。依赖、随附的许可原文和上游源码保留原许可。应用不随附搜狗固件、第三方语音输入软件、BlackHole 或语音模型。

## 在安装包中查看

在 Finder 中右键点 E1 Local，选「显示包内容」，进入 `Contents/Resources`。项目许可位于 `LICENSE.txt`，阅读入口是 `THIRD-PARTY-NOTICES.txt`。其余材料在 `ThirdParty` 中。

- `index.json` 记录两个目标的依赖版本、仓库、来源链接、Cargo 锁定摘要和许可文件摘要。构建 5 的 Apple Silicon 图有 106 项，E1 的 Linux AArch64 图有 20 项，两组有重叠。此为普通依赖图的保守范围，链接器可能裁去未使用的代码。
- `texts` 保留锁定归档中的许可和声明，包括 ring 的多份嵌套文本。缺少命名许可文件的包按归档校验值、VCS 提交和确切路径核对 `supplemental` 下的材料，保留原始缺口与审核标记。dasp_sample 与 yasna 使用随附的 MIT 文本。
- `objc2` 提供 MIT 条款和归属说明，配合各版本的上游 LICENSE.md 阅读。对提供许可选项的 objc2 系列组件采用 MIT。上游说明也讨论了从 Apple SDK 生成的绑定，应用不会分发 Apple SDK。上述清单是工程核验记录，不构成对上游授权范围的独立法律判断。
- `sources/option-ext-0.2.0.crate` 是 [option-ext 0.2.0 的原始源码归档](https://static.crates.io/crates/option-ext/option-ext-0.2.0.crate)，与 Cargo.lock 的 SHA-256 相同。它遵循 [MPL 2.0](https://www.mozilla.org/en-US/MPL/2.0/)，可用 `tar -xzf` 在新目录解开。应用未修改这份源码。
- `rust/COPYRIGHT-library.html` 来自实际使用的 Rust 工具链。设备程序为静态链接，附带 `musl/COPYRIGHT`。Rust 1.95.0 的[交叉构建脚本](https://github.com/rust-lang/rust/blob/1.95.0/src/ci/docker/scripts/musl.sh)使用 musl 1.2.5。许可原文取自 Zig 0.15.2 附带的同名文件，与 [Buildroot 记录的 SHA-256](https://github.com/buildroot/buildroot/blob/2024.05/package/musl/musl.hash) 一致。

## 重新核验

`desktop/macos/build.sh --release` 会先取回两套锁定归档，再离线生成声明。若要重做审查，可在完成构建后使用空的新路径。

```sh
review=$(mktemp -d)
python3.11 desktop/macos/Tools/notices.py "$review/ThirdParty"
E1_TEST_APP="$PWD/desktop/macos/target/release/E1 Local.app" python3.11 desktop/macos/Tests/test_release.py
```

生成器复用 `desktop/app/tools/generate-third-party.py` 中的依赖分类和完整性校验，以及 `desktop/app/third-party/supplemental` 中的上游资料。原生主程序不依赖 Node、Tauri 或 Python 运行环境。
