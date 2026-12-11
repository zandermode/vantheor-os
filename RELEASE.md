# Vantheor OS 发行与完整性

本文说明 Phase 8 已落地的可审计发行流程与启动/安装期完整性校验、Phase 9 切片 A 的持久化 A/B 状态，以及切片 B 的后量子混合签名清单（Ed25519 + LMS，两级证书链）、W^X 审计与审计日志，并明确列出当前尚未实现的发行能力。签名信任根目前是仓库内的开发密钥，因此不得表述为已具备生产来源认证或已签名的持久化回滚。

## 已实现

### 1. 版本化发行产物与摘要清单

```powershell
python tools/vantheor.py release --version 0.8.0
```

该命令在常规构建后把 `BOOTX64.EFI`、`KERNEL.ELF` 与 `vantheor.img` 复制到 `build/release/<version>/`，并生成 `manifest.json`：

```json
{
  "schema": "vantheor-release/1",
  "version": "0.8.0",
  "created_utc": "2026-12-07T00:00:00Z",
  "rustc": "rustc 1.100.1",
  "targets": {"bootloader": "x86_64-unknown-uefi", "kernel": "x86_64-unknown-none"},
  "artifacts": [
    {"name": "BOOTX64.EFI", "file": "BOOTX64.EFI", "sha256": "<64 hex>", "size": 0},
    {"name": "KERNEL.ELF", "file": "KERNEL.ELF", "sha256": "<64 hex>", "size": 0},
    {"name": "vantheor.img", "file": "vantheor.img", "sha256": "<64 hex>", "size": 0}
  ]
}
```

写入后工具会重新读取每个产物，逐项核对大小与 SHA-256，并输出：

```text
VANTHEOR release: artifact BOOTX64.EFI sha256=<64 hex>
VANTHEOR release: artifact KERNEL.ELF sha256=<64 hex>
VANTHEOR release: artifact vantheor.img sha256=<64 hex>
VANTHEOR release: manifest verified artifacts=3
VANTHEOR release: manifest build/release/0.8.0/manifest.json version=0.8.0 artifacts=3
```

摘要不一致时命令以错误退出。清单可交给外部审计流程登记；构建期还会用开发密钥对内核内嵌的清单签名，见下一节。

### 2. 构建期摘要注入与混合签名清单

`kernel/build.rs` 在编译客体程序后计算真实产物的 SHA-256，写入 `name=hex\n` 清单（另含 `ledger=` 账本 schema 摘要，以及每个装机载荷一行 `volume:<路径>=<sha256>`），然后用**混合套件** `ed25519+lms-sha256-m32-h5` 对清单整体签名，并通过 `cargo:rustc-env` 注入内核：

| 变量 | 内容 |
| --- | --- |
| `VANTHEOR_RELEASE_MANIFEST` | 含 `linux`/`windows`/`package`/`ledger`/`volume:*` 的签名清单（1077 字节） |
| `VANTHEOR_RELEASE_SIGNATURE` | 对清单字节的 Ed25519 签名（64 字节） |
| `VANTHEOR_RELEASE_PQ_SIGNATURE` | 对同一清单字节的 LMS 签名（1292 字节） |
| `VANTHEOR_RELEASE_ROOT_PUBKEY` | 信任锚：根 LMS 公钥（52 字节，生产 `tools/keys/release/release_root_lms.seed`，开发回退 `tools/keys/dev_root_lms.seed`） |
| `VANTHEOR_RELEASE_ROOT_CERT` | 根证书（`serial=1`，`name=vantheor-root`，自签，1434 字节） |
| `VANTHEOR_RELEASE_SIGNER_CERT` | 发行者证书（`serial=2`，`name=vantheor-release`，绑定 Ed25519 与 LMS 公钥） |
| `VANTHEOR_RELEASE_PUBKEY` | 对应 Ed25519 公钥（32 字节） |
| `VANTHEOR_PACKAGE_SHA256` | 原生包摘要，供 Installer 复用（与清单同源） |
| `VANTHEOR_PACKAGE_NAP` | 原生包绝对路径，供 `include_bytes!` 嵌入 |

摘要由 `vantheor-integrity` 计算，签名/验签由 `vantheor-ed25519`（RFC 8032，宿主单测覆盖 TEST 1/2/3 向量）与 `vantheor-pqsign`（RFC 8554 LMS，宿主单测覆盖附录 F 测试用例 1 及篡改/换钥/耗尽叶子等反例）实现。

密钥来源：`kernel/build.rs` 优先使用 `tools/keys/release/release_ed25519.seed` 与 `release_root_lms.seed`（由 `tools/keys/new_release.py` 从操作系统熵源生成，私钥不入库、公钥入库并由构建期与种子重新派生结果比对），两者缺失时回退仓库内的开发种子并打印 `cargo:warning`；启动行的 `keys=production|development` 指明实际用了哪套。轮换用 `python tools\keys\new_release.py --rotate`（旧密钥对移入 `archive/<UTC 时间>/`）后重建镜像。审计快照用派生密钥（`SHA-256("vantheor-audit-signer/1"‖发行种子)`）签名，发行种子本身不进镜像。没有 HSM/TPM 封装、离线签名站与证书吊销。

### 3. 启动期证书链、签名与完整性校验

内核在 VFS 初始化后、任何兼容程序执行前，按「证书链 → 混合签名 → 摘要」的顺序校验：先用固定根公钥验证根证书自签，再用根验证发行者证书（签发者 key id、序列号、主题 Ed25519 与 LMS 公钥都受签发者签名保护），最后要求 Ed25519 与 LMS 两半签名同时通过，再按清单逐项重新计算 SHA-256。任一步不匹配都打印错误并停驻，绝不进入加载流程。实际串口输出：

```text
VANTHEOR release: certificate root serial=1 name=vantheor-root pq=lms-sha256-m32-h5 verify=ok root=0a9aac3160a6a7f5
VANTHEOR release: certificate leaf serial=2 name=vantheor-release issuer=0a9aac3160a6a7f5 ed25519=a5812e7f1b837811 pq=a3916ef6c1ed8a12 verify=ok
VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=a5812e7f1b837811 root=0a9aac3160a6a7f5 manifest=1077 bytes volume_digests=9
VANTHEOR release: verify linux sha256=f9ec8365eb8af2ad23882c5cfce25ab20caa541161ca9232100f0fa03e307122 bytes=10864
VANTHEOR release: verify windows sha256=0b97cb7b5886f11b8df09cdde447ad9e5262e77f1b920c4731156d11160757bf bytes=3072
VANTHEOR release: verify package sha256=1fb62745987336a273e1c80578542828896609952e90f2f82dd956561eb7a86b bytes=98
```

证书格式是本项目自定义的定长记录，不是 X.509/TLS：没有 ASN.1/DER、握手、密钥交换与会话加密，也没有 TLS 消费方。`volume_digests=9` 表示清单里的 9 条装机载荷摘要，挂载时逐条比对（`VANTHEOR volume: pq anchors=9 source=release-certificate`）。

### 4. 安装期包完整性校验

Installer 在写 ramfs 前校验内嵌包摘要，写入后回读，并再次比较字节与 SHA-256；三项均通过才报告安装成功：

```text
VANTHEOR release: install package sha256=b109b78ee01f88ea88fd4be422e240fa5ab9c47ff3c9b6da00b5ebcbb93736ab verified bytes=90
```

`tools/vantheor.py vmware-test` 会断言该摘要等于启动期校验的包摘要，且各产物摘要互不相同、长度非零。

安装记录 `/boot/installed` 同样是签名对象：构建期签的是「文件数 + 载荷总字节 + 载荷摘要」这条固定文本，安装器落盘前要求自己算出的记录与签过的记录逐字节一致，并把 `Ed25519 || LMS`（1356 B）写入 `/boot/installed.sig`：

```text
VANTHEOR install: stamp path="/boot/installed" bytes=111 digest=f3b8972dc98efd3dbb64a63221f447b452f587e93d71646acccfea0b8f39d81d match=yes
VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok
```

之后每次启动在挂载阶段重走证书链验证该签名（不依赖“当初写它的那次启动”），再重算装机摘要比对：
`VANTHEOR install: verified digest=... files=9 match=yes`。签名失败会写 `Signature` 失败审计并跳过摘要比对。

### 5. A/B 槽位与回滚状态机（策略 + 持久化落地）

`vantheor-integrity` 提供 `UpdateManager`：

- `stage` 写入非活动槽，并拒绝版本不高于当前运行的镜像（防降级）。
- `activate_staged` 把新槽置为 `Pending`。
- `record_boot` 累计启动尝试；超过预算时标记失败并回到上一已确认槽。
- `confirm` 把 `Pending` 升为 `Confirmed`，清零尝试计数。
- `rollback` 仅允许回到 `Confirmed` 槽。

9 项宿主单测覆盖摘要、版本比较、正常升级、尝试耗尽回滚、手动回滚与降级拒绝。

`vantheor-fs` 提供与磁盘布局对应的 `BootSlot`（`/boot/state`）：`begin` 推进启动计数并切换到待验证槽，`confirm` 只在“刚启动的槽就是待切换槽”时清除 pending，`stage` 记录待切换槽，尝试耗尽自动回滚。Vantheor FS 12 项宿主测试覆盖编码往返/损坏拒绝、层级路径与签名验签以及该状态机。内核 `persist.rs` 在启动时挂载数据盘并应用状态，在停驻前确认当前槽；VMware 两次启动实测 `boots=1 slot=A pending=B` → `boots=2 slot=B`。`/apps` 装机载荷带 Ed25519 签名并在挂载与装载前验签，但 `boot.state` 本身无签名、无防篡改，不能视为安全更新。

## 尚未实现

以下能力没有实现，不得在发行说明中宣称：

- **签名信任根没有硬件封装。** 清单由**混合签名（Ed25519 + LMS）**保护并在启动期沿两级证书链验签；生产密钥由 `tools/keys/new_release.py` 从系统熵生成、构建期优先使用并校验公钥、`--rotate` 归档轮换，篡改清单一位即被拒（`build/boot-release-tamper.serial.log`）。但仍无 HSM/TPM 封装、无离线签名站、无证书吊销与 Secure Boot：私钥以文件形式留在构建机，签名只证明清单与内嵌字节一致，不构成可信第三方来源认证。传输层加密（TLS）也尚未实现，证书是本项目自定义的定长记录而非 X.509。
- **无签名 A/B 与防降级。** 槽位与启动计数已持久化到独立数据盘，但 `boot.state` 无签名、无防篡改，镜像也未真正分槽落盘；当前只演示状态机跨重启推进。
- **无持久化系统镜像。** Installer 把 12 个签名载荷与签名的 `/boot/installed` 写入 Vantheor FS 数据盘，但系统镜像本身（loader 与内核）仍从启动介质加载，没有分槽落盘的镜像安装。
- **无恢复分区与自动恢复环境。** 没有独立的恢复镜像或故障后自动回退。
- **无网络更新。** Installer 只处理构建期内嵌的本地包。
- **发行密钥有轮换流程但无吊销与审计落盘导出。** `--rotate` 只把旧密钥对归档到本地 `tools/keys/release/archive/`，没有吊销列表、没有远端审计；审计环形缓冲在内存中记录，退出路径用派生密钥落盘到数据盘（`/boot/audit.log` 与滚动副本），但没有防篡改存储、远程导出或外部服务。
- **无硬件实测签名启动验证。**

这些项目仍是 [ROADMAP.md](ROADMAP.md) 中 Phase 8/Phase 9 的后续工作；在实现并通过独立安全验证前，发行流程提供生产密钥下的清单签名与内容完整性，但不提供硬件锚定的来源认证。
