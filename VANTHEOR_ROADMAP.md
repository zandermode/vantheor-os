# VANTHEOR OS 分阶段研发路线图（2026 Q4 起）

- 本文件是**里程碑级**路线图；仓库原有的 [ROADMAP.md](ROADMAP.md) 是**逐项功能台账**（第 N 项做了什么、证据行是什么），两者不冲突：台账记录历史，本文件决定顺序。
- 排序原则：先修结构性缺陷（地址空间/隔离/权限/存储/信任根），再扩功能（网络/图形/生态），最后多架构。
- 每个里程碑都有**量化退出标准**；未达标准不得进入下一里程碑（允许并行准备）。

## 里程碑总览

| 里程碑 | 主题 | 依赖 | 预计影响面 |
| --- | --- | --- | --- |
| M0 | 审计与工程基线 | 无 | CI、静态分析、证据门禁、文档 |
| M1 | 地址空间与内存地基 | M0 | `memory/`、`proc`、`linux`/`windows`、加载器 |
| M2 | 权限模型与内核隔离 | M1 | `proc`、`vfs`、`drivers`、syscall、`account` |
| M3 | 存储 v4 与可靠持久化 | M1 | `vantheorfs`、`fs`、`persist`、`install`、`ota` |
| M4 | 网络完备与多路复用 | M2 | `e1000`、`socket`、新 `net/` 层 |
| M5 | 图形加速与桌面成熟 | M1、M2 | `virtio_gpu`、`gfx`、`wm`、`apps` |
| M6 | 应用运行时与开发生态 | M1、M2、M3 | 动态链接、ABI、SDK、包管理 |
| M7 | 发行信任根与安全启动 | M2、M3 | `release`、`build.rs`、Secure Boot/TPM |
| M8 | 真实硬件矩阵 | M3、M4、M5、M7 | 驱动、固件适配、硬件数据库 |
| M9 | 多架构（ARM64 / RISC-V 64） | M1、M2、M3 | `arch/`、`crates/hal`、构建矩阵 |

## M0 审计与工程基线（1–2 周量级的工作量，不含时间承诺）

**范围**
- 把 7 份审计文档纳入仓库并建立索引。
- 新增 CI（当前无 `.github/`）：`cargo test`（445 项）、`cargo clippy -D warnings`（现有 78 条内核 warning 需先清零或白名单化）、镜像构建、37 个 QEMU 场景（允许分片并行）。
- 建立「证据门禁」：任何能力声明必须在 `TESTING.md` 有场景名 + 断言，否则 CI 失败（脚本检查 ROADMAP 行与场景名对应）。

**退出标准**
1. CI 在干净环境从零构建成功，总时长 ≤60 min。
2. `cargo clippy` 0 error；warning 数量从 78 降到 ≤20 且有清单。
3. 37 个场景在 CI 上稳定通过 3 次连续运行（无 flaky）。
4. 审计文档 7 份齐备并被 README 索引。

**风险**：CI 上无法跑 QEMU 硬件加速（TCG 慢）→ 分片 + 缓存 `target/`。

## M1 地址空间与内存地基

**范围**
1. 用户地址空间从 2 MiB 扩到 **≥1 GiB**（多级页表按需映射），支持按需 `mmap` 与栈增长。
2. `copy_from_user/copy_to_user`（逐页查页表、`EFAULT` 语义）。
3. 帧泄漏计数 + COW 引用计数改 `u32` + 溢出检查。
4. 启用 SMEP/SMAP（配合 #PF 区分内核/用户访问）。
5. 用户镜像上限从 16 KiB 提到 ≥4 MiB；`MAX_PAGES` 动态化。

**关键文件**：`kernel/src/memory/{mod,paging}.rs`、`kernel/src/arch/trap.rs`、`kernel/src/proc.rs`、`kernel/src/linux.rs`、`kernel/src/user.rs`、`kernel/src/memory/heap.rs`。

**退出标准（量化）**
1. `boot-wide` 扩展为「1 GiB `mmap` + 逐页写读校验」通过。
2. 未映射地址调用 10 个带指针 syscall 全部返回 `-EFAULT`，内核无 panic。
3. `fork` 1,000 次 + `mmap/munmap` 100,000 次后 `frames free` 回到基线 ±0。
4. SMEP/SMAP 开启后 37 场景全绿，并新增 `boot-smep` 负向场景。
5. 内存压力场景：分配至 OOM 触发优雅 `ENOMEM`，不 panic。

**依赖**：M0。**风险**：页表改造影响所有子系统，需要一次性合并窗口。

## M2 权限模型与内核隔离

**范围**
1. 进程凭证：`uid/gid/groups/capabilities`，`fork`/`exec` 继承与清除规则。
2. 文件权限：VFS 层 `mode/uid/gid` 检查（依赖 M3 的格式字段，可先做内存模型）。
3. 系统调用权限表：每个 syscall 标注所需 capability（`CAP_SYS_NICE`/`CAP_SYS_BOOT`/`CAP_NET_BIND`/`CAP_SYS_ADMIN`）。
4. 驱动运行期隔离第一步：看门狗 + 故障只标记设备不可用。
5. 移除开发期的串口 TOTP 泄漏（release 构建）。

**关键文件**：`kernel/src/proc.rs`、`kernel/src/account.rs`、`kernel/src/login.rs`、`crates/account`、`kernel/src/fs.rs`、`kernel/src/drivers/mod.rs`。

**退出标准**
1. `guest` 会话：`nice` → `EPERM`、`reboot` → `EPERM`、bind 80 → `EACCES`，且各产生审计事件。
2. 越权访问 3 类资源（他人 shm、`/boot`、设备 MMIO）全部被拒并有审计。
3. 故意注入空指针的测试驱动：系统继续运行，桌面/网络可用。
4. release 构建串口日志中无六位 TOTP。

**依赖**：M1。**风险**：权限检查会暴露现有「默认允许」路径，需逐条补测。

## M3 存储 v4 与可靠持久化

**范围**
1. Vantheor FS v4：inode/目录树、长路径（≥255 B）、大文件（≥1 MiB）、`mode/uid/gid/mtime`、硬链接/软链接。
2. 写前日志或 CoW 元数据 + `fsck` 工具（宿主可运行）。
3. 断电注入测试框架（QEMU 随机时刻 kill + `-snapshot`）。
4. 加密：每文件 AEAD（密钥由账户密钥派生），或明确记录「本阶段不做」。
5. 块层统一：`BlockDevice` trait + 统一错误码 + 超时；NVMe MSI-X 完成。

**退出标准**
1. 断电注入 100 次：`fsck` 全部恢复一致（0 次不可挂载）。
2. 目录 1,000 项、单文件 1 MiB 读写校验通过。
3. 权限矩阵测试：owner/group/other × rwx 共 27 组用例全部正确。
4. `fsck --repair` 对 5 类注入损坏（坏块/坏元数据/孤儿 payload/重复路径/截断）全部修复。
5. 旧盘（v3）升级到 v4 的迁移工具通过，回滚可回 v3。

**依赖**：M1。**风险**：格式变更涉及安装器/OTA/审计，需版本协商。

## M4 网络完备与多路复用

**范围**
1. 拆分 `net/` 分层：ethernet / ipv4 / icmp / udp / tcp / socket。
2. 监听队列（backlog）+ `select`/`poll`（等待队列，非轮询）+ 非阻塞模式。
3. TCP 拥塞控制（Reno 起步）、窗口缩放、TIME_WAIT。
4. UDP 套接字与 `sendto/recvfrom`。
5. IPv6 数据面（echo/UDP）。
6. ARP/NDP 老化、DHCP 续租、路由表与多网卡。
7. 端口权限（<1024 需 `CAP_NET_BIND`）。

**退出标准**
1. 单连接 1 MiB 传输 ≥1 MiB/s，校验和逐字节一致。
2. `backlog=4`：4 个并发连接全部成功，第 5 个被拒而非丢弃。
3. `poll` 同时等待 4 个 socket，事件顺序正确。
4. IPv6 ping/UDP 在 slirp 或宿主侧服务可回环（需先确认 slirp 能力，否则用双 QEMU 或 socket 对）。
5. 非特权进程 bind 80 → `EACCES`。

**依赖**：M2（端口权限）、M1（缓冲大小）。**风险**：TCG 下吞吐不具代表性，需注明测量环境。

## M5 图形加速与桌面成熟

**范围**
1. virgl 真实渲染路径：补齐 Mesa 级状态对象（rasterizer/framebuffer/shader），或**明确决策放弃**并改用 2D 加速（二者择一，写入 ADR）。
2. 合成器：独立合成线程/双缓冲、damage list、60 fps。
3. 多显示器抽象（至少识别 2 个 scanout）。
4. 窗口：缩放/平铺/多桌面/最小尺寸约束。
5. 字体：矢量字体（TrueType 子集）替代点阵。
6. 音频：混音器 + 音量控件 + 录音（需真实输入源或明确标注限制）。
7. 系统应用：截图、任务管理器、通知中心、剪贴板。

**退出标准**
1. 8 窗口拖动 60 s，帧耗时 P95 ≤16 ms（TSC 统计）。
2. 分辨率 1280×800 / 1920×1080 切换后布局正确（截图比对）。
3. 单应用崩溃不影响桌面（需 M2 的隔离）。
4. 音频：44.1 kHz 立体声混音两路，宿主 WAV 波形正确。

**依赖**：M1、M2。**风险**：virgl 需要大量 Mesa 语义，工作量极大；ADR 需提前拍板。

## M6 应用运行时与开发生态

**范围**
1. 动态链接器（`ld.so` 最小实现：`PT_INTERP`、`DT_NEEDED`、符号解析、重定位）。
2. 共享库（`.so` 加载与 `dlopen` 最小集）。
3. 线程：`clone` + TLS + futex（阻塞）。
4. ABI 版本化（`vantheor-abi-v1`），变更需版本号 + 兼容层。
5. 应用包：安装/更新/卸载 + 权限声明 + 沙箱（独立进程 + capability）。
6. SDK：头文件 + 示例 + 文档；调试器（最小符号化回溯）；性能分析（采样）。

**退出标准**
1. 1 个外部静态 musl 程序运行成功；1 个动态链接程序运行成功。
2. `clone` 创建 4 线程并发计算，结果正确且无泄漏。
3. ABI 兼容测试：v1 程序在 v1.x 内核上运行不重新编译。
4. 应用沙箱：越权访问被拒且应用崩溃不影响系统。

**依赖**：M1、M2、M3。**风险**：动态链接是最难的单点，需先做 ELF 重定位子集。

## M7 发行信任根与安全启动

**范围**
1. **生产密钥缺失时构建失败**（`VANTHEOR_ENFORCE_KEYS=1` 或 `release` profile）。
2. 固定信任根：根密钥长期固定，签发型密钥；LMS 状态落盘（已用叶编号）并防回滚。
3. Secure Boot：自定义密钥库（PK/KEK/db）签名 loader，或 TPM 2.0 PCR 封印（二选一先落地）。
4. 离线签名流程：Ed25519 + LMS 双半（LMS 用 Rust 工具，宿主脚本调用）。
5. 吊销：CRL 或本地清单 + 版本号，支持紧急吊销。
6. 审计密钥移出镜像（TPM 或外部签名服务）。

**退出标准**
1. 删除生产种子后 `release` 构建**失败**，错误信息明确。
2. 自建 Secure Boot 密钥链下，未签名 loader 被固件拒绝；签名 loader 正常启动。
3. LMS 状态文件被回滚时，签名器拒绝签名（`state-rollback`）。
4. 篡改任意发行产物 → 启动失败并给出稳定错误码。

**依赖**：M2、M3。**风险**：需要固件密钥管理与物理安全；本机无 `swtpm` 时 TPM 路径无法验证。

## M8 真实硬件矩阵

**范围**：按 [VANTHEOR_HARDWARE_MATRIX.md](VANTHEOR_HARDWARE_MATRIX.md) 的 HW-1..HW-3 推进；补齐 PCIe ECAM、MSI-X 通用层、USB 存储、电池/热区。

**退出标准**
1. 3 台实机均启动到桌面，串口证据入库（`hardware/*.json`）。
2. 每台机器记录 8 类设备状态（网卡/存储/输入/音频/GPU/电源/USB/ACPI）。
3. 任一设备 probe 失败不影响启动，且原因可读。
4. 连续 20 次冷启动成功率 100%。

**依赖**：M3、M4、M5、M7。**风险**：硬件获取与固件差异不可控。

## M9 多架构

**范围**
1. `arch/` 完全抽象：启动、页表、中断控制器、上下文切换、原子、syscall 入口、CPU 特性、SMP 启动。
2. ARM64 优先（QEMU `virt` + GICv3 + PL011），再到 RISC-V 64（`virt` + PLIC）。
3. 每架构独立构建与测试矩阵，**不允许只编译就宣称支持**。

**退出标准**
1. ARM64 在 QEMU `virt` 启动到 shell，执行 ≥10 条命令。
2. 每架构的测试场景集合独立且在 CI 中运行。
3. 架构无关代码占比 ≥70%（按行统计）。

**依赖**：M1、M2、M3。**风险**：这是独立的大工程，不应与功能开发争抢同一批人力。

## 建议研发顺序（甘特式依赖）

```
M0 ──> M1 ──> M2 ──> M3 ──> M4 ──> M5
        │      │      └────> M6
        │      └───────────> M7 ──> M8
        └──────────────────> M9（可与 M4/M5 并行）
```

并行建议（多代理）：
- M1 与 M0 的 CI 建设可并行（不同文件域）。
- M3（存储）与 M4（网络）在 M1 完成后可并行。
- M5（图形）依赖 M1/M2，但浏览器/字体等子项可先行。
- M9 需要单独人力，不与 M2–M5 共享同一批关键文件。
