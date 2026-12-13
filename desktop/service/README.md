# e1-service

原生 Rust userdata 服务事务库，供桌面应用的后台任务调用。构造库对象不枚举 USB、不初始化密钥、不访问设备；实际操作只能由调用者明确调用入口触发。产品路径不运行 Python、rsadb CLI 或本机 shell。

## API

- `plan()`：无 I/O 的安装变更单，不含凭据。
- `NativeRemote::new(e1_usb::UsbSession)`：接收调用者已授权、已连接的原生 USB session。
- `Paths::in_directory(path)`：明确选择本机私有状态目录；使用与原型相同的 `persistent-install.json` 和 `wifi-session.json` 文件名。调用者负责平台 AppData 位置，不自动访问其他用户目录。
- `Payloads::new(agent, supervisor, hook_template)`：使用应用自身构建并打包的 helper、`device/service/supervisor.sh` 与 `boot-hook.sh.in`。这些是受信任的应用代码输入，不能来自前端自由文本、未验证下载或用户录音。
- `Installer::inspect(expected_fingerprint)`：只读设备预检，不写设备、安装记录或配对；本机可能创建稳定的事务锁文件。
- `Installer::{install,resume,disable,uninstall}(expected_fingerprint)`：显式操作。返回 `InstallationStatus`，其中只有阶段、主机地址、自有目录和目录是否保留等可显示信息。

示例（调用者先通过 `e1-usb` 连接，处理用户的 USB 授权等待）：

```rust,ignore
let remote = e1_service::NativeRemote::new(usb_session);
let paths = e1_service::Paths::in_directory(&private_app_data);
let payloads = e1_service::Payloads::new(agent_bytes, supervisor_bytes, hook_template)?;
let installer = e1_service::Installer::new(&remote, paths, payloads)?;
let checked = installer.inspect(&expected_fingerprint).await?;
// 用户在桌面引导中确认具体计划后，才调用：
let installed = installer.install(&expected_fingerprint).await?;
```

不要把 `PairingConfig` 或安装记录传到 IPC/日志中；它们包含令牌。此类型没有 `Debug`，仅为磁盘兼容性提供 serde。上层传输可使用 `PairingConfig::client()` 而不取出令牌。公开操作返回的状态不含令牌或原始设备错误。

## 路径与所有权

仅新增随机 `/userdata/.e1-local-agent-<16hex>/` 目录与 `/data/cfg/rockchip_test/auto_reboot.sh`。预检确认 `/data`、`/data/cfg` 和已有 hook 父目录的规范路径都在预期 userdata 中；完整比对已支持的原厂启动脚本，拒绝 OEM 入口、未知 hook、符号链接或异常父目录。不会写 `/etc`、`/oem`、录音或电源设置。

上传先进入自有目录中的随机 staging 文件；完整 SHA-256 符合后，以 `ln -T` 发布到新名字，不覆盖已有对象。全部载荷和入口兼容性检查完成后，才发布 hook 和退役同指纹的旧临时服务。持久服务必须完成新配对的 TCP v2 身份验证和业务 PING，才能登记成功。

重复 `install` 只恢复已有自有安装，不替换已登记 helper，因此此库当前不是升级器。上层升级必须先完成明确的卸载/安装事务。`resume` 通过 USB 读取当前 Wi-Fi IP，不沿用首次安装缓存地址。

## 失败与恢复

- 发布 hook 前失败：核对并清理本次自有文件；不退休原临时服务。清理不能确认时保留 journal，返回 `RollbackIncomplete`。
- 发布 hook 后失败：移除启用标记、停止自有进程，保留完整 staging、hook 与 `recovery-needed` 记录。通过同设备 USB `resume` 或 `uninstall` 恢复。失败不会返回成功。
- 显式 `disable`：停用但保留配对与安装文件。运行时路径出现未知类型时，在删除之前拒绝。
- `uninstall`：预先验证全部自有载荷和入口，先写 `uninstalling` 阶段再停止、删除。中途失败保留记录；下次只校验和删除尚存的自有文件。修改过的文件或入口会被保留并阻止清理。陌生附加文件不递归删除，非空目录保留并在结果中明确标示。

journal 的 owner、config、previousConfig、hashes、hookHash、manifestHash、createdDirectory/Parent 和 retiredTemporary 字段与 Python 原型兼容；未知注解字段保留。新 `uninstalling` 阶段仅供继续卸载，不能恢复采音或启动服务。

安装锁使用 `persistent-install.lock`，配对锁使用 `wifi-session.json.lock`，与 Python 原型的稳定 sidecar 锁兼容。Unix 上凭据、记录和锁均为 0600；更新使用同目录临时文件、fsync 和原子替换。Windows 状态目录应位于当前用户受 ACL 保护的 AppData；本库不会授予额外用户访问，也不会安装/替换 WinUSB 驱动。

首次安装和恢复的健康门需要应用已有本地网络访问权限，以及 E1 已连接可互访的私有 IPv4 局域网。健康门失败会停用新服务。上层应在引导中处理网络权限，不应靠反复安装绕过权限问题。

## 显式硬件验收示例

`examples/manage.rs` 默认不执行任何操作，只显示用法。调用时必须同时指定动作、绝对状态目录和绝对 payload 仓库根目录：

```sh
cargo run --locked --manifest-path desktop/service/Cargo.toml --example manage -- inspect "/absolute/private/state" "/absolute/repository"
```

允许动作只有 `inspect`、`resume`、`disable`、`install`、`uninstall`，没有默认的写操作。状态目录必须已有 `adbkey`；示例不会创建密钥。payload 根目录必须包含 `mac/vendor/e1-wifi-agent-linux-aarch64`、`device/service/supervisor.sh` 和 `device/service/boot-hook.sh.in`。

预期设备指纹从该目录现有 `wifi-session.json` 和 `persistent-install.json` 中读取，两份记录都存在时必须一致。完全没有记录的首次安装必须额外指定 `--expected <64位小写hex设备指纹>`，不能只因当前连接了一台 USB 设备就信任它。显式指纹与已有记录也必须一致。选定 E1 的 USB 指纹不符时，在打开 ADB session 前拒绝。输出仅动作和阶段，不打印令牌、完整记录或 USB 序列号。

先用 `inspect` 验收；其他动作只应在用户已授权该具体安装/恢复计划后明确执行。示例中的原生库入口和产品代码相同，示例不是额外的安装后门。其参数/身份测试不打开设备。

## 验证

```sh
cargo test --locked --manifest-path desktop/service/Cargo.toml
cargo clippy --locked --manifest-path desktop/service/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path desktop/service/Cargo.toml --check
```

11 项 fake-Remote 事务测试覆盖身份/入口零写拒绝、userdata 别名、staging 失败、业务健康失败后停用和恢复、DHCP 换 IP、重复安装、原型记录兼容、安装锁、陌生文件保留、运行时符号链接及中断卸载恢复。初始 API 缺失，以及恢复标记失败、卸载中断和运行时类型冲突的失败基线均实际执行过。

这些是本地事务验证。尚未执行本库的 E1 实机 inspect/安装/恢复/卸载、真实 USB 上传失败、设备重启或 Windows 构建/驱动验收；需要主代理独立审核后再做。

显式 `manage` 示例另有 3 项参数与身份门测试通过。已执行 `cargo check --locked --target x86_64-pc-windows-msvc --all-targets`，包含库、示例和测试源码，结果通过；这不等于在 Windows 上完成链接、运行、WinUSB 驱动或设备验收。

## 显式 fresh TLS 安装（TLS-B3a）

`TlsInstaller::new(remote, paths, TlsPayloads::new(tls_helper_bytes)?)` 是独立入口，提供 `inspect`、`install`、`resume`、`disable` 与显式 `rollback`。不能传入旧 `Payloads`。TLS supervisor 和 boot hook 模板由本库固定内嵌；supervisor 只以 `--transport tls` 和 DER 证书/PKCS8 参数启动 helper。候选二进制是否真正支持 TLS，最终由真实 TLS 健康门判断，不靠文件名猜测。

`install`/`rollback` **只支持没有旧持久安装/配对的 fresh 场景**。存在 v2 persistent journal 或任何已有不同配对时，在设备写入前拒绝；升级必须走下述独立 TLS-B3b API，不能通过先卸载绕过。所有旧 `Installer` 操作取得原安装锁后，都会明确检查 TLS sidecar，存在时拒绝，即使新 hook 还没发布也不会并行改变旧状态。`examples/manage.rs` 仍是旧 API 的验收工具，不能用它安装 TLS。

`PairingConfig` 显式支持 protocol 3：`tlsCaDer` 为共享 `e1-pairing::validate_peer` 验证的 canonical standard base64 DER，`tlsServerName` 精确为 `e1-<fingerprint 前32位>.local`。TLS 字段在 v1/v2 中出现（包括 null）会拒绝；v3 缺失或非法也拒绝。`client()` 为 v3 创建 `Client::new_secure`。NativeRemote 的 v3 健康门必须同时通过 TLS 认证 PING 与 LIST；v2 健康门保持原 PING 语义。

TLS 使用原 `persistent-install.lock` 与配对锁，恢复记录独立为同目录 `persistent-tls-install.json`。记录包含新 public CA、配对 token、远端路径、精确文件 hash 与阶段，但**没有 private key 正文或任意 host key 路径**。CA 私钥只由共享签发函数在内存中使用。server key 暂存于 journal 同目录按远端随机后缀固定派生的 `.e1-tls-stage-<suffix>/server-key.der`，与 hash 绑定；Unix staging 0700、key 0600。成功和显式 rollback 清理 host staging，不依赖 host key 恢复已完整上传的安装。Windows 使用调用方提供的当前用户 AppData 私有目录；本库未实现或验证额外 ACL 设置，不能把 Unix mode 保证推广到 Windows。

顺序为先落 planned sidecar 与私有 credential staging，再新建 userdata 目录、上传与校验完整 helper/模板/token/cert/key/manifest；之后才发布原本为空的 hook、启用并启动服务，通过 PING+LIST 后 CAS 写入 v3 配对。任一步失败不返回成功：保留 `recovery-needed`，停止已确认创建的自有服务。部分上传可 `resume`，重复调用复用已记录证书和远端文件，不重新签发；IP 变化只更新地址。开始过显式 rollback 的事务只允许继续 rollback。

`rollback` 在删除前验证所有尚存自有文件、hook、runtime 类型和 host staging hash；修改过的内容或符号链接会阻止清理。只删除精确登记文件，不递归删除陌生文件；未知附加文件导致目录保留并在状态中报告。中断删除保留 rolling-back sidecar 可重试，配对清理只删除仍属于此事务的记录。极窄的 mkdir 成功但 host journal 尚未确认的中断不会授权停止或删除一个未证明归属的目录，需要明确检查恢复材料。

本包实际验证：23 项 service 事务/配置测试通过，包含新增 fresh TLS 主线、部分上传恢复、晚期失败停用、换 IP 保身份、重复安装、旧 API sidecar 门、v2/未知入口/错误身份零设备写入、私有 staging、配置竞争、被修改 key/runtime 零删除及中断 cleanup。初始 API 缺失红测已执行；原 11 项 legacy 回归保留。此处健康结果由 fake Remote 注入；真实 NativeRemote TLS PING+LIST、USB 上传、fresh 实机安装和 Windows ACL/运行仍未验收。未部署、替换 vendor 二进制或修改现有启动脚本。

## 显式 v2→TLS 迁移（TLS-B3b，源码实现）

- `upgrade_from_legacy(expected)` 只接受已有自有 journal 的 `installed` v2 persistent 安装；原先停用的服务也可升级，停用状态单独快照。已有 TLS migration 再调用时复用记录身份；fresh TLS 事务不能借此升级。`resume` 根据记录的 `origin` 继续相应事务。
- `rollback_upgrade(expected)` 明确恢复旧 v2 服务；它不等于 fresh `rollback`。开始回滚后 phase 为 `rolling-back`，`disable`、`resume`、`install`、`upgrade_from_legacy` 均不能绕过，只能继续对应清理入口。不会自动降级明文。
- `recorded_status()` 只读 host sidecar，返回 `Option<TlsRecordedStatus>`。安全字段为 `origin: TlsOrigin::{Fresh, LegacyMigration}`、`installation: InstallationStatus` 和 `rollback_legacy_available`；不含凭据或快照正文。只允许 `None` 选择旧只读检查；错误绝不能触发 legacy fallback。完整快照通过核验才返回 migration 可回滚。真实 USB 检查仍须 `inspect(expected)`，其按 origin 核对设备身份/文件归属。

与 fresh API 共用 `persistent-install.lock` 和原配对锁。`persistent-tls-install.json` 添加向后兼容的 `origin`（缺省 `fresh`）及可选 `migration`。原 `persistent-install.json` 和旧 userdata 目录整个升级过程保持不变，升级成功也保留。新目录独立随机生成。旧 journal/config 的**原始 bytes**及原 hook 存在固定派生 `.e1-tls-rollback-<new suffix>/legacy-journal.json`、`legacy-config.json`、`legacy-hook.sh`，目录 Unix 0700、文件0600；旧记录含 token，不能作为公开日志或附件输出。sidecar 只含这些原始 bytes 的 hash、旧 enabled 状态与切换阶段。快照或原 journal 有任何字节变化会阻止后续变更。

迁移 phase 使用主记录 `planned → staged → hook-installed → installed`；失败为 `recovery-needed`，显式回滚为 `rolling-back`。`migration.step` 为 `prepared → stop-intent → swap-intent → committed`，回滚使用 `rollback-intent → old-restored`。操作阶段不是成功声明：先持久写 `stop-intent`，再停止旧服务；完整 TLS staging 校验通过前不会停旧。只允许旧 hook hash 或新 hook hash，缺失、符号链接或第三种内容都拒绝。NativeRemote 的 `swap_owned_hook` 只接受 userdata 下 `boot-hook.staged`，在同一受控 shell 内检查普通文件和预期 hash，以新 hardlink 临时入口再原子 rename，绝不先 unlink live hook；Remote 默认实现 fail closed。

停旧后失败会停用新服务并保留恢复记录，不恢复明文、不声称旧进程已成功退出。swap 已发生但确认丢失时，重入按真实 old/new hook hash继续，不重新签发证书。TLS PING+LIST 通过后，才在配对锁下对原始 config bytes 与 typed config 做 CAS；提交意图和新 config hash 先落 sidecar，以识别 commit 后中断，不覆盖第三方修改。

显式回滚先验证快照、新旧文件、hook 与当前配对，只停止本次 TLS 服务，原子换回已证明自有旧 hook，以 CAS 恢复原 config bytes。原先启用才恢复 enabled、启动并验证旧 v2 PING；原先停用保持停用，不以健康检查强制开启。然后仅清理本事务 TLS 文件、host staging 与备份，保留旧 journal/目录和陌生附加文件。删除中断保留 `rolling-back`，继续回滚校验尚存文件；恢复旧状态后的备份清理中断，可用匹配原 hash 的 live 旧 journal/config继续验证，不能借此接受被修改的内容。

本包自动化证据：新增 6 项迁移事务测试覆盖升级成功/身份复用/原始恢复、stage 失败不碰旧服务、stop/swap 确认丢失恢复、TLS 健康失败、原停用状态、第三种 hook/旧 journal 变更零修改、回滚中断/禁止重启绕过及陌生文件保留。另有真实 `/bin/sh` fixture 校验 swap 的 hash/type 拒绝及替换，Mac fixture 最初映射 GNU `-T` 与 sha256sum；C1-b 已取消 mv 参数改写，增加拒绝 `-T` 的设备 mv 模拟，仅保留 ln/sha 工具的本机适配；不代表已在 E1 上执行该脚本。无设备安装、系统变化、vendor 更新或 UI 接入，Windows ACL/真实 USB/TLS/迁移与回滚尚待后续验收。


B4 所需的 legacy 部分安装恢复使用 `Installer::inspect_recovery(expected)`：它不写设备、journal 或配对，只持有原 advisory lock；完整阶段仍验证全部 owned 文件，`planned`/`hook-installed`/`uninstalling` 等部分阶段允许缺失已删除的文件，但检查每个尚存文件的 hash/type、runtime 和入口。只有成功结果才允许 UI 发出清理票据，不能直接相信 raw phase hint。新增两项直接回归验证缺失文件仍可清理，以及修改文件/运行时符号链接在任何设备写入前拒绝。

TLS-B3b 最终本地检查：31 项 service 事务/配置测试、1 项真实 shell swap fixture、3 项 manage 参数测试通过；all-target Clippy `-D warnings`、格式和 whitespace 检查通过。主线缺失 API 红测与新增 legacy recovery 缺失 API 红测均实际执行；所有测试使用 fake Remote/本机临时文件，不访问 E1。

## 显式 TLS 验收/恢复 CLI（不自动运行）

`examples/manage_tls.rs` 是独立验收工具，不修改旧 `manage` 或生产事务。无参数、`--help` 只显示用法，不读取配对、不打开 USB。明确调用格式：

```sh
cargo run --locked --manifest-path desktop/service/Cargo.toml --example manage_tls -- \
  inspect "/absolute/private/state" "/absolute/path/to/TLS-capable-helper"
```

动作必须是 `inspect`、`install`、`upgrade`、`resume`、`disable`、`rollback`、`rollback-upgrade` 之一，后两项分别清理 fresh TLS 或明确恢复迁移前 v2；没有自动升级。`install` 保留 fresh-only guard，迁移只能明确选择 `upgrade`。实际写入动作仍受库内全部阶段/ownership/恢复门约束；本地路径参数不是部署授权替代物，后续实机验收由父代理在审核后明确执行。

两个路径都须为绝对路径：已有 state 目录和调用者明确选定的 TLS helper **文件**（不是仓库目录）。工具只读该 helper，拒绝 symlink/非普通文件/空文件/超过 32 MiB；不运行构建脚本、不生成或替换 vendor。state 中必须已有 bounded regular `adbkey`，复用该 key，不生成新 key。连接 USB 前，从 live `wifi-session.json`、旧 `persistent-install.json`、TLS `persistent-tls-install.json` 提取指纹并要求全部一致；可附加 `--expected <64位小写hex>`，也必须与全部记录一致。完全没有记录时必须显式 expected，不能把当前连接设备静默当作信任来源。

取得指定设备 USB 身份后才创建 session。`recorded_status` 的 `None` 才允许 `inspect` 进入 legacy 只读检查；读取错误不会按 legacy fallback 处理。legacy 正常检查失败时只可调用同样严格的 `inspect_recovery`，不发起 legacy 写操作。TLS 路径按验证后的 origin 选择精确动作，不通过 raw JSON hint 绕过生产库。输出仅动作、阶段与陌生目录保留提示，不打印 token、journal、私钥、USB serial 或完整指纹。

本包实际验证：3 项 CLI 参数/无操作/三份身份冲突测试先缺失函数红测后通过；示例 Clippy `-D warnings`、格式与编译检查通过。未运行任何正常 action、未打开 USB、未部署或采音。它准备了后续受控验收入口，不代表已完成 E1 实机 upgrade/rollback。


### 部分 private backup 的可验证恢复摘要

`TlsRecordedStatus.recovery_only` 标明只允许检查和 `rollback_upgrade` 的有效恢复态。完整 snapshot 校验失败时，仅 `prepared` 的 planned/staged/recovery-needed，或 `rolling-back + old-restored`，可由尚存 backup 的原 hash 加 live 旧 journal/config **精确原始 hash**补证；其他阶段不放宽。未知文件、修改内容、错误类型仍返回错误，绝不返回 None 或选择 legacy。USB `inspect` 同时核对仍存在的自有文件、runtime 与实际旧 hook；只读检查成功后，CLI/GUI才可继续显式回滚。生产 resume/upgrade/disable 对 recovery_only 也拒绝，不能仅靠 UI 隐藏按钮。

该 finding 实际复现为 summary 在合法中断状态返回 InvalidRecord；修复后新增两项直接回归验证 `recorded_status → inspect → rollback_upgrade` 两个中断链，以及 modified backup/live config/unknown file/非允许阶段拒绝。实际运行这 2 项、6 项迁移回归与3项 CLI参数测试通过；Clippy、格式和 whitespace 检查通过。未新增全量审核或执行设备动作。


### TLS-C1-b：BusyBox mv 兼容性修复（未重新部署）

第二次受控实机升级未成功，停在 `recovery-needed / swap-intent`；该阶段涵盖换 hook 前后检查和启动准备，不能据此声称进入 TLS 健康检查。设备只读 `mv --help` 实测为 `Usage: mv [-fin] SOURCE DEST`，没有 `-T`。旧 fixture 将 `mv -T` 改写成宿主可用命令，掩盖了该兼容缺陷。

现直接 shell fixture 不再改写 mv，而用明确拒绝 `-T` 的设备行为执行原脚本：先实际红于换 hook 的成功断言，再将生产命令最小改成 `mv -f` 后通过。源/临时 hardlink 保持自有，目标仍在替换前两次检查普通文件、非 symlink 和预期 hash，使用绝对 quoted paths，不先 unlink live hook。未知 hash、symlink、目标目录拒绝及 source 保留检查保持；未增加通用 shell 适配或新依赖。

C1 原服务已通过显式 `rollback-upgrade` 恢复，原 config/journal 字节和 hook hash一致、v2 PING/LIST58、TLS 事务清理通过。此次仅运行直接 swap 与 binary-read 回归、Clippy/格式检查；修复尚未部署，未建立任何 TLS 实机成功结论。
