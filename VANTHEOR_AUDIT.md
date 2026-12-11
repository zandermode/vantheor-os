# VANTHEOR OS 全项目代码审计报告

- 审计日期：2026-12-10
- 审计方式：只读代码审查 + 已有测试脚本与日志核对，未修改任何实现
- 审计范围：`bootloader/`、`kernel/`、`crates/`（34 个）、`tools/`、`tests/`、`.cargo/`
- 关联文档：[VANTHEOR_GAP_ANALYSIS.md](VANTHEOR_GAP_ANALYSIS.md)、[VANTHEOR_SECURITY_AUDIT.md](VANTHEOR_SECURITY_AUDIT.md)、[VANTHEOR_HARDWARE_MATRIX.md](VANTHEOR_HARDWARE_MATRIX.md)、[VANTHEOR_ROADMAP.md](VANTHEOR_ROADMAP.md)、[VANTHEOR_TASKS.md](VANTHEOR_TASKS.md)、[VANTHEOR_ARCHITECTURE_DECISIONS.md](VANTHEOR_ARCHITECTURE_DECISIONS.md)

## 0. 证据分级与术语

本报告不使用「测试通过 = 功能完整」的口径。每条能力都标注证据等级：

| 标记 | 含义 | 判定依据 |
| --- | --- | --- |
| `[H]` | 宿主单元测试 | `cargo test` 真实执行，共 445 项（按 `#[test]` 统计） |
| `[Q]` | QEMU 串口断言 | `tools/vantheor.py` 的 37 个场景，逐行正则断言 |
| `[S]` | 启动自检行 | 内核启动时打印，但没有独立场景或负向用例 |
| `[A]` | 宿主侧旁证 | 截图逐像素、WAV 波形、pcap 抓包、宿主读盘、服务端日志 |
| `[N]` | 无证据 | 只在设计文档或代码注释里出现，未验证 |

**关键结论先说**：全部 445 项宿主测试与 37 个 QEMU 场景都是在 **QEMU/OVMF 虚拟硬件 + 固定设备模型** 上取得的。仓库内**没有任何真实 PC 硬件上的启动或驱动验证记录**（`[N]`）。因此「支持真实 PC 硬件」目前不成立。

## 1. 仓库规模

| 部分 | 文件 | 行数 | 说明 |
| --- | --- | ---: | --- |
| `kernel/src` | 60 个 `.rs` | 37,600 | 含 `hw/`、`gfx/`、`arch/`、`memory/`、`drivers/` |
| `bootloader/src` | 3 个 `.rs` | 1,026 | UEFI 加载器 + 启动 ABI v3 |
| `crates/*` | 34 个 crate | 28,330 | 纯 `no_std` 逻辑库为主，带宿主单测 |
| `tools/vantheor.py` | 1 | 4,933 | 构建、QEMU 编排、37 个场景断言 |
| `tests/` | 2 个 Python | — | 镜像格式与 VMware 编排的宿主测试 |
| 宿主单测 | — | 445 项 | 最大单库 `yaoyan` 72 项、`browser` 45 项 |

单文件规模热点（维护性风险）：`hw/e1000.rs` 3,754 行、`apps.rs` 2,943 行、`proc.rs` 1,771 行、`gfx/mod.rs` 1,500 行、`browser.rs` 1,463 行、`linux.rs` 1,442 行、`main.rs` 1,286 行。这些文件同时承担协议实现、状态机、日志与自检，改动回归面很大。

## 2. 系统结构现状（审计基线）

- 启动：UEFI → `bootloader` 读 `\KERNEL.ELF` → 校验 → `ExitBootServices` → 跳内核；启动 ABI v3（含 `flags` 字段，供安装介质标记用）。
- 地址空间：用户窗口固定 **2 MiB**（`USER_BASE=0x0000_0080_0000_0000`，`USER_WINDOW_BYTES=2<<20`，[memory/mod.rs](kernel/src/memory/mod.rs#L29-L42)），用户镜像 ≤16 KiB、`MAX_PAGES=64`、单次 `read/write` ≤512 字节（[proc.rs](kernel/src/proc.rs#L59-L66)）。
- 并发：进程表 256（堆上增长）、内核线程 64、Linux 兼容层用户线程 16（`crates/uthread`，单核协作）、管道 64×4 KiB、shm 16 段×16 页、每进程 fd 8 个（[proc.rs](kernel/src/proc.rs#L50-L79)）。
- 存储：Vantheor FS，512 B 扇区、双元数据块、32 个文件槽（系统区 4 + 数据区 28）、路径 ≤64 B、单文件 ≤16 KiB、CRC-32（[crates/vantheorfs](crates/vantheorfs/src/lib.rs#L24-L48)、[storage.rs](kernel/src/storage.rs#L25-L34)）。
- 图形：CPU 直接写 GOP 线性帧缓冲；virtio-gpu 另有自有 320×200 扫描输出，桌面合成不走 GPU。
- 兼容层：Linux `SYSCALL` 帧、Win32 `int 0x41` 网关，各自由构建期嵌入的单个冒烟程序驱动。

## 3. 逐模块审计

每个模块按「实现 / 已具备 / 缺失 / 缺陷 / 安全 / 性能 / 接口 / 测试 / 完善方案 / 验收标准」给出。

### M01 启动器与启动协议

- **实现**：`bootloader/src`（1,026 行）+ `crates/boot-protocol`（3 项 `[H]`）。
- **已具备**：GOP 取帧缓冲、读 FAT32 卷上内核、ELF 段与 BSS 校验、启动 ABI v3 传参（含内存映射描述符、RSDP、`flags`）、错误路径 `error open kernel` / `error invalid ELF` `[Q]`。
- **缺失**：无内核签名校验（加载器只验 ELF 结构，签名在内核内做）、无 Measured Boot、无多内核/多发行条目菜单、无 ARM64/RISC-V 入口。
- **缺陷**：加载器与内核共享同一信任假设——加载器被替换则一切失效；`boot-missing-kernel`/`boot-invalid-elf` 只覆盖两种错误。
- **安全**：Secure Boot 未启用（OVMF secure 固件只带微软 db），因此「启动链」在没有固件信任根时无法闭合。
- **性能**：整文件读入内存，无压缩；内核镜像小，暂不构成瓶颈。
- **接口**：`boot-protocol` 结构体是加载器与内核唯一契约，版本字段存在但无兼容性矩阵。
- **测试**：3 个场景（正常/缺内核/坏 ELF）+ 协议结构体单测。
- **完善方案**：加载器前置验签（复用 `release` 的 Ed25519 公钥）、启动 ABI 版本协商、错误码表化。
- **验收标准**：篡改内核任意 1 字节，加载器在 `ExitBootServices` 之前拒绝并给出稳定错误码；连续 100 次启动无 ABI 解析失败。

### M02 内存管理

- **实现**：`kernel/src/memory/mod.rs`（727 行）、`paging.rs`（1,047 行）、`heap.rs`（82 行）+ `crates/memory`（10 项 `[H]`）。
- **已具备**：位图帧分配器（管理 <4 GiB）、四级页表、用户页表构建与权限位、COW（引用计数 `SHARE_COUNTS`，[memory/mod.rs](kernel/src/memory/mod.rs#L53-L58)）、`munmap` 真回收、共享内存窗口 16×16 页、guards=4 的栈保护页、W^X 页表审计 `[Q][S]`。
- **缺失**：内核堆只有单 arena（`heap.rs` 82 行），无多 arena/按 CPU 分片；无内存压缩、无 swap、无大页、无 NUMA；用户窗口 2 MiB 无法容纳真实应用。
- **缺陷**：
  1. 帧分配器的空闲位图上限写死 `MANAGED_LIMIT=1<<32`（4 GiB），超出物理内存的帧不可用（[memory/mod.rs](kernel/src/memory/mod.rs#L21-L27)）。
  2. `SHARE_COUNTS` 是 `[u8; 1M]` 静态数组，引用计数上限 255，超限行为未定义/未检查 `[N]`。
  3. 帧释放依赖调用方路径正确；未找到「帧泄漏计数器」或泄漏断言，只有启动时 `frames verified usable=…` 一次统计。
  4. `copy_on_write_fault` 仅在 `PRESENT|WRITE` 且地址在窗口内时处理，其余 #PF 进入通用异常路径（[trap.rs](kernel/src/arch/trap.rs#L150-L158)），非映射访问无「按需映射/栈增长」。
- **安全**：无 ASLR（全仓库无 `aslr` 命中），用户基址与栈顶固定；无 SMEP/SMAP（见 M04）；`[N]` 缺少对「用户传入未映射地址」的页表级校验（见 M05）。
- **性能**：帧操作全程持 `FRAME_LOCK`（关中断自旋），在多核高频分配下是竞争点；无 per-CPU 缓存。
- **接口**：`memory::map_mmio_page` 被各驱动直接调用，驱动与页表内部耦合。
- **测试**：`boot-wide`（宽地址/大镜像拒绝）、`boot-shm`、`boot-forks`（COW）、`boot-storage` + `memory` 单测；**无内存压力/泄漏长跑用例**。
- **完善方案**：多 arena 堆、per-CPU 帧缓存、帧泄漏计数与启动断言、把 `MANAGED_LIMIT` 改为按 E820 上限、COW 计数改 `u32` 并检查溢出。
- **验收标准**：`fork` 1000 次 / `mmap-munmap` 100k 次后 `frames free` 回到基线 ±0；连续 24 h 内存压测无 OOM 泄漏；COW 计数溢出路径有负向测试。

### M03 进程与线程、调度

- **实现**：`proc.rs`（1,771 行）、`sched.rs`（477 行）+ `crates/runqueue`（21 项 `[H]`）。
- **已具备**：堆上动态进程表（256）与线程表（64）、`fork` 写时复制、`exec`/`wait`/`exit`、管道与命名管道、`select` 掩码、`nice` 权重（大者先派发）、同级时间片、退出帧回收 `[Q]`。
- **缺失**：无截止期调度、无动态时间片、无 CPU 亲和性 API（`pinned` 仅内核线程内部使用）、**用户进程只在 BSP 上被抢占**（[ARCHITECTURE.md](ARCHITECTURE.md#L65)）、内核线程没有退出路径；用户态线程已在兼容层落地（`clone`，见 M13），但只在单核上按 `syscall` 边界协作切换，没有并行。
- **缺陷**：
  1. `SYS_SET_NICE` 无权限校验，进程可自抬权重（[proc.rs](kernel/src/proc.rs#L1144-L1156)），与「普通用户不可提权」目标冲突。
  2. 进程退出回收路径分散在 `proc.rs` 多处，未找到统一的「资源清单」结构，新增资源类型容易漏回收。
  3. 调度锁与机器状态同锁保护，锁粒度为全局；高核数下扩展性差 `[N]`（无 `-smp 8+` 场景）。
  4. 无锁顺序文档与死锁检测（`sync.rs` 仅 64 行）。
- **安全**：`nice` 提权；无进程凭证（uid/gid）概念，权限模型只有账户会话（见 M13/SEC）。
- **性能**：全局调度锁 + 全核 tick 竞争；`ps`/调度统计遍历全表。
- **接口**：`sched::spawn_on` 与 `smp::wake` 直接耦合；`proc` 直接调用 `gfx`/`socket`（接口穿透）。
- **测试**：`boot-procs`、`boot-forks`、`boot-pipes`、`boot-select`、`boot-shm`、`boot-smp`（迁移/窃取）+ 21 项 runqueue 单测；无「用户进程在 AP 上运行」的负向断言（因为做不到）。
- **完善方案**：引入 `ProcessResources` 统一回收、`SYS_SET_NICE` 加权限、每核运行队列 + 用户进程跨核抢占、亲和性系统调用。
- **验收标准**：`-smp 4` 下用户进程 CPU 分布出现非 0 核（`sched: user cpu=0:x,1:x`）；普通用户 `set_nice` 返回 `EPERM`；`fork`/`exit` 循环 10k 次后进程槽与帧归零。

### M04 SMP、中断与异常

- **实现**：`smp.rs`（588 行）、`arch/trap.rs`（459 行）、`arch/apic.rs`、`hw/ioapic.rs`、`ap_trampoline.S`。
- **已具备**：AP 三段式 trampoline + INIT-SIPI-SIPI、每核 GDT/TSS/GS、LAPIC 定时器向量 0x22、TLB shootdown 向量 0x23（epoch 回执）、唤醒 IPI 0x24、异常探针（#BP/#PF/栈保护）`[Q]`。
- **缺失**：无 CPU 热插拔、无 ACPI CPU 生命周期管理、无 NMI/机器检查处理、无 #DF 专用栈（仅 IST2 guard）。
- **缺陷**：**CR4 未设置 SMEP(bit20)/SMAP(bit21)**（`paging.rs` 只处理 PAE/PGE/LA57/PCIDE/PKS，[paging.rs](kernel/src/memory/paging.rs#L39-L47)），内核可执行/读写用户页；中断上下文里存在取全局锁的路径（`IrqLock` 缓解，但 `sched` 锁在 AP tick 中获取），高核数下有优先级反转风险 `[N]`。
- **安全**：SMEP/SMAP 缺失使「内核误用用户指针」从崩溃降级为可利用（配合无页表级校验）；`int 0x41`/`syscall` 网关的用户入口未做栈切换检查的说明缺失 `[N]`。
- **性能**：TLB shootdown 同步等待全核回执（50 ms 超时），大范围 `unmap` 会放大延迟。
- **接口**：`hw/mod.rs` 同时负责枚举与驱动启动，`drivers::start` 与 `hw` 循环依赖边界模糊。
- **测试**：`boot-smp`（4 核 AP ticks/共享计数/shootdown/migrated）、`boot-exceptions` 探针；**无 8 核以上、无 IPI 风暴、无锁竞争统计**。
- **完善方案**：启用 SMEP/SMAP（需先在 #PF 处理里区分内核/用户访问）、#DF IST 栈、每核统计与锁等待直方图。
- **验收标准**：`-smp 8` 连续 1 小时无 hang；开启 SMEP/SMAP 后全部 37 场景通过；故意从内核解引用用户地址触发 #PF 且被识别为 `kernel-user-access` 而非 panic。

### M05 系统调用、IPC 与共享内存

- **实现**：`proc.rs` 系统调用分发、`user.rs`（442 行）、`ipc.rs`（122 行）、`crates/ipc`（3 项）、`crates/cap`（10 项）。
- **已具备**：原生 ABI（`write`/`exit`/`fork`/`exec`/`wait`/`pipe`/`shm`/`nice` 等）、能力令牌（槽位+代次，`GRANT` 子集派生、按端点撤销）、shm 16 段、管道 64 条、`select`。
- **缺失**：无统一 `copy_from_user/copy_to_user` 抽象（`user::read_user_buffer` 只服务管道）、无 `ioctl`、无信号量/消息队列（除 IPC 通道）、无 seccomp 类过滤器。
- **缺陷（重要）**：用户指针校验只做**区间**检查，不校验目标页是否真的映射：
  - `linux.rs::user_range` 只要求 `USER_BASE ≤ addr` 且 `end ≤ USER_BASE+2 MiB`（[linux.rs](kernel/src/linux.rs#L671-L677)）；
  - `user.rs::user_range` 只到 `USER_STACK_TOP`（低 128 KiB，[user.rs](kernel/src/user.rs#L433-L445)）。
  后果：用户传入未映射地址 → 内核直接解引用 → 内核态 #PF（DoS）。未映射区域的 `EFAULT` 语义不存在。
- **安全**：IPC 通道无「发送方身份」校验（`ipc.rs` 122 行无凭证字段）；cap 代次防伪造，但未找到「cap 与进程绑定」的强制检查点清单。
- **性能**：`select` 为轮询掩码，无等待队列；管道为堆上 `Vec`，无零拷贝。
- **接口**：`proc` 直接调用 `socket::command`、`gfx`、`persist`，系统调用层与子系统强耦合，难以单测。
- **测试**：`boot-pipes`、`boot-select`、`boot-shm`、`boot-wide`、`boot-procs`；`ipc`/`cap` 只有宿主单测，内核侧能力检查只在启动自检。
- **完善方案**：`copy_from_user` 逐页校验（查页表 + 范围）、IPC 消息带发送者凭证、`select` 改等待队列。
- **验收标准**：对未映射地址调用任意带指针的 syscall 返回 `EFAULT` 且内核不 panic；每类 IPC 消息都能打印发送者 pid。

### M06 VFS 与文件系统

- **实现**：`crates/vantheorfs`（1,145 行，13 项 `[H]`）、`crates/vfs`（376 行，5 项）、`kernel/src/fs.rs`（342 行）、`docs/vantheor-fs.md`。
- **已具备**：双元数据块 + 序号提交（掉电要么旧块要么新块，[vantheorfs](crates/vantheorfs/src/lib.rs#L485-L512)）、CRC-32、绝对路径、每文件 Ed25519 签名（路径 + payload SHA-512）、系统区/数据区与单向溢出 `[Q]`。
- **缺失**：**无目录树**（32 个扁平槽按路径字符串匹配）、无权限/属主/时间戳、无硬链接/软链接、无文件锁、无 `rename` 原子语义、无大文件（≤16 KiB）、无稀疏文件、无日志/事务、无 `fsck`、无配额、无加密。
- **缺陷**：
  1. 提交单位是整个元数据块（32 槽全量重写），容量与写放大都受限；断电窗口在「payload 写完、元数据未提交」时留下孤儿数据（不损坏元数据，但泄漏空间，无回收器）。
  2. 槽位耗尽是正常返回还是静默丢弃取决于调用方，未找到统一错误码文档 `[N]`。
  3. 删除后槽位复用，但无擦除策略，旧数据可被读取（无安全删除）。
- **安全**：签名只覆盖装机载荷；用户数据 `/home` 不签名（文档已述），可被任意改写；无静态加密（全仓库无 `encrypt`/`AEAD` 用于存储）。
- **性能**：全同步、无页缓存、无预读、无写合并；每次提交 `flush` 整块。
- **接口**：`persist.rs`（849 行）同时承担卷管理、A/B 槽、审计落盘、安装戳，职责过载。
- **测试**：`boot-volume`、`boot-storage`（宿主比对盘镜像哈希）、`boot-persistence`、`boot-signature`、`boot-install`、`boot-ota`；`vantheorfs` 13 项单测覆盖格式与掉电语义。
- **完善方案**：引入 inode/目录项 + 位图分配 + 写前日志（或 copy-on-write 元数据）、`fsck` 工具、配额与属主字段（版本升级 + 迁移）。
- **验收标准**：断电注入（QEMU `-snapshot` + 随机时刻 kill）100 次后 `fsck` 均能恢复到一致状态；支持 ≥1 MiB 文件与 ≥1,000 个目录项；`rename` 在断电后原子。

### M07 块设备、持久化、OTA 与安装

- **实现**：`hw/ahci.rs`（947 行）、`hw/nvme.rs`（742 行）、`persist.rs`、`storage.rs`、`install.rs`（277 行）、`ota.rs`（465 行）+ `crates/ota`（11 项）、`crates/otadiff`（11 项）。
- **已具备**：AHCI `IDENTIFY`/DMA/`FLUSH`/端口复位重试/拔出检测/端口中断重扫、NVMe 复位/admin 队列/IDENTIFY/IO 队列对/读写/FLUSH、A/B 槽 + pending/confirm、OTA 代次防回滚与尝试次数限制、差分补丁（内存内验证）`[Q]`。
- **缺失**：无 USB 存储（xHCI 只做 HID）、无分区表解析（整盘/固定 LBA）、无 TRIM、无 NCQ 队列深度>1、无块层缓存、无设备热插拔事件（AHCI `PCS` 在 QEMU 不置位）、无恢复分区。
- **缺陷**：
  1. 块设备抽象以 `vantheorfs::BlockDevice` trait 为界，但 AHCI/NVMe 各自实现，错误码不统一（`[N]` 无统一 `BlockError`）。
  2. A/B 状态机写入顺序只在文档描述，未找到「状态写入 + flush 顺序」的断言测试。
  3. 差分补丁只在内存验证，不随更新包传输（文档已承认）。
- **安全**：更新包签名覆盖规范编码（由外部钩子验签），但 `crates/ota` 的验签是**回调注入**——内核侧实际校验器是否配置、配置成什么，需要单独审计（见 SEC）。
- **性能**：数据完成仍是轮询（AHCI `CI` 轮询、NVMe 轮询 CQ），没有中断驱动的每命令完成路径；中断目前只用于 AHCI 的端口因（DHRS/PCS/PRCS）。AHCI 的中断路由有两条：固件写了中断线时走 INTx（I/O APIC 重定向项），固件留 `0`/`0xff` 时走该功能的 MSI 能力（`hw/pci.rs::enable_msi` 按 32/64 位布局写入并回读，VMware EFI 实测 `irqs=1 status=ok`）。NVMe 仍无 MSI-X 配置代码 → `[N]`。
- **接口**：`persist` 与 `install`/`ota`/`audit` 交叉调用，环状依赖风险。
- **测试**：`boot-nvme`（两次启动、宿主读盘）、`boot-storage`、`boot-persistence`、`boot-ota`（3 代）、`boot-install`/`boot-install-medium`、`boot-audit`。
- **完善方案**：统一块层（`BlockDevice` + 错误码 + 超时）、NVMe MSI-X 完成、USB 存储类驱动、恢复分区与 `fsck` 入口。
- **验收标准**：NVMe 队列深度 8 随机读写 10 万次 0 错误；拔盘/超时返回统一错误码；OTA 断电注入 50 次后仍能回到已验证代次。

### M08 网络协议栈与套接字

- **实现**：`hw/e1000.rs`（3,754 行）、`kernel/src/socket.rs`（580 行）。
- **已具备**：ARP、DHCP DORA、ICMP echo、UDP（伪首部校验和）、TCP 被动/主动打开、重传、FIN、IPv4 分片重组（2 槽×1400 B，[e1000.rs](kernel/src/hw/e1000.rs#L127-L129)）、IPv6 控制面（NDP）、接收中断、阻塞套接字 API（8 槽、收件箱 4 帧×1600 B、`recv` ≤256 B，[socket.rs](kernel/src/socket.rs#L23-L30)）`[Q][A]`。
- **缺失**：无监听队列（`accept` 只收第一个 SYN）、无 `select`/`poll`/非阻塞、无 UDP 套接字（`sendto`）、无 IPv6 数据面、无拥塞控制/窗口缩放/SACK、无 TIME_WAIT、无 ARP 老化、无分片发送、无路由表、无接口管理（`up/down`、多网卡）、无 netfilter/权限隔离。
- **缺陷**：
  1. 网络状态全在 `e1000.rs` 单文件内，协议栈与驱动未分层；单个 3,754 行文件是最大的回归风险点。
  2. 套接字收件箱深度 4，满即丢并计 `dropped`（[socket.rs](kernel/src/socket.rs#L119-L149)）；`boot-socket` 实测 `dropped=4`，说明真实存在丢弃。
  3. TCP 无拥塞控制，窗口固定；大流量下会退化为停等。
  4. 分片重组槽 2 个，超过 2 个并发分片流即丢包。
- **安全**：无网络权限隔离（任何进程可用全部端口/接口）；TLS 之外的流量明文；DNS 无 DNSSEC。
- **性能**：轮询收发 + 单连接阻塞模型；`service()` 在会话循环中扫描，套接字与演示端点共享同一队列。
- **接口**：`socket.rs` 直接依赖 `e1000::StreamTcp`；`linux.rs` 的 `socketpair` 与内核 socket 无关（两套 socket 概念）。
- **测试**：`boot-net`（DHCP/ICMP/UDP/DNS/TLS/封包抓取）、`boot-socket`（宿主 `hostfwd` 双向 14/12/16 B 核对）；`dns` 9 项、`http` 15 项、`tls` 14 项单测。
- **完善方案**：拆出 `net/` 分层（ethernet/ip/tcp/udp/socket）、监听队列与 `select`、拥塞控制（Reno 起步）、多网卡与路由表。
- **验收标准**：单连接 1 MiB 传输吞吐 ≥1 MiB/s 且无丢包；`accept` 支持 backlog≥4 且第三个 SYN 排队不丢；`poll` 可等待可读/可写。

### M09 TLS、HTTP、DNS 与证书

- **实现**：`crates/tls`（1,681 行，14 项含 RFC 向量与 OpenSSL 互操作）、`crates/x509`（916 行，15 项）、`crates/http`（397 行，15 项）、`crates/dns`（383 行，9 项）、`kernel/src/http.rs`。
- **已具备**：TLS 1.3 客户端（x25519 + ChaCha20-Poly1305）、X.509 解析与 Ed25519 链校验、有效期（CMOS）、SAN、`CertificateVerify`；HTTP/1.0 GET；DNS A 记录 `[Q][A]`。
- **缺失**：TLS 服务端、会话恢复/0-RTT、ALPN/SNI、RSA/ECDSA 证书、CRL/OCSP、HTTPS 之外的代理、HTTP/1.1 keep-alive/chunked/重定向/cookie、AAAA/PTR/EDNS/缓存。
- **缺陷**：证书链只认 Ed25519 与内嵌单锚，真实互联网站点几乎全部不可用（这是产品级阻塞）；无吊销查询使「吊销」只在本地清单层面成立。
- **安全**：TLS 随机数来自内核熵池（计数器 DRBG，明确非 NIST 认证）；时钟只在启动读一次 CMOS，长时间运行后证书有效期判断会漂移。
- **性能**：单连接阻塞、无会话缓存；每次 HTTPS 请求完整握手。
- **接口**：`http.rs` 直接持有 `e1000::StreamTcp`，浏览器、TLS、HTTP 三层与驱动耦合。
- **测试**：`boot-net` 含 TLS 握手与 `tools/tls_server.py` 服务端日志互证；RFC 向量单测。
- **完善方案**：补 RSA/ECDSA 验签（至少 P-256）、SNI/ALPN、会话票据、HTTP/1.1 与重定向、证书链多锚与 CRL。
- **验收标准**：能访问 3 个公共 HTTPS 站点并正确校验；HTTP 重定向 302 跟随；证书过期/域名不匹配必须拒绝并有负向用例。

### M10 驱动框架与设备

- **实现**：`drivers/mod.rs`（735 行）、`hw/` 12 个驱动、`crates/hw-abi`（9 项）、`crates/hal`（6 项）。
- **已具备**：单一注册点、`(vendor,device)` 与类三元组匹配、优先级冲突裁决、MMIO/IO/IRQ/DMA 能力校验、失败隔离与版本回滚、签名白名单（未签名驱动不 Active）、TSC 探测计时 `[Q]`。
- **缺失**：无用户态驱动、无驱动沙箱/独立地址空间、无动态加载（编译期内嵌）、无卸载与热更新、无崩溃转储分析、无兼容性数据库、无厂商 SDK。
- **缺陷**：
  1. 驱动与内核同地址空间、同特权级，任一驱动越界即内核崩溃（`drivers` 的「故障隔离」只隔离探测失败，不隔离运行期故障）。
  2. 设备探测大量硬编码假设（固定 BAR 索引、单设备实例），多网卡/多 GPU 场景 `[N]`。
  3. 中断上下文与驱动锁的关系未文档化（`IrqLock` 用法不一致的风险）。
- **安全**：白名单签名有效，但签名白名单本身由发行清单覆盖；驱动运行期无内存隔离，是最大的安全边界缺口之一。
- **性能**：探测在启动路径同步执行，串行；无异步 probe。
- **接口**：`hw/mod.rs` 同时做枚举与启动，`drivers::start` 回调 `hw` 模块函数，循环依赖。
- **测试**：`boot-drivers`（`registered=11 active=6 failed=1 conflicts=1 rollbacks=1`）、`boot-usb`、`boot-ahci-irq`、`boot-nvme`、`boot-gpu`、`boot-audio`、`boot-hda`。
- **完善方案**：驱动生命周期状态机 + 运行期看门狗、用户态驱动宿主（IPC + IOMMU/DMA 授权）、设备树式资源分配。
- **验收标准**：故意让某驱动空指针，系统仅该设备不可用、其余功能与桌面继续运行；同一驱动二进制可在不重启内核的情况下重载。

### M11 图形合成、桌面与应用

- **实现**：`gfx/mod.rs`（1,500 行）+ `font.rs`/`cjk.rs`/`pinyin.rs`、`wm.rs`（816 行）、`compose.rs`、`apps.rs`（2,943 行）、`crates/compositor`（15 项）、`crates/theme`（5 项）、`crates/ime`（20 项）、`crates/editor`（13 项）。
- **已具备**：CPU 合成到 GOP 线性帧缓冲、固定槽位窗口、脏矩形增量重绘、暗/亮主题（对比度单测）、六个原生应用 + 浏览器窗口、CJK 点阵与拼音输入法、拖拽/焦点/历史/行编辑 `[Q][A]`。
- **缺失**：GPU 加速合成（virgl 无渲染）、多显示器、真正的 HiDPI（渲染仍 1×）、窗口缩放/平铺/多桌面、通知中心、剪贴板、任务管理器、截图/录屏、音量与设备管理、动画合成（有 smoothstep 采样但无独立合成线程）。
- **缺陷**：
  1. `apps.rs` 2,943 行包含全部应用逻辑，任何 UI 改动都触碰同一文件。
  2. 窗口数量固定槽位，未找到「窗口创建失败」的用户可见路径 `[N]`。
  3. 所有绘制在会话线程同步执行，掉帧无背压。
- **安全**：`SYS_PRESENT_FRAME` 允许 ring 3 提交 8×8 瓦片（[user.rs](kernel/src/user.rs#L23-L38)），需确认内核不信任其尺寸/边界（已见 `FRAME_BYTES` 固定，风险低）。
- **性能**：CPU 绘制 + 全屏 memcpy；320×200 之外的分辨率靠 GOP，帧耗时仅 TSC 统计。
- **接口**：`apps` ↔ `wm` ↔ `gfx` ↔ `compose` 四层互相直接调用，`compose` 职责边界模糊。
- **测试**：`boot-shell`（拼写/主题/nice）、`boot-interactive`、`boot-ime`、`boot-browser`（截图像素统计）、`boot-browser-input`、`boot-daily`。
- **完善方案**：应用与窗口服务拆分（每个应用独立模块）、合成器支持 damage list 与可选 GPU blit、多显示器抽象。
- **验收标准**：8 个窗口同时拖动 60 fps（帧耗时 ≤16 ms，TSC 统计）；单应用崩溃不影响桌面；分辨率切换后布局正确。

### M12 浏览器

- **实现**：`crates/browser`（2,222 行 + image 326 行，45 项单测）、`kernel/src/browser.rs`（1,463 行）。
- **已具备**：HTML 子集解析、单列块排版、行内强调 run、链接命中、PPM/`VRL1` 位图、`style` 属性 CSS 子集、内置页面、明文 HTTP 抓取、历史栈与滚动 `[Q][A]`。
- **缺失**：JavaScript、DOM/CSSOM、表格、表单提交、cookie、重定向、缓存、HTTPS 页面、多标签、下载。
- **缺陷**：
  1. 固定容量（64 节点 / 2 KiB 文本 / 320 段），超限拒绝；恶意页面可反复触发解析消耗 CPU（无时间片配额）。
  2. 网络抓取走明文 HTTP，无证书校验，页面内容可被中间人替换。
- **安全**：无同源策略（无脚本即无此问题，但一旦加 JS 必须先建沙箱）；无下载/文件写入路径，攻击面主要为解析器。
- **性能**：零分配设计，单线程排版；大页面直接拒绝而非分页。
- **接口**：`browser.rs` 直接调用 `http`/`e1000`，与网络层强耦合。
- **测试**：`boot-browser`（版式像素统计 `page_lit/heading_px/image_px/style_px/net_px`）、`boot-browser-input`、45 项单测。
- **完善方案**：先 HTTPS（依赖 M09 补齐 RSA/ECDSA），再 DOM 树 + 增量布局，最后 JS 沙箱（独立进程 + 配额）。
- **验收标准**：能渲染 3 个真实站点（含 HTTPS）且不崩溃；恶意 2 MiB HTML 在配额内被拒绝且系统可继续响应。

### M13 兼容层（Linux / Win32）

- **实现**：`linux.rs`（约 2,000 行）、`windows.rs`（1,396 行）、`crates/linux-abi`（9 项宿主测试）、`crates/win-abi`（7 项）、`kernel/userland/*_smoke.rs`、`kernel/userland/linux_dyn_{lib,main}.rs`。
- **已具备**：Linux 40 余个调用号（冒烟 110 次调用）、16 槽 fd 表、11 个 `/proc` 文件、`socketpair` 与命名路径 `socket`/`bind`/`listen`/`connect`/`accept`、4 个独立 epoll 实例、`SIGUSR1` 真实投递 + `rt_sigreturn`；**内核内建动态链接器**：`parse_dynamic` 解析 `DT_NEEDED`/`.dynsym`/`.dynstr`/`DT_HASH`/`PT_TLS`/`.rela.dyn`+`.rela.plt`，`run_dynamic` 把内嵌 `ET_DYN` 可执行文件与真实 `libvn.so` 拷进内核缓冲区、应用 `RELATIVE/GLOB_DAT/JUMP_SLOT/64/TPOFF64` 后建页，按 `PT_TLS` 装配 variant II 静态 TLS（块尾即线程指针，TCB 写自指针，`IA32_FS_BASE` 进 ring 3 前设置），实测 `relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 exit=0`；**Linux 用户线程与 futex**：`crates/uthread` 线程表（10 项宿主测试），`clone` 共享地址空间（`CLONE_VM`/`THREAD`/`SETTLS`/`PARENT_SETTID`/`CHILD_SETTID`/`CHILD_CLEARTID`）、`gettid`、按线程 `set_tid_address`、`sched_yield`、`exit`/`exit_group`、真阻塞 `FUTEX_WAIT`/`FUTEX_WAKE`，切换保存恢复 `rbx`/`rbp`/`r12`–`r15` 并写 `IA32_FS_BASE`，实测 `threads clones=4 exits=5 switches=10 tid_words=5 futex_waits=5 futex_wakes=5 futex_deadlocks=0 live=0 waiting=0 limit=16`；Win32 23 个导入、shim `VANTHEORC.dll`、`LoadLibraryA`/`GetProcAddress`、8 槽内存注册表、窗口类注册（`lpfnWndProc` 必须落在镜像可执行节）、每窗口独立客户区、16 槽消息队列与 `PostMessageA`/`PeekMessageA`/`GetMessageA`/`DispatchMessageA`/`DefWindowProcA`，其中 `DispatchMessageA` 经 `int 0x3f` 回调门在 ring 3 真的调用窗口过程并取回 `LRESULT` `[Q]`。
- **缺失**：用户态 `ld.so`/`glibc`、`PT_INTERP`、多 `DT_NEEDED` 递归、`dlopen`/`dlsym`、`DT_INIT(_ARRAY)`、`IRELATIVE`/`COPY`/`TLS_GD`、`PT_GNU_RELRO` 强制、符号版本；线程**不并行**（单核协作，只在 `syscall` 边界切换）、无 fork 语义、`FUTEX_WAIT_BITSET`/`REQUEUE`/超时未做、无线程组信号与 pthread 运行时、无其它可运行线程的 `FUTEX_WAIT` 返回 `EDEADLK` 并打印 `futex wait refused … runnable=0`；Win32 阻塞 `GetMessage`、`SendMessageA`、菜单/控件/对话框、窗口进桌面合成器、NT 对象与同步、SEH、重定位、Direct3D、音频；两者都**没有真实第三方二进制**（只有构建期内嵌冒烟程序与两个内嵌动态模块）。
- **缺陷**：
  1. 兼容层没有独立地址空间/独立进程模型，直接复用内核子系统（`linux.rs` 直接调 `e1000`/`socket`）；一旦跑真实程序，ABI 缺口会以「内核 panic」而非「进程崩溃」暴露。
  2. Linux 指针校验只到 2 MiB 窗口（见 M05），真实程序 mmap 大内存会直接失败。
  3. Win32 参数传递依赖 `win32_stack_address`（`[rsp+0x28]`），经函数指针调用时第 5 参数仍不稳定，现用 NUL 兜底（已知 workaround）。
- **安全**：兼容层调用不受权限检查约束（与原生 syscall 同一路径，无 uid 概念）；Win32 注册表在内存中，无 ACL。
- **性能**：每个 syscall 走内核分发 + 串口日志分支，日志本身是最大开销。
- **接口**：`linux.rs`/`windows.rs` 与 `proc`/`gfx`/`socket` 直接耦合，无法单独测试。
- **测试**：`boot-release` 内的 `linux: compat ...` 与 `windows: compat ...` 行；无独立场景名，无负向用例（错误指针、非法 syscall 编号）。
- **完善方案**：把兼容层做成独立进程（独立 CR3 + 受限 syscall 白名单），先补齐 `mmap` 大窗口与线程抢占（让用户线程脱离自旋也能被切换），再引入 musl 静态二进制矩阵。
- **验收标准**：至少 1 个外部 musl 静态程序（非自研）运行成功；非法 syscall 返回 `ENOSYS` 而非崩溃；`clone` 创建的线程能并发执行并正确退出（已由 `threads clones=4 exits=5 … live=0 waiting=0` 达成，未达成的部分是真实第三方二进制与用户态忙等线程的抢占）。

### M14 爻言、工具链与构建测试体系

- **实现**：`crates/yaoyan`（lexer/parser/compiler/vm/machine/runtime/format，72 项单测）、`crates/yaoc`、`crates/vasm`（13 项）、`crates/vacc`（12 项）、`kernel/src/yaoyan.rs`、`toolchain.rs`、`tools/vantheor.py`。
- **已具备**：爻言字节码 VM + 原生机器码运行时（35 个 `RuntimeAbi` 槽位）、三级自举固定点、自研汇编器/链接器/C 子集编译器、终端内编辑器与 REPL `[Q]`。
- **缺失**：类型系统（当前整数/文本/清单/物/错误值，无静态类型检查）、泛型、模块（有编译期链接但无包）、标准库（仅内建）、并发模型、优化器、调试信息（无行号表）、跨架构后端、包管理、文档生成。
- **缺陷**：`runtime.rs` 用 `0x7FFE` 标记 + 48 位句柄管理堆对象，未找到句柄耗尽/回收策略的测试 `[N]`；原生后端与字节码语义一致性只靠 10 个用例。
- **安全**：爻言程序可调用 35 个 ABI 槽位，包括文件/进程/图形；无沙箱与资源配额，恶意脚本可耗尽句柄或阻塞会话。
- **性能**：字节码解释器（`vm.rs` 1,263 行）+ 机器码路径；无 JIT、无内联缓存。
- **接口**：`kernel/src/yaoyan.rs` 直接暴露内核服务给运行时 ABI，ABI 版本未版本化。
- **测试**：72 项单测（含字节码↔机器码逐条比对）、`boot-yaoyan-native`、`boot-toolchain`（自研工具链产出 ELF 并在 ring 3 运行）。
- **完善方案**：类型检查器（渐进式）、标准库分层、ABI 版本号、解释器配额（指令数/内存）。
- **验收标准**：类型错误在编译期报告（≥20 个负向用例）；单个脚本 100 万条指令内不阻塞会话；ABI 变更需版本号递增且旧脚本仍可运行。

## 4. 跨模块接口问题（按严重度）

1. `proc` / `linux` / `windows` 直接调用 `socket`、`e1000`、`gfx`、`persist`，没有中间接口层；替换任一子系统都要改系统调用层。
2. `hw/mod.rs` 既做 PCI 枚举又启动驱动，`drivers::start` 反向调用 `hw`，形成循环依赖。
3. `persist.rs` 同时承担卷、A/B 槽、审计、安装戳，是事实上的「第二内核」；`install`/`ota`/`audit` 都依赖它。
4. 两套 socket 概念：内核 `socket.rs`（TCP）与 Linux `socketpair`（Unix），无统一 `File` 抽象。
5. `e1000.rs` 内同时有网卡驱动、ARP/DHCP/ICMP/UDP/TCP/IPv4/IPv6 与 TLS 连接入口，无分层。
6. 启动 ABI 有版本字段，但加载器与内核没有版本兼容矩阵与拒绝策略。
7. `crates/compositor` 与 `kernel/src/gfx`、`wm`、`compose` 三层职责重叠，边界只靠注释。

## 5. 测试覆盖地图与「测试 ≠ 完整」的具体例证

| 场景 | 覆盖内容 | 证据强度 | 该场景**不能**证明的事 |
| --- | --- | --- | --- |
| `boot-release` | 全量启动、兼容层、账户、包管理、桌面、审计 | 串口断言 + 44 条 PASS | 真实硬件、长时间稳定性、并发压力 |
| `boot-socket` | 宿主双向 TCP | 宿主逐字节核对 | 多连接并发、监听队列、UDP |
| `boot-gpu-gl` | virgl 上下文/资源/`SUBMIT_3D` | 串口 `accepted=0 response=0x1205` | 任何渲染能力 |
| `boot-hda-capture` | 采集 DMA 通路 | `host_input=silence` | 真实麦克风录音 |
| `boot-nvme` | NVMe 读写与数据卷 | 宿主读盘 | 队列深度>1、热插拔、错误恢复 |
| `boot-smp` | 4 核 AP、shootdown、窃取 | 计数断言 | 8 核以上、锁竞争、用户进程跨核 |
| `boot-browser` | 版式与像素 | 截图统计 | HTTPS、JS、真实站点 |
| `boot-release-keys` | 生产密钥签名 | 串口 `keys=production` | 生产密钥缺失时的失败关闭（当前是回退） |
| `boot-release-tamper` | 篡改清单拒绝启动 | 串口错误行 | 加载器阶段拒绝（签名在内核） |

**明确缺口**：没有任何负向并发用例、没有长时间浸泡（最长 300 tick）、没有断电注入、没有内存压力、没有 8 核以上、没有真实硬件、没有第三方二进制、没有 fuzzing。

## 6. 成熟度评分（1=原型，5=生产）

| 维度 | 分数 | 依据 |
| --- | ---: | --- |
| 启动与内核基础 | 3 | 启动链完整、异常探针、SMP 可用；无 SMEP/SMAP、无崩溃转储 |
| 内存与进程 | 2 | COW/回收可用，但 2 MiB 窗口、无压力测试、无泄漏计数 |
| 存储 | 2 | 格式可掉电安全提交，但 16 KiB/64 路径/无目录/无权限/无 fsck |
| 网络 | 2 | IPv4 基本可用、有阻塞套接字；无拥塞控制/队列/多路复用 |
| 安全 | 2 | 混合签名链完整，但信任根自证、SMEP/SMAP 缺失、TOTP 上串口、密钥可回退 |
| 图形与桌面 | 2 | 桌面可用，但无 GPU、无多显示器、无应用隔离 |
| 驱动 | 2 | 框架设计完整，运行期无隔离、无用户态驱动 |
| 兼容层 | 1 | 只有自研冒烟程序；动态链接/共享库/静态 TLS/`clone` 用户线程/阻塞 futex 已通，仍缺真实第三方二进制、线程抢占与 fork 语义 |
| 语言与工具链 | 3 | 自举成功、机器码后端可用；缺类型系统与标准库 |
| 工程化（构建/测试/发布） | 3 | 445 单测 + 37 场景 + 可复现构建；无 CI、无 fuzz、无真实硬件矩阵 |
| **综合** | **2.2 / 5（功能验证型原型，接近可演示系统）** | 不以功能数量计，以稳定性/安全性/硬件覆盖计 |

## 7. 结论

1. 这是一个**实现密度很高、证据纪律很好**的原型：几乎每个能力都有串口断言，文档对边界的描述基本诚实。
2. 阻碍它成为「稳定可靠系统」的不是功能数量，而是四类结构性缺陷：
   - **地址空间规模**（2 MiB 用户窗口、16 KiB 镜像、64 页上限）；
   - **隔离强度**（无 SMEP/SMAP、驱动同特权级、兼容层无独立进程）；
   - **存储能力**（16 KiB 文件、无目录/权限/fsck/加密）；
   - **信任根自证**（密钥可回退、无 Secure Boot/TPM、LMS 状态不持久化）。
3. 因此下一阶段必须**先做架构性改造（M1–M3）再扩功能**，否则新增功能会持续叠加在这些缺陷之上。
4. 具体差距与分期见 [VANTHEOR_GAP_ANALYSIS.md](VANTHEOR_GAP_ANALYSIS.md) 与 [VANTHEOR_ROADMAP.md](VANTHEOR_ROADMAP.md)；安全项编号与修复验收见 [VANTHEOR_SECURITY_AUDIT.md](VANTHEOR_SECURITY_AUDIT.md)。
