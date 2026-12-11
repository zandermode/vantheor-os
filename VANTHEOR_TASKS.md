# VANTHEOR OS 可执行任务清单（供多 AI 代理并行执行）

- 每个任务都是一张可独立验收的工作单：修改文件、原因、方案、依赖、风险、测试、验收、当前完成度。
- 「完成度」是**当前仓库的事实进度**，不是计划进度：`0%` = 未开始；`部分` 表示有代码但不满足验收。
- 并行约束：同一「文件域」的任务禁止并行（会互相覆盖），已用 `域:` 标注。

## 0. 任务索引

| ID | 任务 | 里程碑 | 依赖 | 域 | 完成度 |
| --- | --- | --- | --- | --- | --- |
| T-01 | 建立 CI 与构建缓存 | M0 | — | build | 0% |
| T-02 | clippy/格式门禁与 warning 清零 | M0 | T-01 | kernel-src | 部分（78 warning） |
| T-03 | 证据门禁脚本（声明↔场景对应） | M0 | T-01 | tools | 0% |
| T-04 | 用户地址空间扩到 ≥1 GiB | M1 | T-01 | memory | 0% |
| T-05 | `copy_from_user/copy_to_user` 与 `EFAULT` | M1 | T-04 | memory | 0% |
| T-06 | 启用 SMEP/SMAP + #PF 分类 | M1 | T-04 | arch | 0% |
| T-07 | 帧泄漏计数与 COW 计数改宽 | M1 | T-04 | memory | 0% |
| T-08 | 大镜像与按需 `mmap`/栈增长 | M1 | T-04 | proc | 部分（64 页/16 KiB） |
| T-09 | 进程凭证 uid/gid/groups | M2 | T-04 | proc | 0% |
| T-10 | syscall capability 表 | M2 | T-09 | proc | 部分（`set_nice` 无检查） |
| T-11 | 文件模式位与 VFS 检查 | M2 | T-09、T-13 | vfs | 0% |
| T-12 | 驱动运行期看门狗与故障隔离 | M2 | T-09 | drivers | 部分（仅探测隔离） |
| T-13 | Vantheor FS v4（目录/大文件/权限） | M3 | T-04 | fs | 0% |
| T-14 | `fsck` 与断电注入框架 | M3 | T-13 | fs、tools | 0% |
| T-15 | 块层统一（trait/错误码/超时） | M3 | T-13 | hw-block | 部分（AHCI/NVMe 各自实现） |
| T-16 | 网络分层拆分 `net/` | M4 | T-09 | net | 0% |
| T-17 | 监听队列 + `poll`/`select` | M4 | T-16 | net | 部分（`accept` 单连接） |
| T-18 | TCP 拥塞控制与窗口缩放 | M4 | T-16 | net | 0% |
| T-19 | UDP 套接字与 `sendto/recvfrom` | M4 | T-16 | net | 0% |
| T-20 | IPv6 数据面 | M4 | T-16 | net | 部分（仅控制面） |
| T-21 | 端口权限（`CAP_NET_BIND`） | M4 | T-10 | net | 0% |
| T-22 | 合成器独立线程与 60 fps | M5 | T-04 | gfx | 部分（脏矩形，无独立线程） |
| T-23 | virgl 渲染决策与落地/放弃 | M5 | T-04 | gpu | 0%（NOP 被拒） |
| T-24 | 矢量字体子集 | M5 | T-22 | gfx | 0% |
| T-25 | 动态链接器最小实现 | M6 | T-04、T-13 | loader | 60%（RELATIVE/GLOB_DAT/JUMP_SLOT/64/TPOFF64 + 静态 TLS 已完成；无 `ld.so`/`dlopen`/RELRO/多 `DT_NEEDED`） |
| T-26 | `clone` + TLS + futex | M6 | T-09 | proc | 80%（`clone`(CLONE_VM/THREAD/SETTLS/CLEARTID/PARENT_SETTID/CHILD_SETTID)、`gettid`、`set_tid_address`、`sched_yield`、`exit`/`exit_group`、`FUTEX_WAIT/WAKE` 真阻塞与唤醒已完成；无 fork、无 FUTEX_REQUEUE/BITSET/超时、无优先级、无 pthread 运行时） |
| T-27 | ABI 版本化与应用沙箱 | M6 | T-10 | proc、sdk | 0% |
| T-28 | 生产密钥失败关闭 | M7 | T-01 | release | 0%（当前回退） |
| T-29 | LMS 状态持久化与防回滚 | M7 | T-28 | release | 0% |
| T-30 | 固定信任根与离线双半签名 | M7 | T-28 | release、tools | 部分（Ed25519 离线已有） |
| T-31 | Secure Boot 或 TPM（择一） | M7 | T-28 | firmware | 0% |
| T-32 | 实机取证脚本与硬件数据库 | M8 | T-15 | tools、hw | 0% |
| T-33 | PCIe ECAM + MSI-X 通用层 | M8 | T-15 | hw | 0% |
| T-34 | USB 存储（BOT） | M8 | T-33 | hw-usb | 0% |
| T-35 | 电池/热区（ACPI） | M8 | T-32 | hw-acpi | 0% |
| T-36 | 架构抽象收敛（HAL 覆盖启动/页表/中断） | M9 | T-04 | arch | 部分（`crates/hal` 仅接口） |
| T-37 | ARM64 QEMU virt 启动到 shell | M9 | T-36 | arch-arm | 0% |
| T-38 | Win32 消息循环接入输入与桌面合成器 | M6 | T-25 | windows、gfx、input | 部分（队列/回调已完成，阻塞与合成未接） |

---

## 1. M0 工程基线

### T-01 建立 CI 与构建缓存
- **修改文件**：新增 `.github/workflows/ci.yml`（或等价）、`tools/ci.sh`、`README.md`（构建章节）。
- **原因**：当前仓库**没有任何 CI 配置**，445 项单测与 37 个场景只能本机手动跑。
- **方案**：三段 job：`host-tests`（`cargo test --workspace`）、`build`（`cargo build --release` 两目标）、`qemu`（分片跑 37 场景，缓存 `target/` 与 OVMF）；失败上传串口日志与截图。
- **依赖**：无。**风险**：CI 机器无 KVM，TCG 慢；需设单场景超时与总超时。
- **测试**：连续 3 次运行全绿；缓存命中时构建 ≤10 min。
- **验收**：任意 PR 触发 CI；失败时能从 artifact 看到具体串口行。
- **完成度**：0%。

### T-02 clippy 与 warning 清零
- **修改文件**：`kernel/src/**`、`crates/**`、`.cargo/config.toml`、CI 配置。
- **原因**：`cargo build` 当前有 78 条内核 warning（含 dead_code、unused_mut、never read），会掩盖新问题。
- **方案**：先 `cargo clippy --workspace -- -D warnings`；对确属 API 保留的加 `#[allow(dead_code, reason="...")]` 并登记；修复真实问题（`let Ok(mut root)` 之类）。
- **依赖**：T-01。**风险**：批量改动触及所有文件，需一次性窗口。
- **测试**：CI 中 clippy 0 error。
- **验收**：warning 数 ≤20 且每条有理由注释。
- **完成度**：部分（78 条）。

### T-03 证据门禁脚本
- **修改文件**：新增 `tools/evidence_gate.py`、`TESTING.md`、CI。
- **原因**：ROADMAP/README 的能力声明与 `tools/vantheor.py` 的场景断言没有机器校验，容易出现「文档说完成、测试没覆盖」。
- **方案**：解析 ROADMAP 中形如「证据：`xxx`」的行与 `run_tests` 的场景名/断言，双向比对；缺失即失败。
- **依赖**：T-01。**风险**：历史文案格式不统一，需要白名单过渡。
- **测试**：故意删除一个场景断言，门禁必须报错。
- **验收**：门禁在 CI 中运行且对现有仓库通过。
- **完成度**：0%。

## 2. M1 地址空间与内存

### T-04 用户地址空间 ≥1 GiB
- **修改文件**：`kernel/src/memory/mod.rs`、`memory/paging.rs`、`kernel/src/proc.rs`、`kernel/src/linux.rs`、`kernel/src/windows.rs`、`kernel/src/user.rs`、`bootloader/src`（若涉及）。
- **原因**：`USER_WINDOW_BYTES = 2 << 20`（2 MiB）是所有应用场景的硬上限（[memory/mod.rs](kernel/src/memory/mod.rs#L29-L42)）。
- **方案**：用户地址空间改为按需构建的多级页表（保留 4 级），窗口扩到 1 GiB；`USER_BASE` 不变以兼容现有冒烟程序；共享窗口按需扩展。
- **依赖**：T-01。**风险**：影响全部子系统；`munmap`/COW/共享窗口逻辑需同步改。
- **测试**：新增 `boot-address-space`（映射 1 GiB 虚拟、逐页写读）；现有 37 场景全绿。
- **验收**：1 GiB `mmap` 成功且 100,000 页随机写读校验通过；`frames` 统计无泄漏。
- **完成度**：0%。

### T-05 `copy_from_user` 与 `EFAULT`
- **修改文件**：`kernel/src/user.rs`、`kernel/src/proc.rs`、`kernel/src/linux.rs`、`kernel/src/windows.rs`。
- **原因**：指针校验只查区间，不查页表映射（SEC-02）。
- **方案**：实现 `copy_from_user/copy_to_user`（逐页查 PTE 的 `PRESENT|USER`，SMAP 下用 `stac/clac`）；所有 syscall 缓冲区改走这对函数。
- **依赖**：T-04。**风险**：性能（逐页遍历），需保留快速路径（整段已映射时批量拷贝）。
- **测试**：新增 `boot-user-fault`：10 个 syscall 传未映射地址。
- **验收**：全部返回 `-EFAULT`，内核无 panic，串口无异常。
- **完成度**：0%。

### T-06 SMEP/SMAP 与 #PF 分类
- **修改文件**：`kernel/src/arch/mod.rs`、`kernel/src/memory/paging.rs`、`kernel/src/arch/trap.rs`。
- **原因**：CR4 未置 SMEP/SMAP（SEC-01）。
- **方案**：CPUID 检测后置位；#PF 错误码区分「内核访问用户页」并打印 `kernel-user-access`；`copy_*_user` 用 `stac/clac`。
- **依赖**：T-04。**风险**：任何隐式内核访问用户内存的旧代码会立即 #PF，需全量回归。
- **测试**：新增 `boot-smep`；37 场景全绿。
- **验收**：故意从内核解引用用户地址 → 有分类日志且停驻可控（不是随机 panic）。
- **完成度**：0%。

### T-07 帧泄漏计数与 COW 计数
- **修改文件**：`kernel/src/memory/mod.rs`、`kernel/src/proc.rs`。
- **原因**：`SHARE_COUNTS: [u8]` 无溢出检查，且没有泄漏断言。
- **方案**：改 `u32`+原子；加 `frames_allocated/freed` 计数；在 `wait` 回收后断言差值 0（测试构建）。
- **依赖**：T-04。**风险**：静态数组从 1 MiB 增到 4 MiB，需确认 BSS 预算。
- **测试**：`fork`/`exit` 1,000 次后计数归零。
- **验收**：测试构建中泄漏即 panic 并打印差值与 pid。
- **完成度**：0%。

### T-08 大镜像与按需映射
- **修改文件**：`kernel/src/proc.rs`、`kernel/src/memory/paging.rs`、`kernel/build.rs`。
- **原因**：`MAX_PAGES=64`、`MAX_IMAGE=16 KiB`（[proc.rs](kernel/src/proc.rs#L59-L66)），无法运行真实程序。
- **方案**：ELF 加载按 `PT_LOAD` 大小动态分配；BSS 按需零页；栈按需增长。
- **依赖**：T-04。**风险**：与 T-05/T-06 同域，需排期。
- **测试**：新增 4 MiB 测试 ELF。
- **验收**：4 MiB 镜像加载成功并运行到 `exit status=0`。
- **完成度**：部分。

## 3. M2 权限与隔离

### T-09 进程凭证
- **修改文件**：`kernel/src/proc.rs`、`crates/account`、`kernel/src/login.rs`、`kernel/src/session.rs`。
- **原因**：进程表没有 uid/gid（[proc.rs](kernel/src/proc.rs#L50-L84)）。
- **方案**：`Process` 增 `uid/gid/groups`；登录成功后 exec 首进程带入会话用户；`fork` 继承、`exec` 保留、setuid 位（后续）。
- **依赖**：T-04。**风险**：所有创建进程路径需赋值，默认值必须是最小权限。
- **测试**：`boot-account` 断言 `admin`/`guest` 进程凭证。
- **验收**：默认进程 uid=65534（nobody），登录后才提升。
- **完成度**：0%。

### T-10 syscall capability 表
- **修改文件**：`kernel/src/proc.rs`、新增 `kernel/src/caps.rs`、`ARCHITECTURE.md`。
- **原因**：`SYS_SET_NICE` 无校验（[proc.rs](kernel/src/proc.rs#L1144-L1156)），`reboot`/`shutdown` 无校验。
- **方案**：定义 `CAP_SYS_NICE/BOOT/NET_BIND/ADMIN`；每个分发臂标注所需 cap；缺失返回 `EPERM` 并审计。
- **依赖**：T-09。**风险**：现有启动自检会因权限失败，需要内核线程持有全部 cap。
- **测试**：新增 `boot-caps` 负向用例（guest 调 5 个特权调用）。
- **验收**：全部 `EPERM` + 5 条审计事件。
- **完成度**：部分。

### T-11 文件模式位与 VFS 检查
- **修改文件**：`crates/vantheorfs`、`crates/vfs`、`kernel/src/fs.rs`、`kernel/src/persist.rs`。
- **原因**：文件表无 mode/uid/gid（[vantheorfs](crates/vantheorfs/src/lib.rs#L315-L352)）。
- **方案**：格式 v4 加字段；VFS 打开/读写前检查；root 例外。
- **依赖**：T-09、T-13。**风险**：格式变更，需迁移。
- **测试**：27 组 rwx 用例（owner/group/other）。
- **验收**：越权全部 `EACCES`；迁移后旧文件默认 `0644 root`。
- **完成度**：0%。

### T-12 驱动运行期看门狗
- **修改文件**：`kernel/src/drivers/mod.rs`、`kernel/src/hw/mod.rs`、`kernel/src/arch/trap.rs`。
- **原因**：驱动同特权级，故障即整机崩溃（SEC-04）。
- **方案**：驱动调用点包一层「故障边界」：记录当前驱动 → 捕获 #PF/#GP → 标记设备 Failed → 长跳回调度（最简可行方案，不做完整沙箱）。
- **依赖**：T-09。**风险**：内核态长跳回需要可恢复栈，复杂度高；作为过渡方案需明确限制。
- **测试**：注入空指针的测试驱动。
- **验收**：系统继续运行，桌面与网络可用，日志有 `driver failed` 与设备名。
- **完成度**：部分。

## 4. M3 存储

### T-13 Vantheor FS v4
- **修改文件**：`crates/vantheorfs`（大改）、`kernel/src/fs.rs`、`kernel/src/storage.rs`、`kernel/src/install.rs`、`docs/vantheor-fs.md`。
- **原因**：32 槽/64 B 路径/16 KiB 文件（[vantheorfs](crates/vantheorfs/src/lib.rs#L24-L48)）无法承载应用与恢复分区。
- **方案**：inode + 目录项 + 位图分配 + 写前日志（或 CoW 元数据）；保留双超级块与 CRC；版本号 4 + 迁移器。
- **依赖**：T-04。**风险**：这是全仓库影响最大的改动之一（安装/OTA/审计/签名都依赖 FS）。
- **测试**：13 项现有单测改写 + 新增断电注入；`boot-volume`/`boot-storage`/`boot-install`/`boot-ota` 全绿。
- **验收**：1,000 目录项、1 MiB 文件、断电 100 次可恢复。
- **完成度**：0%。

### T-14 `fsck` 与断电注入
- **修改文件**：新增 `crates/vantheorfs/src/fsck.rs`、`tools/powerloss.py`、`tools/vantheor.py`。
- **原因**：无一致性检查工具、无断电测试（[VANTHEOR_AUDIT](VANTHEOR_AUDIT.md) M06）。
- **方案**：宿主侧 `fsck` 读镜像修复 5 类损坏；QEMU 随机时刻 kill 生成镜像并跑 `fsck`。
- **依赖**：T-13。**风险**：随机性导致 flaky，需要固定种子集合。
- **测试**：5 类损坏 × 20 次。
- **验收**：修复成功率 100%，无数据静默丢失。
- **完成度**：0%。

### T-15 块层统一
- **修改文件**：新增 `crates/block`（trait + 错误码）、`kernel/src/hw/ahci.rs`、`kernel/src/hw/nvme.rs`、`kernel/src/persist.rs`。
- **原因**：AHCI/NVMe 各自实现，错误码不统一（M07）。
- **方案**：`BlockDevice` trait 上移到独立 crate，含 `read/write/flush/capacity/timeout/health`；两侧实现。
- **依赖**：T-13。**风险**：持久化路径全改。
- **测试**：`boot-nvme`/`boot-storage` 全绿 + 超时注入。
- **验收**：拔盘/超时统一返回 `BlockError::Timeout`，上层可重试。
- **完成度**：部分。

## 5. M4 网络

### T-16 网络分层
- **修改文件**：新增 `kernel/src/net/{mod,ethernet,arp,ipv4,icmp,udp,tcp,socket}.rs`；`kernel/src/hw/e1000.rs` 只留驱动。
- **原因**：3,754 行单文件同时是驱动与协议栈（M08）。
- **方案**：按层拆分，`e1000` 只收发帧；协议层可宿主单测（`crates/net` 放纯逻辑）。
- **依赖**：T-09。**风险**：大搬迁，回归面大。
- **测试**：`crates/net` 宿主单测 + `boot-net`/`boot-socket` 全绿。
- **验收**：`e1000.rs` ≤1,200 行；协议逻辑宿主测试 ≥30 项。
- **完成度**：0%。

### T-17 监听队列与 `poll`
- **修改文件**：`kernel/src/socket.rs`（或新 `net/socket.rs`）、`kernel/src/proc.rs`（`select`）。
- **原因**：`accept` 只收第一个 SYN，无 `select`/`poll`（M08）。
- **方案**：backlog 队列（≥4）；socket 等待队列 + `poll` 掩码；非阻塞标志。
- **依赖**：T-16。**风险**：与现有阻塞模型冲突，需要重入设计。
- **测试**：4 并发连接 + `poll` 同时等待 4 个 socket。
- **验收**：4 连接全成功，第 5 个被拒；`poll` 事件顺序正确。
- **完成度**：部分。

### T-18 TCP 拥塞控制
- **修改文件**：`kernel/src/net/tcp.rs`（T-16 后）。
- **原因**：无拥塞控制，窗口固定。
- **方案**：Reno（慢启动/拥塞避免/快速重传）；接收窗口缩放选项。
- **依赖**：T-16。**风险**：TCG 下丢包行为不真实，需注入丢包测试。
- **测试**：1 MiB 传输 + 1% 丢包注入。
- **验收**：吞吐 ≥1 MiB/s（本地 slirp），丢包后可恢复。
- **完成度**：0%。

### T-19 UDP 套接字
- **修改文件**：`net/socket.rs`、`net/udp.rs`、`socket.rs`。
- **原因**：协议有 UDP，但套接字 API 只有 TCP。
- **方案**：`SOCK_DGRAM`、`sendto/recvfrom`、端口绑定。
- **依赖**：T-16。**风险**：与 TCP 描述符表共用。
- **测试**：宿主回环 UDP 100 包无丢。
- **验收**：`sendto` 到宿主并收到回包。
- **完成度**：0%。

### T-20 IPv6 数据面
- **修改文件**：`net/ipv6.rs`、`net/icmpv6.rs`。
- **原因**：只有 NDP 控制面。
- **方案**：echo/UDPv6 + 分片（最小）。
- **依赖**：T-16。**风险**：slirp 不回送 echo（已知），需双 QEMU 或宿主 socket 对验证。
- **测试**：新增 `boot-net6`。
- **验收**：IPv6 echo 往返成功（不论用哪种对端）。
- **完成度**：部分。

### T-21 端口权限
- **修改文件**：`net/socket.rs`、`caps.rs`。
- **原因**：任何进程可 bind 任意端口（SEC-10）。
- **方案**：<1024 需 `CAP_NET_BIND`。
- **依赖**：T-10。**测试**：guest bind 80。
- **验收**：返回 `EACCES` 并审计。
- **完成度**：0%。

## 6. M5 图形

### T-22 合成器独立化与 60 fps
- **修改文件**：`kernel/src/gfx/mod.rs`、`kernel/src/wm.rs`、`kernel/src/compose.rs`、`crates/compositor`。
- **原因**：绘制在会话线程同步执行，无背压（M11）。
- **方案**：damage list + 双缓冲 + 合成节拍（帧中断或 TSC 定时）；应用只提交图层。
- **依赖**：T-04。**风险**：输入延迟与帧率权衡。
- **测试**：8 窗口拖动，TSC 统计 P95 ≤16 ms。
- **验收**：见上；截图逐像素仍一致。
- **完成度**：部分（`Batch{scene,pointer}` 分流 + `wm` 脏矩形 + 指针精灵新旧矩形局部重绘已完成：20 次鼠标移动 = 0 全帧，`boot-pointer-frames` 有 A/B 证据；窗口边缘吸附亦已接入。仍无独立合成线程、无双缓冲、无合成节拍）。

### T-23 virgl 渲染决策
- **修改文件**：`kernel/src/hw/virtio_gpu.rs`、ADR。
- **原因**：`SUBMIT_3D` 被 `0x1205` 拒绝（需 Mesa 级状态对象）。
- **方案**：两条路：A) 实现最小状态对象集合（rasterizer/framebuffer/shader）并跑通一次三角形；B) 明确放弃 3D，转 2D 加速（`TRANSFER`+`FLUSH` 全屏）。
- **依赖**：T-04。**风险**：A 工作量极大且依赖 host 侧 virglrenderer 行为。
- **测试**：A：`boot-gpu-3d` 截图出现三角形像素；B：全屏 blit 达到 60 fps。
- **验收**：ADR 记录决定；对应场景通过。
- **完成度**：0%（当前只有被拒的 NOP 提交）。

### T-24 矢量字体
- **修改文件**：`kernel/src/gfx/font.rs`、`gfx/cjk.rs`、`crates/editor`。
- **原因**：5×7 点阵与 CJK 位图无法缩放。
- **方案**：TrueType 子集解析（`glyf`+`loca`+`cmap`），灰度抗锯齿；先内置 1 个开源字体的子集。
- **依赖**：T-22。**风险**：体积与缓存。
- **测试**：字号 8/12/16/24 渲染截图比对。
- **验收**：四种字号可读，单帧渲染 ≤2 ms。
- **完成度**：0%。

## 7. M6 应用运行时

### T-25 动态链接器
- **修改文件**：新增 `kernel/src/loader/`、`crates/elf`（扩展）、`kernel/src/proc.rs`。
- **原因**：无法运行动态链接程序（M13/M14）。
- **方案**：解析 `PT_INTERP`、加载 `.so`、符号解析（SysV hash）、`R_X86_64_RELATIVE/GLOB_DAT/JUMP_SLOT`。
- **依赖**：T-04、T-13。**风险**：最大单点工程，TLS/IFUNC 需明确排除。
- **测试**：1 个动态链接 hello world。
- **验收**：动态程序运行并 `exit 0`；缺失符号报清晰错误。
- **完成度**：60%。**已做**：`crates/linux-abi::parse_dynamic`（`DT_NEEDED`/`.dynsym`/`.dynstr`/`DT_HASH` 符号数/`PT_TLS`/`.rela.dyn`+`.rela.plt`）、`kernel/src/linux.rs::run_dynamic`（两模块拷贝到内核缓冲区后先重定位再建页、RELATIVE/GLOB_DAT/JUMP_SLOT/64/TPOFF64、越界 `r_offset` 即失败、静态 TLS 块 variant II + TCB 页 + `IA32_FS_BASE`）、夹具 `kernel/userland/linux_dyn_{lib,main}.rs`、发行清单新增 `dyn`/`dynlib` 摘要、`tools/vantheor.py` 两条断言。证据：`dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 exit=0`。**未做**：用户态 `ld.so`/`glibc`、`PT_INTERP`、多 `DT_NEEDED` 递归、`dlopen`/`dlsym`、`DT_INIT(_ARRAY)`、`IRELATIVE`/`COPY`/`TLS_GD`（`__tls_get_addr`）、`PT_GNU_RELRO` 强制、符号版本。验收标准已满足（程序 `exit 0`、未知依赖/未解析符号为明确启动错误）。

### T-26 `clone` + TLS + futex
- **修改文件**：`crates/uthread`（新）、`kernel/src/linux.rs`、`crates/linux-abi`、`kernel/userland/linux_smoke.rs`、`tools/vantheor.py`。
- **原因**：无用户线程（M03/M13）。
- **方案**：`clone` 共享地址空间线程；`set_tls`/FS 基址；`futex` 等待队列（真正阻塞）。
- **依赖**：T-09。**风险**：调度器需要线程级支持。
- **测试**：4 线程并发计数 + futex 唤醒（`boot-release`，`crates/uthread` 10 项宿主机单测）。
- **验收**：结果正确，退出无线程泄漏。
- **已做**：`crates/uthread` 线程表（tid/状态/恢复帧/线程指针/待清 tid 字 + 轮转），`spawn`/`wait`/`wake`/`exit`/`exit_all`/`take_clear_tid` 全部有宿主机测试；`kernel/src/linux.rs` 的 `clone` 接受 `CLONE_VM|CLONE_THREAD` 并处理 `CLONE_SETTLS`/`CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID`，子线程回到 `syscall` 之后且 `rax=0`、`rsp` 为父线程给的栈；`gettid`/`set_tid_address` 按线程作答；`sched_yield`、`exit`（只退本线程，最后一个结束进程）、`exit_group`；`futex` 的 `WAIT` 先重读字面值（不等即 `EAGAIN`）、相等才挂起并切走，`WAKE` 只唤醒该地址上的等待者并返回个数。切换时把 `rbx`/`rbp`/`r12`–`r15` 一并保存恢复（第一版漏了它们，被唤醒线程带着别的线程的 `r14` 在 `cr2=0x0` 缺页）并写 `IA32_FS_BASE`。证据：`VANTHEOR linux: threads clones=4 exits=5 switches=10 tid_words=5 futex_waits=5 futex_wakes=5 futex_deadlocks=0 live=0 waiting=0 limit=16` 与用户态 `VANTHEOR linux: threads counter=4000 workers=4 futex=ok tls=ok tid=ok`。
- **未做**：无 fork（`clone` 无 `CLONE_VM` → `EINVAL`）、无 `CLONE_VFORK`/`CLONE_NEW*`/`CLONE_FS` 语义区分；`FUTEX_WAIT_BITSET`/`REQUEUE`/`CMP_REQUEUE`/超时/`FUTEX_CLOCK_REALTIME` → `ENOSYS`；线程不并行（单核协作，只在 `syscall` 边界切换，用户态忙等的线程独占处理器）；无优先级、无亲和、无线程组信号（信号仍全进程共享投给运行中的线程）、描述符表全进程共用；无 pthread/glibc 运行时、无线程局部析构；无其它可运行线程的 `FUTEX_WAIT` 返回 `EDEADLK` 并打印 `futex wait refused … runnable=0`（真实 Linux 会永久阻塞）；进程退出状态取第一个退出线程的码。
- **完成度**：80%。

### T-27 ABI 版本化与沙箱
- **修改文件**：`crates/native-abi`（新）、`kernel/src/proc.rs`、`sdk/`。
- **原因**：无 ABI 契约、无应用权限声明。
- **方案**：`vantheor-abi-v1` 结构体 + 版本 syscall；应用 manifest 声明所需 cap；进程启动时授予。
- **依赖**：T-10。**测试**：越权应用被拒。
- **验收**：v1 程序在 v1.x 内核运行；越权崩溃不影响系统。
- **完成度**：0%。

## 8. M7 发行安全

### T-28 生产密钥失败关闭
- **修改文件**：`kernel/build.rs`、`tools/vantheor.py`、`RELEASE.md`。
- **原因**：当前缺生产种子会回退开发种子（[build.rs](kernel/build.rs#L224-L242)），违反任务书硬要求。
- **方案**：`VANTHEOR_ENFORCE_KEYS=1`（`release` 流程默认开）时缺种子直接 `panic!`；`vantheor.py release` 强制该变量。
- **依赖**：T-01。**风险**：开发者本地构建被阻断 → 用显式 `--dev` 开关。
- **测试**：删除种子后运行 `release`，必须失败。
- **验收**：错误信息含「生产密钥缺失，拒绝构建」；`--dev` 构建仍可用但标记 `keys=development`。
- **完成度**：0%。

### T-29 LMS 状态持久化
- **修改文件**：`crates/pqsign`、`kernel/build.rs`、`tools/keys/`。
- **原因**：LMS 是一次性签名，状态不落盘（SEC-05）。
- **方案**：状态文件记录已用叶编号 + 递增计数 + 文件锁；回滚检测（记录历史最大叶）。
- **依赖**：T-28。**风险**：构建并行时状态竞争。
- **测试**：连续 40 次签名（超过 2^H=32）必须报「叶耗尽」；状态回滚必须拒绝。
- **验收**：见上。
- **完成度**：0%。

### T-30 固定信任根与离线双半
- **修改文件**：`tools/keys/`、`kernel/build.rs`、`release.rs`。
- **原因**：LMS 根每次构建重建，信任根自证。
- **方案**：根密钥固定（H=10 或 15 增加容量），签发型密钥；Ed25519 + LMS 均在离线站签名，内核只验。
- **依赖**：T-28。**风险**：根密钥容量规划。
- **测试**：两次不同清单构建使用同一根、不同叶；验签均通过。
- **验收**：`release: certificate root serial=1` 稳定不变。
- **完成度**：部分（Ed25519 与 LMS 两半的离线脚本已落地并经宿主自验；LMS 叶号状态持久化与固定根未做）。

### T-31 Secure Boot 或 TPM
- **修改文件**：`bootloader/src`、`tools/`、文档。
- **原因**：无外部信任锚。
- **方案**：A) 自建 PK/KEK/db 并对 loader 签名；B) TPM 2.0 度量 + PCR 封印（需 `swtpm` 或实机）。
- **依赖**：T-28。**风险**：需要固件密钥管理与物理机。
- **测试**：未签名 loader 被拒；签名可启动。
- **验收**：二选一在 QEMU 或实机有证据。
- **完成度**：0%。

## 9. M8 硬件

### T-32 实机取证与硬件数据库
- **修改文件**：新增 `tools/hardware_probe.py`、`hardware/` schema、`kernel/src/apps.rs`（`hw dump` 命令）。
- **原因**：无任何实机记录。
- **方案**：串口采集 + `hw dump` 导出 PCI/ACPI 到数据卷；结果写入 `hardware/*.json`。
- **依赖**：T-15。**测试**：QEMU 上先生成基线 json。
- **验收**：3 台实机 json 入库。
- **完成度**：0%。

### T-33 PCIe ECAM + MSI-X 通用层
- **修改文件**：`kernel/src/hw/pci.rs`、`kernel/src/arch/apic.rs`、`hw/*.rs`。
- **原因**：只有 CF8 与单设备 MSI-X。
- **方案**：解析 MCFG 用 ECAM；MSI-X 表分配/掩码/向量池。
- **依赖**：T-15。**测试**：QEMU 上 NVMe 用 MSI-X 完成 IO。
- **验收**：实机网卡/NVMe 中断可用。
- **完成度**：25%。**已做**：MSI（非 MSI-X）通用层——`crates/hw-abi::msi` 解析/编码能力结构（32/64 位地址、per-vector 掩码偏移、使能控制字、消息地址与数据）含 5 项宿主单测；`pci::Device::capability`/`enable_msi` 遍历能力链、按设备布局写入后逐项回读校验、置 PCI 命令位 10 关闭 INTx；`ahci::route_interrupt` 在固件未分配中断线时改用 MSI（`line` 为 1–23 时仍走 INTx），`irq_selftest` 分别报告两种模式。证据：VMware EFI `ahci irq mode=msi ... status=ready` + `ahci irq test ... irqs=1 is=0x1 pxis=0x1 status=ok`；QEMU 仍是 `line=10 gsi=10 irqs=1 status=ok`。**未做**：MCFG/ECAM（仍用 CF8/CFC）、MSI-X 表与向量池、MME 多向量、e1000/NVMe/xHCI 接入消息中断、掩码/挂起寄存器回读、实机证据。

### T-34 USB 存储（BOT）
- **修改文件**：新增 `kernel/src/hw/usb_msc.rs`、`hw/xhci.rs`。
- **原因**：无法从 U 盘安装。
- **方案**：Bulk-Only Transport + SCSI READ/WRITE，接块层。
- **依赖**：T-33。**测试**：QEMU `usb-storage` 读写。
- **验收**：挂载为数据卷并可读写文件。
- **完成度**：0%。

### T-35 电池/热区
- **修改文件**：`kernel/src/hw/acpi.rs`、新增 `hw/battery.rs`、`apps.rs`。
- **原因**：笔记本场景。
- **方案**：AML 最小解释或 `_BIF`/`_BST` 解析。
- **依赖**：T-32。**测试**：QEMU 无电池 → 优雅 `absent`。
- **验收**：实机显示电量百分比。
- **完成度**：0%。

## 10. M9 多架构

### T-36 架构抽象收敛
- **修改文件**：`crates/hal`、`kernel/src/arch/*`、`kernel/src/main.rs`。
- **原因**：`arch/` 与 x86 强绑定。
- **方案**：把启动、页表、中断、上下文、原子、syscall 入口定义为 trait/模块边界。
- **依赖**：T-04。**测试**：x86_64 全绿。
- **验收**：`kernel/src/arch/x86_64/` 外无 `asm!`（按 grep 统计）。
- **完成度**：部分。

### T-37 ARM64 启动
- **修改文件**：新增 `kernel/src/arch/aarch64/`、`bootloader` 目标、CI 矩阵。
- **原因**：多架构目标。
- **方案**：QEMU `virt` + GICv3 + PL011 + PSCI。
- **依赖**：T-36。**测试**：独立 CI job。
- **验收**：启动到 shell 并执行 10 条命令。
- **完成度**：0%。

### T-38 Win32 消息循环接入输入与桌面合成器
- **修改文件**：`kernel/src/windows.rs`、`kernel/src/input.rs`、`kernel/src/wm.rs`、`kernel/src/gfx/mod.rs`、`kernel/userland/windows_smoke.rs`、`tools/vantheor.py`。
- **原因**：v3 已有真实窗口对象、16 槽消息队列与 `DispatchMessageA` 的 ring 3 回调（`int 0x3f` 返回桩），但 `GetMessageA` 不阻塞（没有异步消息源）、`TranslateMessage` 恒返回 0、Win32 窗口也不进 `wm` 桌面窗口表，所以还称不上「桌面窗口」。
- **方案**：把键盘/鼠标事件按焦点窗口翻译成 `WM_KEYDOWN`/`WM_CHAR`/`WM_MOUSEMOVE`/`WM_LBUTTONDOWN` 投递到对应队列；`GetMessageA` 在队列空时进入 `sched` 阻塞并由投递方唤醒（新增每线程等待标志）；`wm` 增加 `Kind::Compat` 与 `open_at`，合成器把该窗口的客户端像素面作为内容绘制；`SendMessageA` 复用同一份挂起帧/回调机制做同步调用。
- **依赖**：T-25（ABI 稳定）。**风险**：回调帧只有一份，阻塞 `GetMessage` 与抢占调度交互需要额外状态；合成器新增窗口会改变现有场景的窗口数与截图校验，需同步更新断言。
- **测试**：新增 `boot-win32-input` 场景：宿主注入按键与鼠标事件，断言 `WM_CHAR` 计数、窗口像素变化、`DispatchMessageA` 返回值；原有 37 场景全部回归。
- **验收**：`GetMessageA` 在无消息时确实让出 CPU（`ps` 可见等待态）；键盘输入能改变 Win32 窗口内容并出现在桌面合成器画面里；没有直接调用窗口过程的代码路径。
- **完成度**：部分（窗口类、消息队列、`DispatchMessageA` 真调用已完成并有 `messages windows=2 posted=12 dispatched=12 paints=2 defproc=4 status=ok` 证据；输入投递、阻塞、`SendMessageA`、`Kind::Compat` 合成均未做）。

---

## 11. 并行执行建议（多代理）

| 批次 | 可并行任务 | 互斥说明 |
| --- | --- | --- |
| 批 1 | T-01、T-03、T-28 | 文件域独立 |
| 批 2 | T-04（独占）、T-13（可与 T-04 并行，域独立）、T-16（域独立） | T-04 是 M1 关键路径 |
| 批 3 | T-05、T-06、T-07 串行（同 memory 域）；T-09、T-14 并行 | 同域禁止并行 |
| 批 4 | T-10、T-11、T-17、T-22 | 域独立 |
| 批 5 | T-25、T-26、T-29、T-33 | 域独立 |
| 批 6 | T-31、T-34、T-35、T-36 | 需硬件/固件资源 |

**通用约束（所有任务）**：
1. 不得删除或弱化现有测试来通过验收。
2. 不得用空实现/假数据/模拟结果代替真实实现。
3. 每次提交必须跑 `cargo test` + 受影响场景 + 全量 37 场景（或 CI 分片）。
4. 修改系统调用/ABI/磁盘格式必须在 `CHANGELOG.md` 记录兼容性影响。
5. 文档同步更新：`README.md`、`ARCHITECTURE.md`、`ROADMAP.md`、`TESTING.md`、`SECURITY.md`（如涉及安全）。
