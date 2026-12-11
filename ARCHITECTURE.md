# Vantheor OS 系统架构

Vantheor OS 面向 x86_64 UEFI PC，采用自主的模块化微内核和原生用户态系统服务。Rust `no_std` 是引导器与内核的首选实现方式，汇编用于固件交接、异常入口、寄存器保存和特权级切换。QEMU 和 OVMF 提供首个可复现的测试平台。系统在退出 UEFI Boot Services 后由 Vantheor 内核执行。

## 当前工程边界

首个引导里程碑串联 UEFI 加载器、独立静态 ELF 内核、版本化启动参数和 COM1 串口输出。加载器负责读取文件、映射 ELF、取得最终 UEFI 内存图、退出 Boot Services、建立初始栈并跳转。内核首入口验证 CPU 交接状态、ELF 数据与 BSS、启动参数和启动内存覆盖，并报告实际内存图信息。实测结果见 [TESTING.md](TESTING.md)。

第二个引导里程碑在 BSP 上建立 GDT、TSS、IDT 和独立异常栈。常规启动、真实断点与页故障已通过 VMware Workstation 实测。第三个里程碑使用 UEFI 内存图建立启动页帧分配器，切换到 Vantheor 自己的四级页表，验证页帧读写与真实保护页故障。自检阶段的页表与异常探针在 IF 为 0 时运行；自检结束后 I/O APIC 接管的键盘/鼠标中断与 100 Hz APIC 定时器打开，机器进入常驻会话，不再停机。通用内核堆、APIC、IRQ、定时器、调度、Ring 3、IPC、系统服务和桌面均已落地，详见下文各节；服务接口、系统调用约定与磁盘格式仍按当前落地实现为准。[启动内存接管](docs/boot-memory.md)

## 特权边界与依赖

| 层 | 职责 | 依赖方向 |
| --- | --- | --- |
| UEFI 引导器 | ESP 文件访问、ELF 装载、引导内存与 CPU 交接 | UEFI、启动 ABI、早期串口 |
| 特权内核 | CPU、本地中断、页表、线程、调度、IPC、能力、系统调用 | 硬件与窄架构抽象 |
| 启动服务管理器 | 首个用户进程、服务发现、按策略授予初始能力、健康检查 | 原生内核 ABI |
| 设备与核心服务 | 设备管理、块设备、VFS、网络、身份、进程策略、音频、输入 | 能力、IPC、受控共享内存 |
| 系统体验服务 | 图形、包管理、兼容运行时、门户 | 核心服务协议 |
| 应用 | Vantheor 原生应用和兼容环境中的应用进程 | 各自 SDK 与受限服务端点 |

内核持有线程上下文、地址空间、对象和能力表。进程服务处理创建策略、环境、服务身份、父子关系和退出状态，内核提供执行这些策略所需的最小机制。用户态驱动按设备取得 MMIO、IRQ、DMA 能力，设备管理服务处理枚举和生命周期。早期串口和 CPU 中断控制保留在内核的引导路径。

### 依赖与自主边界（审计口径）

以下结论可直接复核：`Get-Content Cargo.lock | Select-String 'source = '` 的行数为 0，`crates/*/Cargo.toml`
的全部依赖都是 `path = "../…"` 仓库内路径。也就是说：

| 项 | 现状 |
| --- | --- |
| Rust 依赖 | 21 个 workspace crate 全部在仓库内；Cargo.lock 无任何来自 crates.io 的包（没有 `bitflags`、`log`、`uefi` 等第三方库），内核只用 `core`/`alloc` |
| 内核与系统调用 | `no_std` Rust + 仓库内唯一汇编文件 `kernel/src/arch/exceptions.S`（异常入口）；GDT/TSS/IDT、页表、调度、IPC、`int 0x40`/`SYSCALL` 与 `int 0x41` 网关均为本仓库实现 |
| 引导与固件接口 | `bootloader/` 用仓库内自写的 UEFI 绑定（未使用 `uefi` crate）完成文件读取、ELF 装载与 Boot Services 退出 |
| 密码学 | Ed25519（`crates/ed25519`）与 LMS 后量子签名/证书（`crates/pqsign`）是仓库内实现，SHA-256/SHA-512 在 `crates/integrity` |
| 文件系统/网络/图形/音频/驱动 | 全部在 `kernel/src/` 与 `crates/`（`vantheorfs`、`vfs`、`hw/e1000.rs`、`hw/virtio_gpu.rs`、`hw/ac97.rs`、`hw/hda.rs`、`drivers/` 等）自写 |
| 仓库外依赖 | 只有构建/测试工具：rustc + LLVM 链接器、QEMU、OVMF 固件，以及构建期宿主编译 Windows PE 冒烟程序所用的 `x86_64-pc-windows-gnu` 目标 |

边界说明：本仓库目前是**单体内核**（一个 `no_std` 内核二进制，内部按 `crates/` 模块化），"用户态服务 +
能力制 IPC" 的目标架构尚未拆分为独立服务进程；实现自主 ≠ 工具链自主，编译器、链接器、固件与模拟器仍是
外部组件。当前只有 x86_64 一条架构路径（`kernel/src/arch/`、`x86_64.ld`、`BOOTX64.EFI`），
ARM64 与 RISC-V 尚无代码。多核方面已能从 MADT 取出全部已启用 LAPIC 的 APIC ID 并按 `-smp 4` 验证
（`VANTHEOR smp: cpus=4 bsp=0 apic_ids=0,1,2,3`），并通过低端内存三段式 trampoline + INIT-SIPI-SIPI
真正启动 AP：每个 AP 装自己的 GDT 拷贝（清 TSS busy 位）、`ltr`、16 KiB 堆栈、GS 基址 per-CPU 块与
LAPIC 周期定时器（向量 0x22，避开键盘占用的 0x21），日志给出 `ap online=3 cpus=4` 与每核 tick
（`ap ticks=1:313,2:312,3:311 stalled=0`）。调度已改为**每核运行队列**：线程表只由 `SCHED` 一把锁保护，
`crates/runqueue` 决定「本核下一个跑谁」，AP 的 0x22 分支与 BSP 的 0x20 分支走同一段
`dispatch`（保存中断帧的 RSP、按轮转选线程、返回要恢复的 RSP），所以 AP 真的在执行内核线程
（`idle_ticks=1034` 来自被迁移线程在 AP 上的 tick）；空队列的核会从「等待 ≥2 个线程」的队列里窃取一个
**可迁移**线程，启动线程与 IPC 线程固定（pinned）在 BSP 上。证据：
`VANTHEOR sched: queues cpus=4 dispatched=0:312,1:1,2:1,3:1 migrated=2 steals=2 pinned=2`、
`VANTHEOR sched: wake ipi sent=1 received=1`（`spawn_on` 把线程放到 AP 后立刻用向量 0x24 唤醒它，
不等下一个周期）。跨核一致性另有：IPI 向量 0x23 的 TLB shootdown（BSP 广播、AP `invlpg` 并按 epoch
回执，50 ms 超时判失败）接入 `map_mmio_page`/`map_low_page`/`remap_data_page`/`remap_code_page`，
且每个 AP 的 tick 同时累加到一个共享 `AtomicU64`，浸泡后核对 `shared` 与各核 tick 之和
（`shared=936 per_cpu=936 lag=0 processors=3`）。优先级是静态的：`runqueue` 先取本核就绪线程中的最高
级别，同级再按游标轮转，所以高优先级线程不必等满一圈，低优先级线程在高优先级可运行时拿不到 CPU；
高于启动线程的线程完成后调用 `retire` 自行离开队列（否则会把启动线程饿死），槽位随即复用。证据：
`VANTHEOR sched: priority high=2 low=1 first=high high_at=1 low_at=2 ran=2`。同级共享还有一个
**时间片**维度：线程带 `quantum`（一片允许的派发次数，默认 0 即每次派发都轮转），`used` 记本片已用
次数，片内 `pick` 直接返回被中断的线程，片用尽才轮转，被切换进来时 `used` 清零（被高优先级抢占后
重新获得的是一整片）。证据：`VANTHEOR sched: quantum slice=2 threads=2 turns=3,3 keeps=4
rotations=4`（片内保持 4 次、片用尽轮转 4 次，两个自检线程各被切换进 3 次）。边界：时间片是静态值、
无动态调整/多级反馈/老化，`used` 为 8 位，用户进程仍走 `proc::preempt` 的独立路径因此没有用户态
`nice`；无优先级继承/捐赠/老化、无截止期调度，`retire` 不回收线程栈；窃取只在「本核没有可跑线程」
时发生（不做周期再平衡），用户进程仍只在 BSP 上抢占。

## x86_64 引导链

1. 固件识别 GPT 磁盘上的 FAT32 EFI 系统分区，并执行 `/EFI/BOOT/BOOTX64.EFI`。
2. 引导器从同一卷读取 `/VANTHEOR/KERNEL.ELF`，验证 x86_64 ELF64 `ET_EXEC` 和装载段。当前内核从 `0x02000000` 起采用链接地址等于物理地址的布局。
3. 引导器向固件申请内核目标页、专用 128 KiB 栈和保留的交接缓冲区，装载段文件内容并清零内存尾部。栈从 64 KiB 提升到 128 KiB：挂载已有数据卷的路径（`Image` 解码、元数据提交、移交静态存储各保留一份副本）会越过 64 KiB，`boot-volume` 第二次启动曾因此在栈上触发 #PF。
4. 引导器获取最终内存图与映射键，退出 Boot Services。映射键失效时重新获取并重试。
5. 关闭可屏蔽中断，清除方向标志，切换专用栈，按 SysV AMD64 调用约定以 `RDI` 传递 `BootInfo`。首入口继承固件页表和描述符，在建立自己的 CPU 环境前保持中断关闭。
6. 内核直接访问 16550 兼容 COM1 端口输出信息。当前引导路径无需调用 UEFI Runtime Services。后续页帧分配器将保留相应固件区域。

交接结构和生命周期见 [启动 ABI](docs/boot-protocol.md)。固定装载地址降低初期重定位复杂度，代价是要求目标物理范围可用。可重定位内核和独立页表将在需要扩大硬件覆盖面时接入。[UEFI 2.11 Boot Services](https://uefi.org/specs/UEFI/2.11/07_Services_Boot_Services.html)

## CPU、中断与时钟

引导核先接管 GDT、TSS 和 IDT，再推进中断控制器接管。同步 CPU 异常在 IF 为 0 时仍可进入处理器异常入口。异常模块统一有错误码和无错误码的入口栈形态，并按异常类型报告向量、错误码、故障指令地址以及页故障的 `CR2`。独立 IST 栈减少关键异常依赖受损栈的风险。详细边界与测试判据见 [x86_64 CPU 描述符与异常](docs/x86-exceptions.md)。

外部中断接管需要通过 ACPI MADT 枚举中断控制器和处理器，再实现本地 APIC、I/O APIC、IRQ 路由和跨核 IPI。完成门控、栈、转发与中断应答验证后，才在受控路径开启可屏蔽中断。

先用一个引导核完成时钟源选择、定时事件和抢占实验。单调时钟用于超时和调度，UTC 墙钟由时钟服务校准，事件定时器按能力检测选用本地 APIC 或 TSC deadline。辅助核按固件拓扑（MADT）启动，各自装载 GDT/TSS 拷贝、私有栈、GS 基址 per-CPU 块与周期定时器；跨核同步（IPI、TLB shootdown、每核运行队列）验证通过后，多核调度已接入：每个核只派发自己队列里的线程，空闲核从更忙的队列窃取可迁移线程。

### 架构边界（HAL）

内核只支持 x86_64，但机器相关的调用点已经收口到一个显式边界上。`crates/hal`（`vantheor-hal`，`#![no_std]`）定义 `Target`（`x86_64`/`aarch64`/`riscv64`，只有 `X86_64::implemented()` 为真）与 `Platform` trait：页大小、CPU 标识、单调 tick、端口 I/O 能力与中断开关状态；`Stub` 是给宿主测试用的确定性实现（6 项测试覆盖目标名、页大小、tick 推进与饱和、中断状态）。内核侧 `kernel/src/arch/hal.rs` 用 `static PLATFORM: X86_64` 把接口接到真实实现（`apic::id`、`sched::timer_ticks`、`pushfq` 读 IF、4 KiB 页），启动后立即打印 `VANTHEOR arch: hal target=x86_64 page=4096 cpu=.. ticks=.. ports=io interrupts=off`，该行已进入 `BOOT_PREFIX`，因此每次回归都在断言边界真的解析到了运行中的机器。

边界是明确的：`target()` 只会返回 `X86_64`。内核镜像格式、四级页表、GDT/TSS/IDT、xAPIC/IOAPIC 与 UEFI 启动协议都还是 x86_64 专属代码；仓库的 QEMU 套件里没有 `qemu-system-aarch64`/`qemu-system-riscv64`，因此 AArch64 与 RISC-V 没有启动证据，只记录为方向，任何"支持多架构"的说法都不成立。

## 网络栈（IPv4 与 IPv6）

IPv4 路径在 `kernel/src/hw/e1000.rs`：ARP 缓存（8 条）、DHCP 租约、ICMP echo、分片重组（2 槽 × 1400 字节）与两个 TCP 端点（被动监听 2323、主动连接宿主 2324）。接收中断只把整帧复制进 4 槽队列，解析与发送都在会话线程里完成，因此中断上下文里不做协议处理。

阻塞套接字 API 在 `kernel/src/socket.rs`：8 槽描述符表（`Free/Open/Bound/Listen/Connected`）、4 槽帧收件箱与 `open`/`bind`/`listen`/`accept`/`connect`/`send`/`recv`/`close`。`e1000::socket_accept` 从收件箱或接收环等 SYN、回 SYN-ACK、校验 ACK 序号后才认为连接建立，并可接收随末次 ACK 到达的首批数据；`socket_connect` 复用 `StreamTcp` 的 SYN/SYN-ACK/ACK。`service()` 把目的端口属于某个描述符的 TCP 帧交给 `socket::deliver`，阻塞调用在超时前自己排空同一会话队列，所以中断先到的帧不会丢。终端 `socket ...` 命令是它的唯一驱动入口，每个操作都写一条 `VANTHEOR socket:` 证据行。边界：单线程阻塞（一次一个阻塞调用）、固定 8 个描述符、无 `select`/`poll`/非阻塞、无监听队列、无套接字选项与 UDP/IPv6 套接字。

DNS 解析在同一条 IPv4 路径上分两步。`crates/dns`（`vantheor-dns`，`#![no_std]`、无分配、无依赖）负责报文：`encode_query` 写 id、递归位、QDCOUNT=1 与长度前缀 QNAME 加 QTYPE=A/QCLASS=IN，并拒绝空名、空标签、超 63 字节标签、非法字符与超 255 字节总长；`parse_response` 校验 id 与 QR 位，跳过问题区与压缩指针名称，只保留 `A`/`IN`/长度 4 的记录（CNAME 与 AAAA 被跳过而不是误读），越界判 `BadRecord`、字段不全判 `Truncated`，返回 rcode、截断位与最多 8 个地址。内核先用自己的查询拼一条应答验证编解码（`dns selftest`），再向 DHCP 租约里的解析器发真实 UDP 查询：先按 ARP 解析解析器地址、失败回退网关 MAC，最多 3 次、每次限时轮询接收环，命中后按 id 与端口匹配并解析。`boot-net` 实测 `dns query name="example.com" server=10.0.2.3 id=0x5644 attempts=1 answers=2 address=172.66.147.243 status=ok`，这是 slirp 转发给宿主解析器后拿回的真实应答；没有应答或应答为空时分别打印 `reason=no-response`/`reason=empty`，不会把未解析当成成功。边界：只有 UDP 明文、只解析 A 记录，没有 EDNS、AAAA/PTR/MX、缓存与 TTL 老化、重试退避、DoT/DoH 与响应保护，也没有套接字层（查询是启动路径上的阻塞例程）。

IPv6 是同一对收发环上的独立控制面，没有扩展头链、分片与 SLAAC：

- 地址：由 MAC 生成 modified EUI-64，得到 `fe80::/64` 链路本地地址；发 Router Solicitation 并解析 Router Advertisement 的源链路层地址、前缀信息与 MTU 选项，按通告的 `/64` 组成全球地址。QEMU 的 slirp 不回应 RS，日志会写 `ipv6 router advertisement status=unavailable fallback=static-prefix` 并退回静态 `fec0::/64`，不会假装收到了通告。
- 邻居发现：`NDP_CACHE` 8 条，查找命中计数 `NDP_HITS`/`NDP_MISSES`。解析先发 solicited-node 组播（`33:33:ff:XX:XX:XX`）的 Neighbor Solicitation，后端不答时用 IPv4 ARP 已学到的下一跳 MAC 再试一次，日志标 `next_hop=arp-hint`。反方向同样实现：收到针对本机地址的 NS 时回 Neighbor Advertisement（Solicited+Override、带 Target Link-Layer 选项）。这一条是必需的——对端不先学到本机 MAC，就发不发回任何包。
- 数据面：ICMPv6 echo 与 UDPv6 都按 IPv6 伪首部计算校验和，回包校验和必须折叠为 0（`ones_complement(reply, pseudo) == 0`）才接受；`ipv6_frame_selftest` 用内存构造的报文验证头部往返、RA/NA 解析与两种伪首部校验和（`checks=5/5`）。
- 证据：`boot-net` 断言 `ipv6 selftest checks=5/5`、`ipv6 global ...`、`ipv6 ndp target=...`、`icmpv6 echo ...`、`udp6 echo ...` 与 `ipv6 summary ... solicitations_answered=N`，并用 `-object filter-dump` 抓 `build/boot-net.pcap`，解析后要求两个方向都真的出现：本机发出的 NS（ICMPv6 135）、应答的 NA（136）以及来自对端的 IPv6 帧。
- 边界：**slirp 在应答 NS 之后仍不把 ICMPv6 echo 与 UDP 回包交给客体**，所以日志写 `reply=absent` 与 `status=unavailable`，没有端到端数据面证据；IPv6 没有扩展头、分片、DAD/SLAAC 生命周期与多路由器。

## 内核熵池

`crates/entropy`（`vantheor-entropy`，`#![no_std]`，只依赖 `crates/integrity` 的 SHA-256）是内核唯一的随机源，构造是 SHA-256 计数器模式发生器：

- 吸收：`absorb(label, bytes)` 计算 `SHA-256(key ‖ label ‖ bytes ‖ counter)` 作为新密钥并把计数器与吸收计数加一，所以同样字节吸两次也会改变密钥。
- 输出：`fill(out)` 每 32 字节块取 `SHA-256(key ‖ "vantheor drbg output" ‖ counter)`，全部输出后再用 `"vantheor drbg rekey"` 派生新密钥，因此两次长度相同的 `fill` 永不返回同一串字节（8 项宿主测试固定了确定性、不同种子、连续调用差异、非对齐长度与未播种行为）。
- 健康行：`fingerprint()` 是 `SHA-256(key ‖ 标签)` 的前 4 字节，单向，所以串口能证明池已播种而不泄漏密钥位。
- 内核侧（`kernel/src/entropy.rs`）：在**设备初始化之前**（`main` 里紧接 GDT/IDT、内存与堆之后，`hw::init` 之前）吸收四类互相独立的次优样本——RDRAND 4 个 64 位字、64 次连续 `RDTSC` 的低字节、CMOS 时钟的 Unix 秒、一个栈地址；`absorbed=4`，`sources=` 按实际结果列出（没有 RDRAND 的 CPU 打印 `sources=tsc,clock,stack` 而不是冒充硬件源）。
- `kernel/src/hw/rdrand.rs` 先用 CPUID leaf 1 的 ECX bit 30 判定指令是否存在，判存在才调用 `_rdrand64_step`（重试 16 次）。这道门是必须的：在没有 RDRAND 的 CPU（QEMU 默认 `qemu64` 就没有）上直接执行会 `#UD`，早期版本因此在启动自检里打出 `fatal exception vector=6` 并停在会话之前。
- 使用方：TLS 的 ClientHello 随机数（`kernel/src/hw/e1000.rs` 打印 `random=csprng`）、`kernel/src/account.rs` 的每启动盐与 MFA 密钥、`kernel/src/package.rs`/`kernel/src/ota.rs` 的每启动 Ed25519 种子、`kernel/src/linux.rs` 的 `getrandom` 与入口栈 `AT_RANDOM`。
- 边界：这不是 NIST SP 800-90A 的 Hash_DRBG，没有认证，也不声称对已知密钥的攻击者具备预测抗性；只在启动吸收一次，没有按请求重新播种、熵估计与启动后健康测试（只有来源、样本数与单向 fingerprint）；`fill` 在未播种时仍会产出字节，`Pool::seeded()` 如实报告这一点；`tools/vantheor.py` 用 `-cpu qemu64,+rdrand` 让 TCG 模型带 RDRAND，物理机行为未验证。

## 发行密钥与信任根

发行签名有两把密钥，都由 `tools/keys/new_release.py` 从操作系统熵源生成，落在 `tools/keys/release/`：

- `release_ed25519.seed` → 公钥 `release_ed25519.pub`：签发行清单、每个装机载荷的 `(路径, 内容)` 签名与安装摘要；`kernel/build.rs` 把它写进 `volume_signatures.rs` 的 `VOLUME_PUBLIC_KEY` 与证书的 `ed25519` 槽位。
- `release_root_lms.seed` → 公钥 `release_root_lms.pub`：签发两级证书链里的发行者证书（LMS 根每次构建按清单内容派生 epoch，因此同一根种子在不同构建里得到不同的根密钥，链仍自洽）。
- 私钥文件由 `.gitignore` 排除，公钥入库；`--rotate` 先把当前四份文件整体移进 `tools/keys/release/archive/<UTC 时间>/` 再生成新对。构建期 `check_ed25519_public`/`check_pq_public` 会把签入公钥与种子重新派生的结果比对，半拷贝或错配直接让构建失败，并提示先轮换。
- 生产种子缺失时 `release_keys()` 回退 `tools/keys/dev_ed25519.seed`/`dev_root_lms.seed`，打印 `cargo:warning`；内核发行行末尾的 `keys=production|development` 让每个启动日志都能自证用了哪套信任根，`release_test` 会比对 `signer=` 前 16 位与签入公钥。
- **审计签名密钥是派生密钥**：`AUDIT_SIGNER_SEED = SHA-256("vantheor-audit-signer/1" ‖ 发行种子)`，配套 `AUDIT_PUBLIC_KEY`；`persist.rs` 的 `volume_read_signed_with`/`volume_write_signed_with` 让审计快照读写只用这一对，其他落盘内容仍用发行密钥对。这样**发行种子不进镜像**：镜像持有者拿到的只是一把能伪造审计日志、不能伪造发行清单的派生密钥。
- 边界：私钥仍是构建机上的文件（无 HSM/TPM 封装、LMS 半无离线脚本）；审计密钥随镜像分发；`archive/` 只是本地轮换记录；开发 TLS CA 独立于发行密钥，不随 `--rotate` 轮换。根密钥签发的吊销表已接入启动校验：生产表为空、自检表写入本次签名者 key id，`release.rs` 先验签再匹配，命中即拒绝；离线 Ed25519 清单签名由 `tools/keys/offline_sign.py` 完成，LMS 半仍由 `crates/pqsign` 在构建期产出；Secure Boot 与恢复分区未实现。

## TLS 1.3 客户端

`crates/tls`（`vantheor-tls`，`#![no_std]`、无分配，依赖 `crates/integrity` 的 SHA-256、`crates/ed25519` 与 `crates/x509`）是自研的 TLS 1.3 客户端，密码学原语也在同一 crate 内：

- 原语：SHA-256 HMAC（RFC 2104）、HKDF-Extract/Expand（RFC 5869）与 `HKDF-Expand-Label`、ChaCha20（RFC 8439 的 20 轮块函数）与 Poly1305（26 位肢体、`2^130-5` 约减、末端 `2^128` 补位）、AEAD 记录的 nonce 为「IV 低 8 字节 ⊕ 序列号」、X25519（radix-2^51 域运算与蒙哥马利阶梯）。
- 握手：ClientHello 只声明 `TLS_CHACHA20_POLY1305_SHA256`、`x25519` 与 `TLS 1.3`（`supported_versions`），带 SNI、`supported_groups`、`signature_algorithms`、`key_share` 与 32 字节兼容会话 id；解析 ServerHello 后按 RFC 8446 §7.1 推导握手密钥与应用密钥，校验服务端 `Finished`（`HMAC(finished_key, Transcript-Hash)`），再发兼容 `ChangeCipherSpec` 与客户端 `Finished`，随后切换应用密钥。记录层会把多个握手消息从记录里拆开重组，因此服务端把 `EncryptedExtensions`/`Certificate`/`CertificateVerify`/`Finished` 分装在不同记录或合并在一条里都能处理。
- 对端认证：`Certificate` 消息按 TLS 1.3 的 `CertificateEntry`（u24 DER 长度 + DER + u16 扩展长度）拆开，交给 `crates/x509` 的 `Chain` 解析；`x509::verify` 逐级用 Ed25519 验证签名、要求签发者是带 `keyCertSign` 的 CA、检查 `pathLength`、签发者与主体名、每张证书的有效期窗口，并用叶证书 SAN 匹配调用方给出的主机名（通配符只允许最左一整段），链顶必须命中调用方内嵌的可信锚。随后 `CertificateVerify`（方案 0x0807）用叶证书公钥验证「64 个空格 + `TLS 1.3, server CertificateVerify` + 0x00 + 转录哈希」，只有链与握手签名都通过才继续；任一失败返回 `bad-peer-certificate` / `bad-certificate-verify` 并断开，`Client::certificate_error()` 给出 x509 的具体原因（`untrusted-root`、`host-mismatch`、`expired` 等）。
- 密码学边界：只实现 Ed25519 证书链，RSA/ECDSA 链以 `unsupported-signature` / `unsupported-key` 拒绝而不是放行；无 CRL、OCSP、name constraints 与吊销；ClientHello 随机数来自内核熵池（`crates/entropy`，日志 `random=csprng`，不是 TSC 抖动）；有效期由 CMOS RTC 的启动读数提供（`hw::rtc`，无 NTP 校正）。
- 传输与证据：`kernel/src/hw/e1000.rs` 新增一条阻塞式 TCP 字节流（`StreamTcp`，独立于事件驱动的两个端点，实现 `vantheor_tls::Stream`），在启动路径上直接轮询收发环、按序 ACK、只重发一次 SYN；`tls_demo` 连 `10.0.2.2:4443` 完成握手、发 `GET / HTTP/1.0` 并解密响应。`boot-net` 断言 `VANTHEOR tls: connect ... status=ok`、`handshake cipher=0x1303 group=x25519 ... server_auth=chain peer_verified=1 chain_depth=2 cert_bytes=613 anchors=1 anchor=dev-ca clock=cmos now=…  status=ok`、`request bytes=40 sent=yes`、`response bytes=51 text="HTTP/1.0 200 OK..Content-Length: 12....VANTHEOR-TLS" status=ok`，同时检查 `tools/tls_server.py`（OpenSSL 3.5.7）自己打印的 `CIPHER=TLS_CHACHA20_POLY1305_SHA256 VERSION=TLSv1.3` 与落盘的明文请求字节。
- 信任根来源：`tools/tls_server.py` 用 `tools/keys/dev_tls_ca.seed` 派生开发 CA，签发 `vantheor.local` 的 Ed25519 叶证书并把「叶 + 根」作为链发出；`kernel/build.rs` 只把该种子的**公钥**写进 `tls_trust.rs` 并 `include!` 进镜像，因此内核验的是真签名而不是共享秘密。
- 宿主侧另有互操作用例：11 项 RFC 向量测试之外，`handshake_against_a_real_tls13_server` 会现场启动 `tools/tls_server.py` 并跑完整握手与一次 HTTP 往返，所以「能和自己互通」不足也由此排除；`handshake_refuses_an_untrusted_chain` 与 `handshake_refuses_a_foreign_host_name` 两个反向用例证明认证是失败即断（分别得到 `untrusted-root` 与 `host-mismatch`）。共 14 项。

## 浏览器 HTTP 客户端

浏览器只取一次响应并渲染，所以这一层刻意做成「纯编码 + 阻塞取回」两段，而不是套接字 API：

- `crates/http`（`vantheor-http`，`#![no_std]`、零分配、15 项宿主单测）只处理字节：`parse_url` 拆出 host/port/path（默认 80 与 `/`；拒绝非 `http://`、userinfo、IPv6 字面量、空主机与非法端口），`parse_ipv4` 只认四段十进制，`build_get` 写请求行、`Host`（端口非 80 才带）、`Connection: close` 与 `User-Agent`，`parse_head` 读状态行与头（头名大小写不敏感、值去空白、`Content-Length` 必须是数字、`Transfer-Encoding: chunked` 以 `unsupported-transfer` 拒绝），`body_len` 在声明长度时截断、否则读到关闭。所有函数都在借用缓冲上工作，宿主测试因此能逐字节核对。
- `kernel/src/hw/e1000.rs`：TLS 的阻塞流被抽成 `stream_connect_to(ip, port, local_port)`（按五元组连接；RST 立即失败，静默对端重试三次后报 `connect-timeout`），`http_get` 复用它在调用方缓冲里收发。请求期间 `POLLING` 置位：接收中断只读 `ICR` 清线、不把帧搬进事件队列，否则轮询会取不到应答段。
- `kernel/src/http.rs`：4 KiB 的 `RESPONSE` 静态缓冲（网络 I/O 不持页面锁——`IrqLock` 会关中断）与 4 KiB 的 `PAGE`（URL + 正文 + 长度）。成功时打印 `VANTHEOR http: get url=… host=… status=… received=… body=…`；任何失败（非法 URL、主机名、连接、响应头）都生成 `<title>Network error</title>` 的错误页并打印 `stage`/`reason`，因此 `browse` 之后永远有文档可画。
- `kernel/src/browser.rs`：页面地址改为自带字节的 `Address`，`State`/`Info`/`View` 全用它，抓取页与内置页同型；历史栈是 `HistoryEntry { address, kind, index }`，回退/前进能重放内建页、抓取页、运行时生成的搜索页与书签页；`open_url` 对 `http://` 先 `http::fetch` 再排版，链接点击也走同一条路径，所以页面里的 `http://` 链接同样会抓取。`apps.rs` 的 `browse` 命令改走 `open_url`。
- 表单与焦点：`<input name action>` 在 `crates/browser` 里是 `Block::Input`（名字进节点文本、目标进独立 intern 表），排版给出 22 px 高、最宽 260 px 的矩形并支持命中测试。内核侧焦点只有三种（页面 / 地址栏 / 第 n 个字段），地址栏与每个字段都有 96 字节定长 `Field`，所以敲键不会重排页面；`submit` 把地址栏交给 `open_url`，把字段拼成 `action?name=value`（值百分号编码）。`about:search?q=` 与 `about:bookmarks` 由 1600 字节静态缓冲生成，生成时做 HTML 转义；书签以每行一个 URL 存于数据卷 `/home/bookmarks`，启动时读回、`bookmark add/remove` 整表重写。
- 边界：只支持明文 `http://` 与点分十进制主机（主机名要同步 DNS，未做）；无重定向、cookie、认证、代理、缓存、分块与压缩；请求在会话线程内阻塞，期间桌面不重绘（键盘仍由中断入队）；响应截断到 4 KiB，解析器只保留 2 KiB 文本；页面输入框最多 4 个、只有块级 `<input>`，没有 `<form>`、密码/复选/下拉/多行与客户端校验；书签最多 8 条、只有 URL、写入非原子；断开端口在 QEMU 用户态网络里静默丢包，所以拒绝表现为超时。

## 会话安全、终端管道与日常路径

- 锁屏（`kernel/src/login.rs`）：独立于启动自检账户表的 `Users` 实例、`AtomicBool locked` 与阶段机（口令 / 一次性码）。`lock(reason)` 记录原因串并打印 `VANTHEOR session: locked reason=…`；`tick(now)` 用 100 Hz 调度 tick 累计空闲，到期自己抬起锁屏并打印 `reason=idle`；`activity()` 由每个输入事件重置计数。口令失败三次进入本次启动内的 `locked_out`；通过后 `totp` 码接受当前/上一步并拒绝重放，`CHALLENGE_TICKS` 60 s、`MFA_STEP_TICKS` 30 s。合成器 `gfx::paint` 在锁屏时只画 `draw_lock` 面板，会话把按键先递给锁屏状态机。
- 终端管道（`kernel/src/pipeline.rs`）：先匹配 `>>` 再匹配 `>`，目标按 `cat` 约定解析；body 按 `|` 切段，每段经 `vantheor_shellcmd::resolve` 规范化后由固定阶段表执行（`echo`/`cat`/`grep`/`wc`/`ls`/`pwd`），上一段输出作为下一段标准输入，单管道上限 `PIPE_BYTES = 1024`，超限报错而不是截断。重定向复用 `fs::write_persistent`，所以它和 `save` 一样同时落 ramfs 与数据卷。
- 复制、移动与删除：`cp`/`mv` 读源文件字节后写目标（`mv` 仅在目标成功后才删源），`rm` 走 `fs::remove_persistent` → ramfs `remove` + `persist::volume_remove`（`vantheor_fs::remove_file` 后 `commit` 元数据块），因此删除跨重启保持；`/apps` 等签名目录不允许运行时删除。Files 窗口的 `C`/`D` 走同一组函数，复制目标是 `/home/<name>.copy`。
- 时钟与电源显示：`hw::rtc::now_hms`/`hour_minute` 把 CMOS 启动读数加 tick/100 折算成 UTC；面板 `panel_clock`/`panel_source` 画真实时分与 `AC`/`BAT` 药丸，`clock`/`battery` 命令查询同一数据。电池存在性由 `hw::acpi::has_battery` 扫 DSDT 里的 `PNP0C0A`（packed EisaId 小端 `41 d0 0c 0a` 或字符串），只回答存在性——内核没有 AML 解释器，`_STA`/`_BIF`/`_BST` 不求值，所以有电池时电量为 `unknown`。
- 边界：开机不强制登录；开发构建把一次性码打到串口（生产必须带外）；管道无引号/转义/变量/子 shell/`2>&1`；`cp` 不复制目录、不保留元数据；`rm` 无回收站与递归；面板时钟随重绘更新、无秒针与 NTP。

## 自研工具链

`crates/vasm` 与 `crates/vacc` 让仓库里的 C 源码变成原生 ELF，不调用任何系统 C 编译器、汇编器或链接器：

- `crates/vasm`（`vantheor-vasm`）是 x86-64 汇编器与静态链接器。输入按行解析：`.text`/`.rodata`/`.data`、标签、`.global`、`.byte`/`.quad`/`.ascii`/`.string`；指令覆盖 64 位整数算术与比较、`setcc`、`push`/`pop`、`lea`（RIP 相对）、`mov`（寄存器/32 位立即数/`[base+disp32]`）、`movzx`（`al` 与 `[base+index]`）、条件与无条件跳转、`call`/`ret`/`int`。链接把 `.text` 放在 `0x0000_0080_0000_0000`（即 `memory::USER_BASE`）可读可执行、`.rodata` 只读、`.data` 可写，各自独占一页；只写非空的 `PT_LOAD`（加载器拒绝 `memsz == 0` 的段），并回填 32 位 PC 相对与 64 位绝对地址。
- `crates/vacc`（`vantheor-vacc`）在它之上实现 C 子集：`int`/`char`/`void` 与指针（一律一个 64 位字）、函数与原型、局部变量、`if`/`else`、`while`、`return`、赋值与 `== != < <= > >= + - * / % && || !`、`[]` 字节取值与字符串字面量（去重进 `.rodata`）。调用按 System V 寄存器序（`rdi`/`rsi`/`rdx`/`rcx`/`r8`/`r9`，最多 6 个），被调方在序言里把参数落到自己的栈槽；`write`/`exit` 是内建，直接生成 `int 0x40`，因此演示程序不需要 libc。表达式走「左值入栈、右值入 rax、`pop rcx` 后合并」的简单模型，`&&`/`||` 用独立标签短路。
- 集成：`kernel/build.rs` 在构建期调用 `vantheor_vacc::translate` 与 `vantheor_vasm::compile`，把 `kernel/userland/toolchain_demo.c` 编成 ELF 写进 `OUT_DIR`，用 `cargo:rustc-env` 把路径与统计（函数数、字符串数、镜像字节数）交给内核，`kernel/src/toolchain.rs` 用 `include_bytes!` 嵌入并经 `proc::spawn` 交给真实调度器；终端命令 `toolchain` 触发，`boot-toolchain` 场景断言镜像行、程序自己的两行输出与 `exit pid=… status=0`。
- 边界：无预处理器、无全局变量与 `.bss`、无 `struct`/`union`/`enum`/`typedef`、无 `for`/`switch`/`break`/`continue`、无函数指针与变参、无浮点与 SSE、无优化器、无调试信息、无共享库与动态链接；汇编器只接受上面列出的指令形态，遇到其它助记符报错而不是猜。

## 爻言机器码的值运行时

`crates/yaoyan/src/runtime.rs` 是机器码后端与语言值语义之间的唯一桥。设计分三层：

- 值表示：整数保持裸 i64（不做装箱），其余值（文本、清单、物、错误）是 `OBJECT_TAG | index`，`OBJECT_TAG = 0x7FFE_0000_0000_0000`；判定规则是 `word >> 48 == 0x7FFE`，低 48 位是句柄表下标。句柄表是 `Vec<Value>`，对象分配后不移动，所以调用方手里一直是一枚 64 位字。下标越界时回退为 Int——极端正整数与 `0x7FFE` 前缀重合是已声明的近似边界。
- ABI 表：`RuntimeAbi` 为 `#[repr(C)]`，偏移 `+0 runtime`、`+8 constants`、`+16 unit`、`+24 unsure`、`+32` 起 35 个函数槽（输出、转文、清单五件、长度/字节/截段/取字/认数/是数/缓冲转文、物三件、错误三件、算术、比较、与/或、二/一元、tick、读文、取参、装/弹处理器、修剪、加字段）。shim 一律 `extern "sysv64"`——Win64 的默认 `extern "C"` 会用 `rcx` 传第一个参数，在宿主上直接崩，这条约束由测试固定。
- 降级与回填：`machine.rs` 为每个值操作码生成 `mov r11, imm64(表占位)` → `mov rdi, r11` → 保存 `[rbp - scratch_rsp]` → `and rsp, -16` → `call qword [r11+32+8*slot]` → 恢复 `rsp`，site 与常量偏移记进 `Image`，`bind_runtime(table)` 装载期一次性回填（与 `bind_globals` 同一套补丁）。帧比纯整型映像多两个 scratch：`scratch_value` 暂存造物中间记录，`scratch_rsp` 保存对齐前的栈指针。
- `试` 与失败：编译时不生成跳转表，而是 `lea rsi,[rip+disp32]` 取捕获地址、`mov edx,slot`、`mov rcx,rbp`、`mov r8,rsp` 后调 `SET_HANDLER`；`raise` 把错误值写到 `[rbp-8*(slot+1)]`，再用 `mov rsp/mov rbp/jmp` 长跳回 `失` 段。每个函数返回前调 `TRIM(rbp)` 弹出本帧装入的处理器，因此跨调用的处理器不会泄漏到调用者的帧。
- 证据与边界：宿主 10 个用例直接执行生成的机器码，并与字节码 VM 逐条比对输出（文本与 `转文`、清单构造/取值/改存/连串、物取字段、错误值跨做法、`试` 捕获除零、三值逻辑、文本按内容比较、未捕获失败记录）。`crates/yaoc` 的 `原生` 在 `Image::needs_runtime()` 为真时明确拒绝并报调用点与常量数：ELF 映像尚未携带运行时（要把 `Runtime` 与分配器一起写进映像），所以可独立启动的仍是纯整型程序。

## 拼音输入法

`crates/ime`（`vantheor-ime`，`#![no_std]`、无分配、无依赖）只做组合与候选策略：`Composer` 保存 ≤16 字节拼音缓冲与 8 个一页的候选，`feed(Key, table)` 返回 `Action::{Pending, Commit(codepoint), Consumed, Pass}`；空格提交首候选、数字选当前页、回车提交、Esc 取消、退格缩短，候选按表顺序前缀匹配，翻页夹紧不环绕。字典不编进 crate：调用方每次传入 `&[(&str, u32)]`，因此宿主测试用固定小表、内核用生成的完整表。

字典由 `tools/gen_pinyin.py` 从 `kernel/src/gfx/cjk.rs` 的 408 个点阵字生成：`pypinyin` 取首读音、去声调、只保留 `[a-z]+`，按（音节，码点）排序写入 `kernel/src/gfx/pinyin.rs`，共 389 条；缺的 19 个都是标点/符号，重跑脚本输出字节一致。

内核侧 `kernel/src/apps.rs` 只在终端窗口接管输入：`Ctrl+Space` 切换（`ime_toggles`），组合态里字母、数字、空格、回车、Esc、退格先交给 `Composer`，`Commit` 的码点编码成 UTF-8 写入终端缓冲；`gfx::draw_terminal` 在输入行下方画 `IME <组合串> 1.<候选> ...` 与页码。`boot-ime` 场景在 QEMU monitor 里真实发键：`ctrl-spc` → `lie` → `1` → 回车 → `ctrl-spc`，串口依次出现 `ime: active=1 text="l"...`、`ime: active=1 text="lie" candidates=1 page=1/1 first=列`、`commits=1` 与 `VANTHEOR session: command="列" reply="etc/ readme.txt apps/ home/ "`，因此汉字命令名第一次由键盘输入并执行。

边界：单音节前缀查表，没有词组/整句输入、词频排序、多音字上下文与自造词；内核没有把 `PageNext/PagePrev` 接到方向键，候选页只能用数字键选当前页；输入法只接在终端，编辑器窗口仍是纯 ASCII。

## 常驻会话、真实输入与进程模型

启动自检的终点不再是停机，而是 `kernel/src/session.rs` 的常驻主循环（`session::run`）：

1. 队列空则执行 `sti; hlt; cli`——`sti` 的影子只覆盖下一条指令，因此不会在开启中断与休眠之间丢事件；缓冲池为空的 `hlt` 让整机靠中断推进。
2. `apps::pump()` 排空输入队列并分发到焦点窗口，返回 `Batch { events, scene, pointer }`：只有 `scene`（窗口开合、按键、主题切换等真正的场景变化）才整帧重绘，指针批走脏矩形（`wm::take_damage` 的窗口矩形 ∪ `gfx::repaint_pointer` 的新旧精灵矩形）。锁屏状态下指针与按钮事件不产生任何绘制——锁屏不画光标，锁屏只对按键重绘一次。
3. `proc::wake()` 把 `wake_at <= timer_ticks()` 的阻塞进程提升为就绪。
4. 轮转派发至多 `PROC_LIMIT` 个就绪进程，每轮一次 `dispatch`（退出、让出或定时抢占后返回）。

定时器必须在会话前重新点亮：浸泡测试为让最终报告确定性而调用 `arch::apic::stop()`，`arch::apic::restart()` 用标定期保存的计数值重装周期（LVT 周期模式 + `TIMER_INIT`）。漏掉这一步的后果是整个会话只在按键中断时推进，`sleep` 永不醒来。中断向量约定：定时器 `0x20`、键盘 `33`、鼠标 `44`；`trap::dispatch` 对 `vector >= 32` 先 `apic::eoi()`，再按向量分派。

输入是真正的中断路径，不是脚本注入。`hw::init_interrupts` 依次：把 8259 主从屏蔽字写 `0xff`（否则固件留下的使能线会以意外向量进入 IDT）→ 从 MADT 取 I/O APIC 窗口与 GSI 覆盖 → `IoApic::init` 读 `IOAPICVER` 得重定向项数 → `mask_all()` 清空固件遗留项 → `route_isa(1, 33)` 与 `route_isa(12, 44)`：按 `ISA IRQ + 覆盖` 算 GSI，先带 `MASK` 写低字与高字目的 APIC ID，最后解除屏蔽并回读校验向量与屏蔽位。`input::enable_interrupts` 通过 `0x64` 命令字打开键盘/鼠标中断、清翻译位、发 `0xF4` 让鼠标进入流模式。处理程序在中断上下文里组包，且**按 `0x64` 状态寄存器的 AUX 位（bit 5）分派字节而不是按中断线**：两条中断线共用同一个输出缓冲，电平触发的 IRQ1 可能仍在断言时缓冲里躺着鼠标字节，若当成扫描码读走就会让之后每个鼠标包整体错位——这正是按下鼠标键曾经丢事件的原因。一次 `drain_controller` 循环把状态寄存器里所有待取字节取完并按来源分派（键盘处理 `0xE0` 前缀、Shift 与断码；鼠标按 3 字节包做符号扩展、钳制到屏幕并按按键位变化入队 `Event::Button`，同时打印 `VANTHEOR input: button pressed=… pointer=x,y buttons=…`）。

PS/2 之外还有一条完整的 USB 输入路径：`kernel/src/hw/xhci.rs` 在 `hw::init` 里按 class 0x0c / subclass 0x03 / prog-if 0x30 选中控制器，BAR0 用写全 1 回读测出真实长度后逐页 `map_mmio_page` 成不可缓存映射。驱动流程为：清 `USBCMD.RS` 停机 → 等 `USBSTS.HCH` → `HCRST` → 等 `CNR=0` → 写 `DCBAAP`、`CONFIG.MaxSlotsEn`、`CRCR`（`RCS=1`，环形表尾是带 `TC` 的 Link TRB）→ 写 `ERSTSZ=1`、`ERSTBA`、`ERDP`（运行期寄存器基址 + 0x20 起才是中断器 0；`ERSTBA` 高半写下去时才让控制器锁存段表）→ `RS=1`。端口按 `PORTSC` 处理：未供电先置 `PP`，有 `CCS` 才做 `PR` 复位并等 `PRC`，写回时清掉 RW1C 变化位且不碰 `PLS`。枚举用 `ENABLE SLOT`（命令完成事件的 bit31:24 给出槽号）→ `ADDRESS DEVICE`（输入控制上下文加槽与 EP0，EP0 的 dequeue 指向自建控制环、bit0 为 DCS）→ 真实 `GET_DESCRIPTOR` → 解析配置找 HID 引导接口 → `SET_CONFIGURATION`/`SET_PROTOCOL(0)`/`SET_IDLE(0)` → `CONFIGURE ENDPOINT` 挂 EP1 IN，然后向报告环压一个 Normal TRB 并按 DCI 敲 doorbell。控制传输的 Setup/Data/Status 三个阶段都按 xHCI 语义填 TRB：Setup 带 `IDT` 与 `TRT`，Data 阶段 `DIR=1` 表示设备到主机，Status 阶段方向相反。

事件环由会话循环在每个派发周期轮询（本内核没有为控制器路由 MSI-X/INTx），传输事件按 `slot`/`DCI` 过滤后解析 8 字节引导键盘报告（修饰键 + 6 个 HID 用途码）或 3 字节鼠标报告；按下沿按 set 1 扫描码表折算，**并入 PS/2 使用的同一条 `input` 队列**，因此窗口焦点、终端历史与光标编辑对 USB 键盘完全透明。串口证据为 `VANTHEOR hw: xhci ...`、`VANTHEOR usb: device/interface/hid ready ...`、`VANTHEOR usb: key usage=.. scancode=..`。边界：单控制器、单槽、单 HID 接口；只支持引导协议（不解析报告描述符）；只轮询不接中断；无 hub、热插拔重枚举与等时/批量端点。

进程模型位于 `kernel/src/proc.rs`，进程表是堆上的 `Vec<Process>`：槽位在第一次需要时追加（`Table::reserve`），`PROC_LIMIT = 256` 只作为安全上限，启动时不预分配槽位。状态为 `Free/Ready/Running/Blocked/Exited`。`run <名>` → `spawn_from_volume` 从数据卷验签读回 `/apps/<名>` 的 ELF → `vantheor_linux_abi::parse` 校验 → 逐段逐页生成 `UserPage`（**不同权限段必须各自独占页**，同页混 R+X 与 R 会让后写映射覆盖前者并触发取指 NX）→ `memory::create_user_image_space` 建私有 CR3 与用户栈 → `trap::user_entry_frame` 建 176 字节 ring 3 帧入表。派发按**进程权重**选人：`Process::nice`（0–9，数值大者先跑；默认 0 即原来的轮转）从 `CURSOR` 起取最高权重的就绪进程，同权重仍按游标轮转；`spawn_with_nice` 让内核以指定权重入队，`SYS_SET_NICE`（17）让进程改自己的权重并返回旧值，`fork` 让子进程继承父进程权重。派发时把帧拷进 `STAGING`、`memory::activate_root` 切 CR3、`user::enter_frame` 执行 `iretq`；返回后恢复内核 root 并回收退出状态。系统调用 `int 0x40` 在进程激活时全部交给 `proc::on_syscall`：`SYS_EXIT` 记状态并回到会话、`SYS_YIELD` 存帧置就绪、`SYS_SLEEP` 写 `wake_at` 置阻塞、`SYS_WRITE` 校验用户范围后写 COM1、`SYS_SET_NICE` 改权重并打印 `VANTHEOR proc: nice pid=… old=… new=…`。定时器在 ring 3 触发时 `proc::preempt` 同样存帧让出，`caller_cs & 3 != 3` 的内核帧不换栈。

进程生命周期是完整的，不是“只能跑一次”的演示：

- `SYS_FORK`：`memory::clone_user_space` 共享父进程的用户窗口，而不是复制页内容。`paging::clone_user_root` 复制内核根的全部 L4 项，再为 L4 槽 1（`USER_BASE` 起的 2 MiB 用户窗口）逐级新建 PDPT/PD/PT；每个存在的叶子只把物理帧和权限位抄进子表，同时在父子两侧清掉 `WRITABLE` 并打上软件位 `COW`（bit 9），物理帧引用计数 +1，父进程侧 `invlpg`。因此 `fork` 只消耗 4 张页表帧，页面在第一次写入时才真正分开。trap 帧整份复制后把子帧 `rax` 置 0，父帧 `rax` 置子 pid。
- `SYS_WAIT`：先扫表找自己的 `Exited` 子进程；找到就 `free_slot`（拆地址空间 + 释放槽位）并把状态码写回调用者。没找到就把 `wait` 记为 `Wait::Child(pid)`（0 表示任意子进程）、存帧、置 `Blocked`。`Wait` 枚举区分 `Child`/`Sleep`/`Pipe`，`wake()` 只提升 `Wait::Sleep` 到期的进程。
- `SYS_EXEC`：`user::read_program_name` 从用户窗口取出文件名（限 `/apps` 命名用的字符集），`replace_image` 从数据卷验签重读 ELF、`build_space` 建新地址空间，把新 root/入口帧装进同一 pid 的槽位，旧 root 记进 `retired`。exec 返回 `user::resume_frame()`，等 `dispatch` 的 `iretq` 回到内核根后才真正拆旧地址空间。
- 回收：`memory::destroy_user_space` 沿用户窗口逐级遍历，把叶子数据页按引用计数 −1（归零才交还 `FrameAllocator`），PT/PD/PDPT 表帧与根表帧直接归还，返回处理帧数；串口打印 `reclaim pid=.. frames=.. free=.. reason=exit|wait|exec`。为避免拆掉正被 CR3 使用的根，回收请求先进 `PENDING` 队列，`dispatch` 在 `activate_root(kernel_root())` 之后统一执行。
- 僵尸与孤儿：父进程活着但没在 `wait` 时，退出的子进程保留 `Exited` 槽位等父进程来收；父进程先被回收时，`free_slot` 把其子进程的 `ppid` 清零，已经是 `Exited` 的孤儿立即释放，避免槽位泄漏。
- 管道：`PIPES` 是堆上 `Vec<Pipe>`（按需追加，上限 `PIPE_LIMIT = 64`），每个 `Pipe` 自带一条 4 KiB 环形缓冲与名字，`Fd { kind, pipe }` 描述符表扩到 8 槽（fd 0 预留 stdin、fd 1 控制台）。`SYS_PIPE=8` 返回 `read | write << 32`；`SYS_OPEN_PIPE=11` 按名字附加（`arg0` 名字指针、`arg1` 长度、`arg2` 0=读端 1=写端），首次出现即创建，返回单个 fd；`SYS_SELECT=12` 取 `arg0` 描述符位图与 `arg1` 超时 tick，返回就绪子集或 0（超时）。`SYS_WRITE`/`SYS_READ`/`SYS_CLOSE`（1/9/10）按 fd 分派。读到空、写不进时进程存帧、记 `Wait::Pipe{pipe, write}` 并进 `Blocked`；`fork` 复制的描述符会给端点计数 +1，`close`/`exit` 递减，最后一个写端关闭后读者拿到 0 字节 EOF，两端都归零时连名字一起释放。传输本身在 `dispatch` 里 `activate_root(进程根)` 之后完成（此时用户缓冲可寻址），结果写进保存的 trap 帧 `rax`；若状态又被改变则保持阻塞。`select` 阻塞时记 `Wait::Select { mask, wake_at }`，管道状态变化（`wake_pipe`）与定时器 tick（`wake`）都会重算 `select_mask`，就绪即写回保存帧并打印 `select resume ... ready=0x..`，超时则写回 0。串口证据 `pipe write/read/block/eof/close/open pid=.. pipe=.. bytes=..` 与 `select block/resume/timeout pid=.. mask=0x.. ready=0x..`。命名管道只在内存里，不落盘，也不跨启动存在。共享内存走系统调用 13/14/15/16：`shm_create(bytes)` 返回段 id、`shm_map(id)` 返回用户基址、`shm_unmap(base)` 解除整段、`shm_close(id)` 归还段的引用；段帧由内核持有，映射只增加引用计数，所以 fork 出来的子进程与父进程操作的是同一批物理页。
- 写时复制故障：`trap.rs` 的 `#PF` 路径先交给 `memory::copy_on_write_fault`。条件为 `PRESENT|WRITE`、地址落在用户窗口、叶子带 `COW` 位；`paging::copy_on_write` 分配新帧、整页复制、把叶子换成私有可写，并让出错指令重试。用户态写和内核替进程写用户缓冲（`CR0.WP`）都走这条路径。`VANTHEOR memory: cow page=.. shared=.. private=.. free=.. faults=.. pid=..` 是每次分裂的证据。

当前边界：进程表与内核线程表都按需从堆扩容（安全上限 `PROC_LIMIT=256` 进程、`THREAD_LIMIT=64` 线程，满额分别报 `process limit reached` / `kernel thread limit reached`；内核线程没有退出路径，槽位只增不回收）；无 SMP；共享内存只有 fork 的写时复制页与 `shm_create/map/unmap/close`（段上限 16 条 × 16 页，映射窗口 960 KiB，无文件后备、无权限位、无跨核可见性协议）；管道是堆上表（`PIPE_LIMIT=64` 条 × 4 KiB），命名管道与 `select` 只在内存命名空间里，描述符上限仍固定为 8；程序只从卷装载。

数据卷从“只存启动状态”扩展为真实工作树镜像：`fs::init` 首次启动把 4 个爻言样例与 7 个原生程序 `store_signed_file + commit` 到盘上（幂等：以 `image.find` 判重，不用小缓冲探测，避免 `BufferTooSmall` 被误判为不存在），之后每次启动按卷里的绝对路径回读，`/boot/state` 与超过 ramfs 单文件上限（4 KiB）的可执行文件只验签不回读。`VERSION=3` 的文件表存绝对路径（`/boot/state`、`/apps/worker`、`/home/note`），目录由路径前缀推导，`/apps` 的载荷在挂载与 `run`/`exec` 前都要通过 Ed25519 验签，并与后量子签名清单里的 `volume:<路径>=<sha256>` 摘要逐一比对（`pq anchors` 计数）；槽位从 8 扇区加宽到 32 扇区（单文件 16 KiB），表项从 64 B 扩到 256 B 以容纳路径与签名。

## 内存与地址空间

- 引导内存分配器已从最终 UEFI 内存图注册 1 MiB 到 4 GiB 范围内的常规页。启动页表维护内核的执行与写保护权限，以及启动栈和 IST 的缺页保护。运行时区、低地址保留范围、ACPI 数据和启动交接资源仍保留，后续按所有权逐项回收。[当前映射与保护](docs/boot-memory.md)
- 内核页帧分配与虚拟地址分配分开。先验证 4 KiB 页和基本堆，物理页接口保留对齐、阶数、区域及 NUMA 节点约束。逐步引入 2 MiB 与 1 GiB 映射，并在 COW 或权限变化时拆分大页。
- 每个用户任务拥有独立地址空间。页表实现用户/监督权限、NX、可写与可执行互斥、guard page，以及映射修改的 TLB 失效。文件映射和匿名映射使用统一内存对象接口。
- `Permissions` 枚举从结构上保证 W^X（`Code` 无 NX，其余一律带 NX），并用编译期常量断言锁定；启动期 `Tables::audit_wx` 遍历活动页表的全部叶子，统计 executable/writable/violations，`violations != 0` 即停机。当前为启动期快照审计，运行期持续强制待后续接入。
- COW 已落地：只读共享页 + 每帧引用计数（`memory::SHARE_COUNTS`），写故障中分配并复制，见上文进程模型一节。跨核支持仍需要与并发页表更新同步。回收机制关心固定页、DMA、脏页写回和内存压力时的优先级。
- 显式共享内存：`memory::create_shared_frames` 分配并清零段帧（每帧由段持有一份引用），`map_user_shared` 在 `USER_SHARED_BASE..USER_SHARED_END`（用户窗口第 1 MiB 起的 960 KiB）里找第一段全空的叶子连续映射，叶子上打软件位 `SHARED` 并保持可写；`fork` 的 `share_user_window` 遇到 `SHARED` 叶子不再降权为 COW，所以父子真正共享同一批帧，而栈与其它可写页照旧 COW。`unmap_user_shared` 从给定地址向上连续摘除 `SHARED` 叶子（一次解除一整段），`release_shared_frames` 归还段的引用，只有引用归零才把帧还给分配器。证据：`VANTHEOR shm: create/map/unmap/close pid=.. id=.. base=.. pages=.. released=..`。

## 调度与 IPC

初期调度为单核优先级抢占，线程状态包含可运行、运行、阻塞和退出。计时器驱动抢占，阻塞 IPC 和 I/O 等待交还 CPU。实时任务按明确权限和预算加入固定优先级队列。普通线程使用动态优先级和运行时间记账，后台任务按资源配额运行。**已落地的第一步是每核运行队列与线程窃取**：`crates/runqueue` 只保存队列策略（归属、运行中、可迁移、每核游标与计数），内核 `kernel/src/sched.rs` 保存每线程的 `saved_rsp`/`ticks`，两者由同一把 `IrqLock` 保护，因此一个线程不可能同时出现在两个核上；`dispatch` 先让被中断的线程重新可运行，再按轮转顺序挑本队列的下一个，`Decision::Keep` 表示维持原上下文、`Switch(index)` 表示让汇编恢复该线程的栈指针；本队列无人可跑且另一队列等待 ≥2 个线程时才窃取一个可迁移线程（优先最新创建的），启动线程与 IPC 线程 pinned 在 BSP。跨核唤醒走 IPI 向量 0x24，`spawn_on` 放置线程后立即唤醒目标核。边界：没有优先级、截止期、周期再平衡、NUMA 与缓存亲和，线程没有退出路径；线程迁移本身无代价（共享同一页表，不需要 TLB 刷新）。

IPC 使用有界端点。小消息复制到内核消息槽，大消息通过有明确权限和生命周期的共享内存对象传递。同步请求可在等待中的接收线程上直接交接，待基准明确收益后启用优先级捐赠和批量通知。等待允许超时和取消。消息排队满时使用背压，跨进程传输能力时限制权限扩张，清理失败路径中的资源。

已落地的最小切片（第 34 项）是能力令牌表 `crates/cap`（`vantheor-cap`，`#![no_std]`、无分配）。`Table` 有 16 个槽位，`grant(端点, 权限)` 返回 `Capability`（槽位 + 代次 + 端点 + 权限），`check(令牌, 需要权限)` 是唯一把令牌换成端点的入口；撤销只清 `used`，代次留到下一次 `grant` 递增，所以撤销前发出的令牌在槽位被复用后仍然无效（`Revoked`），从未发放过的槽位返回 `Unknown`，伪造代次与伪造槽位都走这两条拒绝路径；`derive` 要求源令牌带 `GRANT` 且新权限是源的子集（越权 `Escalation`、缺权 `Denied`），`revoke_endpoint` 一次清零一个端点的全部令牌。10 项宿主测试覆盖这些路径与表满回收。内核 `kernel/src/ipc.rs` 在独立通道上走完整链路：授予 → 派生读/写令牌 → 证明读令牌不能授权写 → 写令牌放行发送 16 字节 → 读令牌收下同一批字节 → 按端点撤销后旧令牌失效，串口 `VANTHEOR ipc: capability channel=1 message=16 grants=3 live=0 revoked=3 denied=5 verified=1`。边界：令牌是进程内的普通整数，不是内核不可伪造的引用；没有把令牌随消息跨进程传递的传输层、没有用户态 `SYS_CAP_*`、没有按用户/进程的授予策略与配额，表容量固定 16。

启动期服务由 `kernel/src/services.rs` + `crates/service` 收口。服务表是定长的（16 项、每服务最多 4 个依赖），注册时给出名字、启动优先级与是否自启动，依赖按**名字**记录，因此声明顺序不受限。`Manager::start_all` 先判掉「依赖名不存在」的服务，再每轮挑一个「依赖全部 `Running` 且优先级最高（同级取注册顺序）」的服务调用启动钩子：钩子返回 `Err` 记 `Failed`，并沿依赖链把仍在等待的服务标成 `Blocked`（不调用它们的钩子）；全部收敛后剩下仍为 `Registered` 的自启动服务判 `Failed reason="dependency cycle"`，因此循环依赖不会被任意挑一个先跑。当前注册的 6 个服务是 `memory(100)`、`ipc(90)`、`vfs(80)`、`sched(70)`、`gfx(60)`、`wm(50←gfx)`，钩子**重新读取子系统当前状态**（页帧与堆容量、IPC 通道、VFS 节点数、内核线程数、扫描表面尺寸、窗口表）而不是沿用启动流程里的假定，某个子系统只是半启动就会在这一步暴露；每个服务的最终状态以 `kind=boot subject=<服务名>` 写进审计账本，随 `VANTHEOR attest` 哈希链一起可离线校验，串口另有 `VANTHEOR services: registered= started= failed= blocked=` 计数行。边界：这是内核态启动期服务管理——没有用户态服务控制 API（手动 start/stop/restart）、守护式重启监督、每服务权限与资源配额、定时任务与事件总线，钩子是串行执行而非并行启动。

原生系统调用、能力句柄和消息布局见 [原生 ABI 草案](docs/native-abi.md)。Linux 与 Windows 请求经各自运行时转接到同一组底层原生对象和服务。

账户与认证策略由 `crates/account` + `kernel/src/account.rs` 承担。账户表是定长的（8 个账户、每账户最多 4 个组），密码从不以明文保存：`SHA-256(盐 ‖ 密码)` 之后再迭代 512 轮 `SHA-256(摘要 ‖ 盐)`，比对整段 32 B 摘要。策略函数 `check_password` 要求 8–64 字节、至少一个字母与一个数字、无空格与控制字符、不得等于账户名，并且在占槽之前执行，所以被策略拒绝的注册不会留下空槽。认证是状态机而不是布尔判断：`login` 返回 `Stage::Challenge` 时**不建会话**，只有 `verify(六位码)` 能把挑战换成会话；码由 `totp(密钥, step)` 产生，接受当前步与上一步并把已接受的步记在账户上，因此同一份码不能重放，挑战本身有 50 tick 有效期。连续 3 次密码错误锁定账户 100 tick，锁定期内正确密码同样被拒，`state(name, now)` 给出 `Active` 或 `Locked{until}`。授权只看**当前会话**账户的组：`authorize("audit")` 对未登录恒为假；`switch` 先丢弃旧会话再校验新凭据，失败即无人登录（fail-closed），`set_password` 要求先证明当前密码。内核在服务表之后、审计转储之前建立 `admin`（`admin`/`audit` 组，启用 MFA）与 `guest`（`users` 组）并走完错密码 → 挑战 → 码 → 组授权 → 注销 → 三次失败锁定 → 解锁 → 登录 → 带 MFA 的切换 → 改密，串口 `VANTHEOR account:` 行给出每一步，汇总行 `users=2 logins=4 denials=7 lockouts=1 policy=2 challenges=2 mfa=2 session=none` 的数字全部从账户表读回，三条 `kind=boot subject=account` 事件随 `VANTHEOR attest` 链进入自证账本。边界：账户只在内存里、每次启动重建，盐与 MFA 密钥来自内核熵池（`crates/entropy` 的 SHA-256 计数器模式 DRBG），没有控制台登录提示、按用户隔离的文件权限与进程属主、PAM/会话总线、密码过期与历史、硬件令牌与恢复码，TOTP 的步长取自 100 Hz 调度 tick 而非墙钟；上述策略由 `crates/account` 的宿主单测覆盖。

软件包管理由 `crates/package` + `kernel/src/package.rs` 承担。包目录与已装表都是定长的（12 项、每包最多 4 个直接依赖），版本是 `major.minor.patch` 三元组并按字段比较；同名多个版本可以同时存在于目录里，查询取最高版本，因此“仓库更新”就是再 `add` 一个更高版本。安装分两步：先沿依赖图做一次深度优先解析，把依赖排在被依赖者之前得到一份计划，只有整份计划都成立（依赖在目录里或已装且版本 ≥ `min`、没有环）才逐条提交，所以失败不会留下半个安装；`install` 返回本次新增的包数。签名校验是**钩子**：`set_verifier` 交出 `fn(&Manifest, &[u8; 64]) -> bool`，它校验的是 `encode` 出的规范字节（名字、版本、字节数、依赖表，`0xFF` 分隔变长字段），所以签名绑定的是目录里真正要装的清单而不是调用方手里的副本；未配置校验器或签名为全零一律 `Unsigned`，校验器返回假是 `BadSignature`。卸载拒绝仍被依赖的包（`InUse`）；升级只接受更高的目录版本，顺带安装新版本引入的依赖，并把被替换的清单留在槽位里供 `rollback` 恢复——若回滚会让某个已装包的最低版本要求落空则拒绝（`DependencyVersion`）。内核自检安装 `studio` 得到 `base → gfx → studio` 的顺序，逐条演示未签名、伪造签名、最低版本、依赖环与在用卸载五条拒绝路径，再通过一次目录刷新升级 `gfx` 并回滚，最后卸载 `studio` 留下两个依赖；串口 `VANTHEOR package:` 行给出每一步，汇总行 `installed=2 installs=3 upgrades=1 removals=1 rollbacks=1 denials=6` 的数字全部从仓库读回，三条 `kind=boot subject=package` 事件进入自证账本。边界：没有归档格式、下载器、增量补丁与落盘安装数据库，清单与载荷都编进镜像；没有应用商店 UI、网络源与镜像校验、按用户/组的安装权限、多版本共存与安装脚本；签名密钥由 TSC 搅拌派生而非 CSPRNG。上述策略由 `crates/package` 的 13 项宿主测试覆盖。

OTA 与恢复由 `crates/ota` + `kernel/src/ota.rs` 承担，并且**复用** A/B 启动槽状态机而不是另造一套。更新包 `Bundle` 由代次和最多 6 个「路径 + SHA-256 + 字节数」组成，`encode` 的规范字节是签名对象，验签同样是钩子（未配置校验器不信任任何包）。`Updater` 只保存三件事：已确认代次 floor、待试代次 pending、已用尝试次数 tries；`stage` 先验签再拒绝 `generation <= floor`（防回滚）与在途更新，`begin_boot` 每次启动给待试代次记一次尝试，超过 `MAX_ATTEMPTS=2` 就丢弃并返回 `RolledBack`，`confirm` 才把 floor 前移。跨启动状态是 20 字节日志（floor/pending/tries + SHA-256 前 8 字节校验），损坏即视为无日志。内核流程：加载日志 → 在独立更新器上跑失败路径（排入代次 3、三次启动不确认 → 回退 → 恢复例程重写最近可用载荷并逐个回读验证）→ 按日志分支：空闲时拒绝全零签名、伪造签名与「签名正确但更旧」的代次，用真实签名排入代次 2、写入两个载荷并回读比对摘要、`persist::stage_next` 把另一个启动槽排为下次目标、保存并回读日志；有待试代次时把盘上载荷与包内摘要逐一比对，全部一致才 `confirm`，否则回退并恢复。因此 floor 只在「第二次启动真的看到正确载荷」之后前移，未确认的槽仍由 `BootSlot::begin` 在尝试上限后回滚。证据是两次启动的 `boot-ota` 场景（`staged generation=2 slot=B` → `journal ... source=volume` → `boot generation=2 attempt=1 state=pending` → `confirmed generation=2 floor=2`）与 `VANTHEOR recovery: reason=attempt-limit generation=3 restored=1 files=2 verified=2`。边界：更新替换数据区里的载荷文件而不是引导介质上的内核/加载器镜像（内核仍无写引导介质路径），所以没有镜像级 A/B 系统更新；没有下载器、断点续传、灰度/回滚窗口配置与更新通道；差分补丁由 `crates/otadiff` 在内存里编码、应用并校验目标 SHA-256（第 36 项），但不随更新包传输、不落盘、不参与签名；恢复是内核内例程而非独立分区或独立内核；签名密钥由 TSC 搅拌派生而非 CSPRNG。

## 存储、兼容与图形

- VFS 提供挂载、文件对象、目录遍历、权限、内存映射和持久化屏障接口。Vantheor FS 作为独立用户态服务使用自有格式，提供带校验的事务恢复、目录索引、快照和安全 TRIM。参见 [Vantheor FS 设计](docs/vantheor-fs.md)。
- 当前内核内已有最小落地：`kernel/src/persist.rs` 在独立 SATA 数据盘上格式化/挂载 Vantheor FS，保存 A/B 槽位与启动计数。格式为 `VERSION=3`：两块 17 扇区元数据块互为 A/B，每个 256 B 表项保存「绝对路径（≤64 B）+ 长度 + CRC-32 + 载荷 LBA + 64 B Ed25519 签名」，所以 `/boot/state`、`/apps/*`、`/home/*` 是真实层级；目录没有独立表项，由路径前缀推导，`Image::parent` 负责取父路径。签名消息是「路径零填充到 64 B + 载荷 SHA-512 摘要」，把名字和内容绑在一起：把文件挪到别的路径或换掉内容都会验签失败。`kernel/build.rs` 用开发密钥签署全部装机载荷，生成 `volume_signatures.rs`（路径 → 签名表 + 公钥）供 `persist.rs` `include!`；`volume_write_signed` 在落盘前先验签，`volume_read_verified` 在回读时再验签，`/apps` 的挂载镜像与 `run`/`exec` 装载都走这条路，随后再过一道后量子摘要比对：逐文件槽位固定 256 B，装不下 1292 B 的 LMS 签名，所以槽位里保留 Ed25519，后量子保障由签名清单里的 `volume:<路径>=<sha256>` 提供，两者都通过才计入 `verified`。`/home` 是用户数据，只做 CRC 校验、不签名；`/apps` 的运行时写入被拒绝镜像，只有签名装机路径能进卷。限制为单数据盘、每盘 32 个文件、单文件 ≤16 KiB、路径 64 B、无硬链接/权限位/属主；任何失败都降级为内存态启动而不阻断引导，单个文件验签失败只拒绝该文件并计入 `rejected`。AHCI 命令头的 DW0 bit6 `W` 表示“主机→设备”，读命令必须清零：VMware 容忍写反，QEMU 会把主机缓冲的零写回盘上，表现为 `IDENTIFY` 全 0。
- 系统盘/数据盘分离与单向溢出：内核没有任何写引导介质的路径，所以应用与其数据在结构上不可能落到系统盘（`storage_test` 在会话前后对启动镜像做 SHA-256 比对，要求逐字节不变）。可写卷由 `kernel/src/storage.rs` 划成系统区（槽 0–3）与数据区（槽 4–31），`persist::volume_write*` 每次写入先问 `storage::place`：`/boot/*` 优先系统区，系统区满后自动借用数据区的一个空闲槽并在串口输出 `borrowed=`；`/apps/*` 与 `/home/*` 只在数据区分配，数据区满了也不会回落到系统区（返回 `data-region-full`）。单向规则只写在权限表 `storage::allowed` 里，每次启动用它自检并打印 `policy ... overflow=one-way reverse=refused`；启动报告另有 `VANTHEOR storage: layout`、`system`、`data`、`usage` 与 `ready` 五行给出槽位总数、已用字节、剩余槽位、借用字节，终端 `storage` 打印 `SYS n/4 DATA n/28 BORROW=`，`spill` 写一个 8 KiB 系统态文件以便观察溢出（前三次落系统区，第四次 `pool=data reason=system-region-full`）。旧卷若存在历史错位（应用文件落在系统区）只报告 `layout legacy misplaced=` 而不搬动数据。
- Linux 运行时按 ELF64 和 Linux x86_64 ABI 构建初始进程，Windows 运行时按 PE32+ 和用户态接口为应用构建环境。兼容人格与保留系统调用入口由内核隔离，语义密集部分在用户态代理完成。参见 [兼容子系统设计](docs/compatibility.md)。当前 L1 共翻译 30 余个 Linux 调用号：`write`/`writev` 落到串口输出（`writev` 校验 ≤8 个 iovec、累计 ≤256 字节），`open`/`close`/`read`/`lseek` 走 16 槽描述符表与 5 个虚拟 `/proc` 文件（`cpuinfo`、`self/status`、`self/maps`、`self/cmdline`、`meminfo`），`socketpair(AF_UNIX, SOCK_STREAM)` 用双向字节队列连接两端，`epoll_create1`/`epoll_ctl`/`epoll_wait` 返回 packed `struct epoll_event`（单实例、8 项、只报可读、TSC 限时），`brk` 从 `0x8000_0010_0000` 起逐页映射真实页（上限 512 KiB），`arch_prctl` 直接读写 `IA32_FS_BASE` 并在程序退出后清零，`set_tid_address` 的 `clear_child_tid` 由 `exit`/`exit_group` 真实清零，`getrandom` 从内核熵池取字节，`mmap` 在用户窗口补零页，`munmap` 走 `memory::unmap_user_range` 真清 PTE、`invlpg` 并归还帧，`rt_sigaction` 记录 `SIGUSR1` 处理函数、`kill` 置待决位并在 syscall 返回前把「处理函数 + rdi=信号号 + 指向可执行 trampoline 页的返回地址」写进返回帧，处理函数 `ret` 落到 trampoline 的 `mov eax,15; syscall; ud2`，`rt_sigreturn` 恢复被中断的 rip/rsp/rflags/rax；syscall 桩现在恢复 rdi/rsi/rdx/r10/r8/r9/rcx/r11/rax 全部寄存器。`readlink` 对 `/proc/self/exe` 返回 `/init`，`uname` 返回 Vantheor 身份；其余未知调用返回 `-ENOSYS`。静态 libc 的启动假设由 `linux.rs` 的 `build_stack` 满足：入口栈依次是 argc、argv、NULL、envp、NULL、auxv，auxv 写 12 对（`AT_PAGESZ`/`AT_PHDR`/`AT_PHENT`/`AT_PHNUM`/`AT_ENTRY`/`AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID`/`AT_SECURE`/`AT_RANDOM`/`AT_EXECFN`）加 `AT_NULL`；映像头页不在首个 `PT_LOAD` 里，所以 `AT_PHDR` 指向入口栈顶下方的程序头副本（用户态读回 `p_type == 1` 即为有效），`AT_RANDOM` 是 16 字节 TSC 播种 xorshift 且要求非零。证据为 `VANTHEOR linux: auxv entries=12 ...`、`startup signals=3 munmap_pages=1 exec_path=5`、`VANTHEOR linux: compat services proc_opens=2 proc_bytes=160 unix_bytes=58 epoll_events=1 signals delivered=1 returns=1 handler=0x8000000c00` 与 `compat verified syscalls=48 ...`。离线工具链没有 linux 目标，因此该 ABI 目前只由构建期嵌入的静态冒烟程序验证；外部 libc 程序仍未测试。
- Linux 用户线程（`crates/uthread` + `kernel/src/linux.rs`）：兼容程序仍只占**一个内核线程**，用户线程在 `syscall` 边界协作切换，因此不需要第二套调度器。`SyscallFrame` 除了系统调用 ABI 的 `rax`/参数/`rip`/`rflags`/`rsp`，还保存 `rbx`/`rbp`/`r12`–`r15`——切换是把「当前帧存进线程表、目标帧装进帧、写 `IA32_FS_BASE`、`sysret`」，被阻塞线程的 Rust 栈帧就此作废，内核栈不做线程栈使用；第一版漏掉那 6 个被调用者保存寄存器时，被唤醒的主线程带着 worker 的 `r14` 在 `cr2=0x0` 缺页，这一条是实测踩出来的。`crates/uthread` 是纯表逻辑（tid/状态/恢复帧/线程指针/待清 tid 字 + 轮转、`wait`/`wake`/`exit`/`exit_all`/`take_clear_tid`），`no_std`、无分配、10 项宿主测试。系统调用侧：`clone` 只接受 `CLONE_VM|CLONE_THREAD`（无 `CLONE_VM` 即 fork，本层没有第二个地址空间，返回 `EINVAL`），处理 `CLONE_SETTLS`（子线程线程指针；未设置则继承父线程）与 `CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID`；子线程回到 `syscall` 之后、`rax=0`、`rsp` 为父线程给的栈，其余寄存器是父线程的副本（线程库据此交接入口与参数）。`gettid`/`set_tid_address` 按线程作答，`sched_yield` 交处理器，`exit` 只退本线程（最后一个才结束进程），`exit_group` 清掉所有注册的 tid 字再结束。`futex` 的 `WAIT` 先重读字面值（不等即 `EAGAIN`，这是调用方循环的原因），相等才挂起并立刻切走；`WAKE` 只唤醒该地址上的等待者并返回个数。证据：`VANTHEOR linux: threads clones=4 exits=5 switches=10 tid_words=5 futex_waits=5 futex_wakes=5 futex_deadlocks=0 live=0 waiting=0 limit=16` 与用户态 `VANTHEOR linux: threads counter=4000 workers=4 futex=ok tls=ok tid=ok`。边界：线程不并行（单核协作，用户态忙等的线程独占处理器）、无 fork/`CLONE_VFORK`/`CLONE_NEW*`、`FUTEX_WAIT_BITSET`/`REQUEUE`/超时 → `ENOSYS`、无优先级与亲和、信号的线程组语义与 pthread 运行时未做、描述符表全进程共用；无其它可运行线程的 `FUTEX_WAIT` 返回 `EDEADLK` 并打印 `futex wait refused … runnable=0`（真实 Linux 会永久阻塞）。
- Linux 动态链接（`crates/linux-abi::parse_dynamic` + `kernel/src/linux.rs::run_dynamic`）：兼容层的第二个阶段加载一个 `ET_DYN` 可执行文件与一个真实共享对象（`kernel/userland/linux_dyn_main.rs` / `linux_dyn_lib.rs`，由 rustc + rust-lld 以 `-pie --no-dynamic-linker` 与 `-shared -soname libvn.so` 产出）。加载器解析 `PT_DYNAMIC` 标签（`DT_NEEDED`/`DT_SONAME`/`DT_STRTAB`/`DT_SYMTAB`/`DT_HASH`/`DT_RELA`/`DT_JMPREL`）与 `PT_TLS`，把每个模块的 `PT_LOAD` 段拷进各自 16 KiB 的内核缓冲区，**先重定位再建用户页**：`R_X86_64_RELATIVE` = 模块基址 + addend；`GLOB_DAT`/`JUMP_SLOT`/`R_X86_64_64` 先在模块自身 `.dynsym` 找定义、否则按符号名跨模块解析；`TPOFF64` 写成相对线程指针的有符号偏移。每次写入前检查 `r_offset + 8` 落在缓冲区内，越界即启动失败。`PT_TLS` 模板汇总成一个以线程指针结尾的静态块（x86-64 variant II，偏移为负）：`.tdata` 按 `p_filesz` 真拷、`.tbss` 保持清零，线程指针页写 `%fs:0`/`%fs:16` 自指针，`IA32_FS_BASE` 在进 ring 3 前设好、退出后清零。布局为可执行文件 `USER_BASE+0x10000`、共享对象 `+0x80000`、TLS 块页 `+0x1a000`、TCB 页 `+0x1b000`、栈顶 `+0x1e000`，合计 ≤12 页。证据：`VANTHEOR linux: dyn loaded entry=0x80000114b0 modules=2 pages=10 relocations=11 relative=1 glob_dat=7 jump_slot=1 absolute=0 tpoff=2 tls=24 tls_offset=-24` 与 `VANTHEOR linux: dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 syscalls=2 exit=0`；两个工件的 SHA-256 同时进发行签名清单（`dyn`/`dynlib`），启动时复算。边界：没有用户态 `ld.so`/`glibc`、只解析一个 `DT_NEEDED`、不执行 `DT_INIT`/`DT_INIT_ARRAY`/`DT_FINI_ARRAY`、不支持 `IRELATIVE`/`COPY`/`TLS_GD`（无 `__tls_get_addr`）、`PT_GNU_RELRO` 未强制（`.got` 与 `.data.rel.ro` 同页）、无符号版本与 `dlopen`/`dlsym`。
- Windows 兼容子系统（`kernel/src/windows.rs`）：`crates/win-abi` 解析 PE32+ 头、节表与导入目录，`kernel/build.rs` 用 rustc + rust-lld 构建 `/fixed /base:0x8000000000` 的内嵌 PE，导入描述符写在 `.nvaidata` 并由构建脚本扫描名字字符串回填 ILT/IAT；加载器把每个导入的 IAT 槽指向 `0x80010000 + id*8` 的 8 字节 stub（`mov eax,id; int 0x41; ret`），第五个及以后参数从 `[rsp+0x28]` 读取。v2 的 shim `VANTHEORC.dll` 导出 16 个入口：`WriteFile`/`GetTickCount`/`GetVersion`/`ExitProcess`、`LoadLibraryA`/`GetProcAddress`（返回可调用 stub）、内存注册表 `RegOpenKeyExA`/`RegSetValueExA`/`RegQueryValueExA`/`RegCloseKey`（8 槽、REG_SZ/REG_DWORD）、窗口与 GDI `CreateWindowExA`/`ShowWindow`/`BeginPaint`/`TextOutA`/`EndPaint`/`DestroyWindow`（128×48 离屏 BGR 面与内核 5×7 字体）。**v3 扩到 23 个入口**：新增 `RegisterClassExA`（`WNDCLASSEXA.lpfnWndProc` 偏移 8、`lpszClassName` 偏移 64，过程地址必须落在镜像可执行节 `TEXT_START..TEXT_END` 内）、`PostMessageA`/`PeekMessageA`/`GetMessageA`/`TranslateMessage`/`DispatchMessageA`/`DefWindowProcA`；窗口对象持有句柄、类名、标题、几何、可见性与窗口过程，每个窗口有自己的客户端像素面（上限 256×144，超出即失败），`WM_CREATE`/`WM_SHOWWINDOW`/`WM_SIZE`/`WM_PAINT`/`WM_DESTROY` 由 16 槽 FIFO 队列排队并按真实 48 字节 `MSG` 布局回写用户缓冲。`DispatchMessageA` 是真实调用：内核把当前门控帧拷进 `DISPATCH_FRAME`、在程序自己的栈上压返回地址（32 字节 shadow space、16 字节对齐）、构造回调帧 `iretq` 进 `lpfnWndProc`，过程 `ret` 落到注入的可执行页返回桩 `int 0x3f; ret`，`arch::trap` 的 `WIN32_CALLBACK_VECTOR`（0x3f，0x42 已被 ACPI SCI 占用）把 RAX 作为 `LRESULT` 写回挂起帧并恢复它。边界：`GetMessageA` 不阻塞（无输入源接到窗口，队列空即返回 0）、`TranslateMessage` 恒返回 0、无 `SendMessageA`/菜单/控件/对话框；注册表不落卷、无子键枚举/权限；窗口不进桌面合成器；无 NT 原生接口、SEH 与 DLL 重定位。
- 启动完整性与审计：`kernel/build.rs` 计算内嵌载荷 SHA-256 与 10 个装机载荷的 SHA-256，写进 `name=hex` 清单，然后用**混合签名**签这份清单：Ed25519（`tools/keys/dev_ed25519.seed`）与 LMS（RFC 8554，`tools/keys/dev_root_lms.seed` 派生的构建纪元密钥）必须同时通过。签发者 LMS 公钥放在**两级证书链**里：根证书（`serial=1`，`name=vantheor-root`，自签）→ 发行者证书（`serial=2`，`name=vantheor-release`，绑定 Ed25519 公钥 + 发行者 LMS 公钥），两张证书均由根密钥的后量子签名保护。`kernel/src/release.rs` 在兼容程序运行前按「证书链 → 混合签名 → 摘要」的顺序校验，任何一步失败都不继续；`volume:<路径>=<sha256>` 行让 `fs::init` 在挂载时把每个 `/apps` 载荷的摘要与清单比对（`VANTHEOR volume: pq anchors=...`），所以卷内容的信任判定同样由后量子签名收口。`kernel/src/audit.rs` 以 64 槽定长环形缓冲记录启动/内存/完整性/签名/持久化/稳定性/故障事件；环形写满后覆盖最旧槽位并累计 `overwrites`，内存上界固定。停驻前 `dump()` 按插入顺序打印每条保留事件（`VANTHEOR audit: event seq=... kind=... subject=... object=... status=... tick=...`），把每条规范记录 `seq|kind|subject|object|status|tick\n` 折进从 32 字节全零开始的滚动 SHA-256 链，输出 `VANTHEOR attest: records=... head=<64 hex>`，最后打印摘要行 `VANTHEOR audit: events=... failures=... slots=64`。`tools/vantheor.py` 的离线验证器按同一规范重算链并要求链头逐字节一致，篡改、缺行或乱序都会导致校验失败；它同时检查证书序列号、签发者 key id、以及载荷摘要数不少于 9。两把种子密钥都是仓库内 dev-only 密钥。审计账本另有卷上快照：`reboot` 与 `shutdown` 两个退出路径在动电源之前自动调用 `persist::audit_persist`，`audit save` 只是手动入口。`audit::snapshot` 把保留事件写成同样的规范记录，`persist` 用 `kernel/build.rs` 注入的 `AUDIT_SIGNER_SEED`（即发行签名者的开发种子）经 `fs::sign_payload` 按路径签名，再走 `volume_write_signed` 落盘 `/boot/audit.log`（写前自验）；落盘前先把上一份快照读回并验签，验证通过才重新签名写进 `/boot/audit.1.log`，验签失败的快照不会被重签。下次启动在卷挂载后由 `audit_restore` 走 `fs::read_signed_file`（CRC + Ed25519）取回字节，再由 `audit::verify_records` 校验 `seq|kind|subject|object|status|tick` 形状，成功打印 `VANTHEOR audit: restore records=64 digest=<64 hex> signature=ok status=ok`，滚动副本另有 `restore previous` 行；缺失为 `absent`，签名/摘要/形状不符为 `corrupt` 且记失败事件。恢复只做校验与计数，不回放进内存环；由于签名私钥随镜像进入内核，这条链证明「卷上账本与该内核写出的一致、未被第三方改过」，不证明内核自身可信——生产需要把该种子移出镜像。滚动只有一代，系统区 4 槽由 `state` + `audit.log` + `audit.1.log` 占据；电源键触发的 S5 在 SCI 上下文里直接关机，不落盘。
- 稳定性契约：panic、致命异常与启动期致命错误统一为“打印 → 记录 `fault` 审计 → 输出审计摘要 → 停驻”。AHCI 数据路径失败后按 `PxSSTS.DET` 判定：设备仍在则复位端口并重试一次，设备消失则返回 `AHCI device detached` 交上层降级；能力探测命令不计入 I/O 恢复统计。启动期执行 300 tick 浸泡，持续运行双线程与 100 Hz 定时器，并比对浸泡前后的堆空闲量、页帧空闲数、抢占计数与审计覆盖次数，输出 `VANTHEOR stability: soak ticks=...`。
- Vantheor Graphics 从 GOP 帧缓冲、软件合成与原生窗口协议迭代至多屏、色彩管理和 GPU 加速。输入服务向合成器传递按权限路由的设备事件。参见 [图形与桌面设计](docs/graphics-desktop.md)。主题、动画与高分屏已有可验证的最小切片：`gfx::Palette` 把配色收敛成 26 个语义角色（壁纸顶/底、面板、Dock、窗口底/边框、标题、文字/次文字/强调绿、侧栏、阴影、终端/面板/编辑器底与编辑器语法色），`DARK` 保留原常量取值，`LIGHT` 逐角色另选而不是通道取反，配色与 WCAG 对比度函数在独立 crate `crates/theme`（`vantheor-theme`，`no_std`、只依赖 `core`）里，5 项宿主测试确保正文/次文字/状态绿 ≥4.5:1、编辑器语法色 ≥4.5:1、行号 ≥2.0:1，且 26 个角色在两套方案中互不相同，`palette()` 读取一个 `AtomicBool`，`toggle_theme()` 翻转并返回新方案，`theme_name()` 供终端与串口报告 `LIGHT`/`DARK`；所有绘制点都经 `palette()` 取色，所以切换只换像素、不动几何，下一次重绘即生效；入口有两个：终端命令 `theme`（原生 `主题`、`:ti`）与 Settings 窗口的 `T` 键（面板最后一行显示 `THEME DARK`/`THEME LIGHT`）。另有 `gfx::Theme{dark,light}` 成对翻转 surface/text，`raised(level) = mix(surface, accent, level, 16)` 逐级提亮；`scale_for(width, height)` 在宽 ≥2560、高 ≥1600 或像素数 ≥5,000,000 时给出 2×；`Motion{from,to,millis}` 用 smoothstep 采样。启动自检 `aesthetics_selftest()` 在暗/亮两个主题下各画 16×16 瓦片、从 MMIO 读回算 FNV 校验和，再校验 HiDPI 前缀宽度翻倍与动画从 0 到 100（200 ms）在 0/100/200 ms 的三次采样为 0/50/100，最后 `render()` 还原桌面场景，串口输出 `VANTHEOR gfx: theme dark=.. light=.. scale=1 hidpi=2 motion=0/50/100 ok=1`；`boot-shell` 则在真实会话里连按两次 `theme`，串口写出 `reply="THEME LIGHT" ... theme=LIGHT` 与 `reply="THEME DARK" ... theme=DARK`，两次之间 `frames` 递增证明发生了重绘；设置窗口那条路径由 `boot-release` 的 `VANTHEOR apps: theme switch light=1 dark=1 repaint=1` 证明：第一次按 `T` 后 Dock 像素改变、第二次按 `T` 后像素回到原值。边界：QEMU 下为 1×，切换是下一帧直接换色（没有过渡动画与曲线库），亮色取值由对比度测试守住、但没有色盲模拟与逐像素无障碍审核，整数缩放下的全量排版尚未接管。
- 浏览器帧消费者：`crates/compositor` 在 `vantheor_ipc` 通道上按 `kind/index/count/len` 头重组 `VHR1`/`VHC1`/`VHE1` 分片帧，校验 FNV-1a 后在固定窗口槽位把 BGRA 像素以非预乘 source-over 混合进调用方扫描表面，越界裁剪且不分配。`kernel/src/compose.rs` 已在内核启动路径上驱动它：创建真实 IPC 通道、发送 8×8 浏览器窗口瓦片分片帧、用 `Compositor` 合成并逐像素回读校验，串口输出 `VANTHEOR compose:`。该瓦片由 `kernel/src/user.rs` 的第二个 ring 3 演示程序在用户栈上绘制，经新增的 `SYS_PRESENT_FRAME` 系统调用（校验用户指针范围与 256 字节长度）拷入内核帧缓冲，合成前与 `tile_pixel` 模型逐字节比对。边界：ring 3 程序只是演示帧生产者，完整浏览器引擎仍未作为 OS 用户态进程运行。
- 浏览器引擎：`crates/browser`（`#![no_std]`、零分配）把 HTML 子集解析成块节点（`h1/h2/p/li/hr`、`br`、行内 `a`、`title`），文本与每字节的链接标记、强调位共用固定缓冲区（强调位记录 `<b>/<strong>`、`<i>/<em>`、`<code>` 的嵌套深度换算出的粗/斜/代码三比特，不配对的关闭标签饱和到 0），实体与字符引用在入缓冲前解码、连续空白折叠成一个空格；`layout()` 按调用方给的栏宽做单列排版，字号/缩进/上下间距由块类型决定，换行是贪心的「退回最后一个空格」，超长词在栏内硬断，行段按链接或强调边界切开（`Run.emphasis`）并记录矩形，`link_at()` 因此能在不重新排版的情况下命中；合成器的 `Canvas::text_emphasis` 把粗体画成向右 1 px 双点印、斜体画成下半行 1 px 剪切，行内代码额外填 `panel` 底色与上下边线，CJK 点阵不参与这两种模拟。图片由同 crate 的 `image` 模块解码：`Bitmap` 是固定容量（≤96×96）的 `0x00RRGGBB` 位图，`decode` 支持二进制 PPM（`P6`、`maxval=255`、`#` 注释）与 `VRL1` 行程编码（`u16` 宽高 + `(count,r,g,b)`），把结果写进调用方已有的位图并在失败时清空，因此内核可以解进静态而不用在 16 KiB 栈上放大对象；头与光栅之间只吃一个分隔字节，避免把首像素的低值字节当空白。`Document::parse_with_images` 用调用方给的 `Asset{source, data}` 表把 `<img src>` 解析成块级节点（记录资产序号与固有宽高），未知或畸形 `src` 直接跳过；`layout()` 为图片给出至多 4 个矩形，超栏宽时按比例缩小、最近邻采样、不放大。`kernel/src/browser.rs` 持有四张内置页面（`about:home`/`about:security`/`about:memory`/`about:style`）与页面状态，`kernel/build.rs` 生成两张位图字节并 `include!` 进内核，启动自检把它们解码到 `IrqLock<[Bitmap; 2]>` 并打印格式/尺寸/像素数/编码长度/校验和；`gfx::draw_browser` 只在图片完整落在页面区内时用 `Canvas::bitmap` 绘制，半滚动的位图整块跳过而不是溢出窗口。`browser::click` 由指针按下与 `browse click` 共用，命中链接即导航，`back`/`forward` 走固定 12 项历史栈（新导航丢弃前向栈），指针移动更新悬停链接；`gfx::draw_browser` 从同一份视图取行段绘制，地址栏左侧是当前地址、右侧是文档 `<title>`，滚动条按版面高度与滚动值计算，并且只画完整落在页面区内的行段。窗口标题栏跟随文档 `<title>`：`wm::Window.title` 是定长 `Title`（48 字节 + 长度，`const fn` 构造），`wm::set_title` 由命令路径（`report_browser`）、指针按下与 `browse click` 共同调用，每次改标题写一行 `VANTHEOR wm: title kind=browser text="…" bytes=…`。**CSS 子集**只读块级标签（`h1/h2/p/li/hr`）的 `style` 属性：`Document::declare` 解析 `color`（`#rgb` 与 `#rrggbb`）、`text-align`、`margin`、`padding` 与 `<hr>` 的 `height`（线宽），颜色 intern 进至多 8 槽的调色板并把槽号塞进每字符样式字节的高 5 位，所以逐字符内存不变；`Node` 记录 `align/margin/padding/color`，`Run` 记录 `emphasis`（三比特）与 `color`（槽号）。`layout()` 把 margin 计入块前后间距、padding 同时收紧左右边界与上下间距（各自封顶 24 px），`text-align` 在每行发射前按行宽算左边界，`<hr>` 不再产生文本 run 而是进入 `Layout::rules`（矩形 + 色槽，线宽封顶 12 px）；`gfx::draw_browser` 按调色板填规则矩形（缺省 `panel_border`），行色优先级是链接强调色 > 声明颜色 > 块类型默认色。边界：CSS 只有 `style` 属性里的 `color`/`text-align`/`margin`/`padding`/`height`（无选择器、层叠、样式表文件、继承链、分边写法、百分比与命名颜色），无脚本/表格，表单只有块级 `<input name action>`（见下一条），网络加载只覆盖 `http://`（见「浏览器 HTTP 客户端」），历史只在内存里、书签与设置见下一条，图片只支持内置 `P6`/`VRL1`、无 alpha/平滑/放大、必须整块进页区，标题按 48 字节截断；指针按下与按键都经过真实 PS/2 包（`button pressed=…` 行可断言），只有左键。
- 浏览器表单、书签与设置持久化：`<input name="q" action="about:search">` 在 `crates/browser` 里是 `Block::Input`，字段名写进节点文本、提交目标 intern 到独立表，`Layout::input/input_at` 给出 22 px 高的矩形与命中测试。`kernel/src/browser.rs` 的焦点只有三种（页面/地址栏/第 n 个字段），地址栏与每个字段各有 96 字节 `Field`，所以敲键不重排文档；`submit` 把地址栏交给 `open_url`，把字段拼成 `action?name=value`（值百分号编码），`about:search?q=` 与 `about:bookmarks` 由 1600 字节静态缓冲生成并做 HTML 转义。历史栈是 `HistoryEntry{address,kind,index}`，后退/前进能重放内建页、抓取页、搜索页与书签页；链接点击也走 `open_url`，因此页面里的 `http://` 链接会抓取。书签每行一个 URL 存在数据卷 `/home/bookmarks`，`bookmark add/list/remove` 三条命令，启动时读回并打印 `bookmarks loaded=N`。外观设置 `kernel/src/settings.rs` 把 `theme=light|dark` 与 `accent=N` 写到 `/home/settings`，启动时应用；终端 `theme`/`accent` 与 Settings 窗口的 `T`/Enter 都会回调保存，启动自检与 `main` 的外观探针会恢复加载值并在自检期间跳过写入。边界：没有 `<form>` 元素、method 选择（固定 GET）、密码/复选/下拉/多行与客户端校验；地址栏 Ctrl+L 清空重输，无选择/粘贴/前进后退按钮；书签最多 8 条、只有 URL；设置只有主题与强调色两个键，整文件重写。
- 桌面交互：原生应用（Terminal/Files/Monitor/Settings/Installer/Editor/Browser）共享同一 `input` 事件队列，`apps::handle_event` 按焦点窗口分发指针、按键与 Dock 点击；`Tab`（扫描码 0x0f）为全局快捷键，经 `wm::cycle_focus()` 按窗口 id 升序循环聚焦，使无指针场景也能切换窗口。`Event::Key` 显式携带 `shift`/`ctrl` 两个修饰位（PS/2 在 `on_keyboard_irq` 里跟踪 Shift/Ctrl 按下沿，USB HID 直接取报告里的修饰字节），因此编辑器的 `Ctrl+R/K/S/Z/Y` 不会退化成普通字母。串口 Shell 与原生终端共用一套命令分发，且先经过 `crates/shellcmd` 解析：POSIX（`ls -l`/`cat`/`man`）、CMD（`dir /w`/`type`/`ver`/`cls`/`tasklist`/`start`）、PowerShell（`Get-ChildItem`/`Get-Content`/`Get-Process`/`Write-Output`，大小写不敏感）、macOS（`open`/`sw_vers`）与原生（`列`/`读`/`存`/`装`/`诊`/`时`/`名` 及其 `:` 拼音形式）五种拼写都落到同一条规范命令，开关只做白名单翻译，未支持开关返回 `FLAG NOT IMPLEMENTED`；每次替换都向串口输出 `VANTHEOR cli: <dialect> <typed>-><canonical>` 以便审计。命令集包含 `help`/`pwd`/`ls`（含 `-l`）/`cat`/`echo`/`free`/`uptime`/`ps`/`audit`/`uname`/`clear`/`save`/`run`/`install`/`edit`/`yaoyan`/`theme`/`browse`/`rescan`，其中 `free`/`uptime`/`ps`/`audit` 直接读取内存、调度与审计计数器，`theme` 翻转合成器配色并回复 `THEME LIGHT`/`THEME DARK`；`edit <路径>` 不直接开窗，而是把路径写进 `Terminal::edit_request`，等命令返回、状态锁释放后由 `State::fulfil_edit_request` 打开编辑器（终端命令执行时已经持有应用状态锁，直接开窗会自锁）；行编辑支持左右移动、删除与历史召回，补全尚未实现；终端单行上限 64 字节、屏幕 10 行。窗口吸附：`wm::drag_to` 每次移动把指针所在的 8 px 边缘带记进 `Drag::snap`（离开边缘即清空，所以穿过边缘再拖回来仍是普通移动），`wm::end_drag` 按 `work_area()` 把窗口铺成左半、右半或整块工作区并打印 `VANTHEOR wm: snap window=… kind=… x=… y=… width=… height=…`；吸附前的浮动矩形存进 `restore[]` 且窗口被标记为最大化，因此绿灯一次即可复原，缩放带也不会误抓吸附后的窗口。
- 爻言编辑器：`crates/editor` 的 `Buffer` 以「每行一个 `String` + 码点光标」保存文档，任何修改前把整篇文档压入 16 级快照环（文档只有几 KB，快照比逆操作日志更容易审计），`spans()` 按词法规则把一行切成最多 16 段颜色分类，关键字与数字的判定直接调用 `vantheor_yaoyan::is_keyword`/`parse_number`，因此着色与编译器共用同一份词表。`apps::EditorApp` 把缓冲区接到 VFS（`fs::write_persistent` + 立即回读比对）、`yaoyan::check_source`（只编译，返回带行列的 `CompileError`）与 `yaoyan::run_source`（编译并运行，输出写进结果栏）；诊断把 `CompileError` 的行列转成 `editor::Diagnostic`，光标跳到该行、左边栏画红条、状态栏显示行号。渲染走 `apps::editor_with` 的借用视图，边框、行号、当前行高亮与块光标由 `gfx::draw_editor` 直接画在 GOP 帧缓冲上；文本绘制按字符分派：ASCII 用 `gfx/font.rs` 的 5×7 点阵，其余字符用 `gfx/cjk.rs`（由 `tools/gen_cjk.py` 从仓库内文本生成的 14×14 单色点阵，当前 408 字），表外字符画空心框，启动自检扫描随附样例的 263 个非 ASCII 字符并在缺失时拒绝继续启动。

- 爻言自创语言：`crates/yaoyan` 提供 `lexer`/`parser`/`compiler`/`bytecode`/`vm`/`abi`/`format`/`numeral`，编译得到字节数组（1 字节操作码 + 小端操作数），由栈式 VM 解释执行；`abi` 定义 `SYS_OUT`/`SYS_TICKS`/`SYS_EXIT`/`SYS_READ`/`SYS_ARG`。语言表面是**白话中文**（第三版“话本式”）：句子用 `。` 收尾、`：` 起块、`至此` 收块，`定 名字 为 …` 定义、`改 名字 为 …` 改值、`言`/`答 以` 说话与回答、`倘若/否则`、`但凡 条件 尚 立 ， 便 反复 如此` 循环、`立 名字 之 事 ， 需 甲 、 乙 ， 如此 办 ： … 办 毕 。` 立一件事、`试 ： … 倘若 失 以 因 ： … 至此 。` 接住运行期错误、`外传` 交出定义（值、做法与 `外传 物` 的物）、`取 「路径」 之 书 为 别名` 取书、`以 参数 问 做法` 发问（无参数写 `问 做法`）、`别名 之 名字` 取书里的东西；文字在 `「」`，注释在 `（…）`，整数是中文数字；无花括号、分号、圆括号、等号与拉丁字母。内建 32 个做法：`转文 此刻 退出 新建 添入 取出 改存 连串 长度 字节 截段 取字 认数 是数 读文 取参` 与缓冲五件 `新建缓冲 追加字节 取字节项 存字节 缓冲转文`，再加 `错误 是错 错因` 与机器层八件 `读内存 写内存 读端口 写端口 开中断 关中断 装中断表 停机`；另有成词的位运算 `位与 位或 位异或 左移 右移 位非`，优先级从低到高为 `或 且 位或 位异或 位与 等于 比较 移位 加减 乘除取余 一元`，移位量取低六位、右移保留符号位，操作码 `BAND`/`BOR`/`BXOR`/`SHL`/`SHR`/`BNOT`（0x2f–0x34）与 `BUFFER_TEXT`（0x35）。记录在模块最外层用 `物 点 有 横 、 纵 。` 声明，`造 点 ， 横 三 ， 纵 四` 按声明顺序构造（编译期校验字段名与顺序），`甲 之 横` 取字段、`改 甲 之 横 为 五 。` 存字段，值类型为共享的 `Value::Record`（`Rc<RecordValue>`），操作码 `RECORD_NEW`/`FIELD_GET`/`FIELD_SET`（0x36–0x38）以字段名常量为操作数、支持跨做法原地修改。错误是值而非异常：`错误` 把文本包成错误值，`是错`/`错因` 检查与取因（`ERROR_NEW`/`ERROR_IS`/`ERROR_TEXT`，0x39–0x3b），条件把错误视为不成立；运行期错误可用 `试`/`失` 接住（`SET_HANDLER`/`POP_HANDLER`，0x3c/0x3d）：VM 单步失败时回退操作数栈与调用栈帧到 `试` 起点，把原因作为错误值写进 `因` 所在局部槽并从 `失` 段继续，栈帧外的处理器在 `返` 时清理；没有处理器时仍直接中止，`答`/`退出`/`止` 与步数上限、调用深度上限不经 `失`。值含 `未定`，`且/或/非` 按三值（Kleene）规则传播，条件仅接受明确为 `是` 的值：机器层仍是二进制（x86-64 无三值硬件，UTF-8 一个汉字 3 字节、单字节操作码、64 位整数），三值属于语言层。`format` 定义 `.爻码` 容器（魔数 UTF-8 `爻言码` 9 字节、版本 2、函数表/常量表/全局槽数/入口/代码）与全中文反汇编。机器层八件由 `Host` 的同名方法实现（`peek`/`poke`/`port_in`/`port_out`/`set_interrupts`/`load_idt`/`halt`，操作码 `MEM_READ`/`MEM_WRITE`/`PORT_IN`/`PORT_OUT`/`INT_ON`/`INT_OFF`/`LOAD_IDT`/`MACHINE_HALT`，0x3e–0x45），`Host` 的默认实现返回中文错误，宿主没有机器层时不会假装成功。同一份 `Program` 字节码还能交给 `machine.rs` 直接生成 x86-64 机器码：只用易失寄存器与 `rbp`，局部槽在 `[rbp-8*(slot+1)]`，调用按 SysV 约定传参并在返回后回收参数、保留返回值，全局量基址内联后由 `Image::bind_globals` 回填；覆盖整数运算、比较、位运算、分支、循环、做法调用（含递归）、模块全局量与机器层内建，文本/清单/物/错误值/`未定` 则降级为值运行时调用（见下一节）。`elf.rs` 把机器码写成 ELF64 映像（`BASE=0x02000000`，入口桩 `E8 rel32` + `FA F4 EB FD`，代码段 R+X 与全局段 R+W 两个 PT_LOAD），与本机引导器的装载约定一致。独立工具链 `crates/yaoc`（`yaoc`）的命令为 `生成`/`运行`/`检查`/`反汇编`/`原生`/`自举`/`版本`，其中 `原生` 输出 `.爻像` 机器码映像；`lang/selfhost/compiler.爻文` 是用爻言自身实现的编译器（词法、递归下降语法、字节码生成、容器编码），`yaoc 自举` 以“宿主编译 → 自编译 → 逐字节固定点 → 示例输出比对”验证自举。内核 `kernel/src/yaoyan.rs` 实现 ramfs `Loader`（编译期解析 `取 … 之 书`）、`Host`（`out`/`ticks`/`read` 与机器层：`read_volatile`/`write_volatile`、`in`/`out`、`sti`/`cli`、`lidt`、`hlt`）与 `Session`（终端内行编辑器 + REPL，中文命令 `：列出/：运行/：样例/：保存/：载入/：清空/：退出/：帮助`，因扫描码键盘只有字母键，另设数字命令 `：1`…`：8`）；`fs::init` 提供 `/apps/数学库.爻文`、`/apps/演示.爻文`、`/apps/记录.爻文`、`/apps/读入.爻文`。语言范围限定为整数、文本、清单、字节缓冲、物、错误值、做法、分支、循环、位运算与编译期模块链接：无浮点、闭包、异常、动态模块加载、GC 与标准库；未 `外传` 的物只在本模块可构造，`外传 物` 之后别的书用 `造 别名 之 物名` 构造（字段仍在编译期校验、运行期按名查找）；每程序 2,000,000 步上限、调用深度 128。启动自检运行模块 demo、容器往返、`读文`/`取参` 程序与真实终端 REPL，输出 `VANTHEOR yaoyan:` 行；`python tools/vantheor.py test` 另有 `boot-yaoyan-native` 场景，把 `lang/examples/原生.爻文` 编译成机器码 ELF，由本机引导器加载后直接执行，串口送出 `YY-NATIVE` 与循环累加结果并用调试退出端口结束虚拟机——CPU 执行的是爻言程序生成的指令，不是虚拟机。

## 设备、权限与性能

驱动框架（内核态部分）在 `kernel/src/drivers/mod.rs`：`pci::enumerate` 的结果与 USB 描述符先变成统一
`Device` 表，驱动以 `Spec` 注册（名字、版本、优先级、`Matcher`、`Caps`）。`Matcher` 支持精确
`(vendor, device)` 表与类/子类/编程接口三元组；`Caps` 声明需要的 MMIO BAR（含最小长度）、I/O BAR、
中断与总线主控。注册表按优先级为每台设备选出唯一驱动，不同驱动争同一设备记一次 conflict 并打印
胜者/败者优先级；探测前用 `pci` 的真实 BAR 解码与中断引脚校验声明，越权即 `Denied` 并尝试下一候选
（记一次 rollback），探测失败则 `Failed` 并把设备隔离。状态机为 `Registered → Matched → Probing →
Active`，探测耗时用 TSC 差值（驱动探测早于 100 Hz 定时器，调度 tick 在此阶段恒为 0）。驱动名单同时
写进发布清单（`driver:<名字>=<版本>`），由既有的 Ed25519 + LMS 混合签名保护；注册表建立时重走证书链与
双签验证，**未列入清单的驱动即使被链接进内核也无法 Active**（`nvme-unsigned` 是常驻反例）。当前接入
注册表的是 7 个已验证驱动（`ahci`/`nvme`/`e1000`/`xhci`/`virtio-gpu`/`ac97`/`hda`）与 USB HID（`usb-hid`），
另有 `smbus` 两版（能力被拒 → 回滚 → 桩探测失败）与 `pci-ata-legacy`（冲突用例）。边界：这是内核态
框架，不是完整的整机驱动矩阵；没有用户态驱动主机、驱动沙箱、驱动热更新/在线更新、崩溃转储分析、
兼容性数据库与厂商 SDK，也没有清单中 Wi-Fi/蓝牙/打印/摄像头/指纹/电池等类别的实现。

设备服务使用总线、设备、资源三层发现模型。当前已在 VMware 验证 ACPI RSDP/XSDT/FADT 表发现、PCI 机制 #1 枚举、AHCI 端口上的 `IDENTIFY DEVICE`、4 KiB 对齐 DMA 读写、`SET FEATURES` 写缓存使能、`FLUSH CACHE`、失败后的端口复位重试与拔出检测，端口中断（控制器配置空间的 `line/pin` 经 I/O APIC 路由到向量 47；固件把中断线留成 `0`/`0xff` 时改用该功能的 MSI 能力——`hw/pci.rs` 遍历能力链、按设备自己的 32/64 位布局写入消息地址与数据并逐项回读校验，再置 PCI 命令寄存器位 10 关闭 INTx，这是 VMware EFI 下的实际路径，QEMU 仍走 INTx 的 ISA 覆盖分支；`GHC.IE` 是全局门、`PxIE` 只放行 DHRS/PCS/PRCS，端口初始化后需重新武装；中断处理只读状态并清因，拓扑由 `rescan` 按 `PxSSTS.DET` 比较在位位图并重识别新设备；QEMU 的 IDE 总线无法制造真实拔插事件，见 [TESTING.md](TESTING.md)），以及基于第二块 SATA 盘的 Vantheor FS 持久化与 A/B 槽位状态；USB 侧已接入 xHCI 控制器与 HID 引导协议键盘/鼠标（轮询事件环，见上文）。QEMU 侧另外验证了四类 PCI 设备驱动与一条安装路径：Intel 82540EM 网卡（BAR0 MMIO、CTRL 复位、RX/TX 描述符环、ARP、DHCP DORA、ICMP echo、带伪首部校验和的 UDP、PCI INTx 经 I/O APIC 路由到向量 45 的接收中断，以及**两个独立 TCP 端点**（监听端 + 主动端，各自有状态机：监听端 SYN/ACK、双方窗口、定时重传与 FIN 关闭；主动端从临时端口发起、SYN 定时重试、请求/应答往返后主动 FIN，两个端点可同时在握手中或已建立，互不抢占段）、**ARP 邻接缓存**（8 条，`arp_resolve` 先查表，命中不再发请求，未命中才上线并在应答时写入，带 `hits`/`misses` 计数，不从数据帧学习且无老化）、**IPv4 分片重组**（2 个槽 × 1400 字节，按源地址/标识/协议匹配，按偏移落盘，最后一片到达后重建首部、总长与校验和再交给上层；DF 分片丢弃））、virtio-gpu（现代 virtio-pci 能力遍历、控制 virtqueue、`GET_DISPLAY_INFO`/`RESOURCE_CREATE_2D`/`ATTACH_BACKING`/`TRANSFER_TO_HOST_2D`/`SET_SCANOUT`/`RESOURCE_FLUSH`，MSI-X entry 0 → 向量 46 的完成中断，扫描输出经 monitor 截图逐像素复核；virgl 按 offer 协商后查询 capset、创建/销毁 3D 上下文、创建 3D 渲染目标资源，并提交一次最小 `SUBMIT_3D` 命令流（宿主以 `0x1205` 拒绝，Mesa 级状态对象仍未实现，渲染未实现））、AC'97 编解码器（mixer 与 bus-master 双 I/O BAR、PCM-out 播放、48 kHz/16 kHz 速率切换由 TSC 比值实测、PCM-in 录音通路编程并启动但本机无采集源）、Intel HDA 控制器（BAR0 寄存器窗、`GCTL` 复位、CORB/RIRB 命令与响应环按 256 项回绕、`RINTCNT` 计数门、verb 轮询；沿功能组 subnode 表按 widget 类型选出转换器与插孔，下发格式/流标签/插孔控制/EAPD 后把两项 BDL 挂到首个输出流描述符并轮询 `BCIS` 完成位，播放结果由宿主 WAV 复核；采集侧按 widget 类型找 ADC 与可采集插孔、以标签 2 编程输入流描述符并轮询排空，缓冲区非零字节统计后只写 `host_input=silence|samples`，无真实麦克风样本；无流中断与音量控件）以及 ACPI SCI→S5 关机（FADT `SCI_INT` 经 I/O APIC 路由到向量 66，`PM1_STS` 清除与 `_S5` 取自 DSDT）、FADT `RESET_REG`/`RESET_VALUE` 复位（终端 `reboot` 实测二次启动）与 FADT `RESET_REG`/`RESET_VALUE` 复位（终端 `reboot` 实测二次启动）与 S3 睡眠/唤醒续跑（`_S3` 取自 DSDT；睡眠前 `hw/resume.rs` 在 0x8000 写入实模式 trampoline 并把它设为 FACS `firmware_waking_vector`，唤醒后恢复 CR0/CR3/CR4 与 PAE/LME/NXE、切回内核页表与独立续跑栈，再重建 GDT/TSS/IDT、APIC 定时器、IOAPIC 路由与键盘扫描，会话继续应答命令；不保存设备与内存快照），另有带 `\VANTHEOR\SETUP` 标记的独立安装介质（boot 协议 `flags` → 内核自动安装）；这些驱动分别打印独立证据行，由 `net`/`gpu`/`audio`/`power` 场景断言（见 [TESTING.md](TESTING.md)）。网络侧仍是 IPv4-only、单网卡、无拥塞控制与窗口缩放、无 TIME_WAIT、无 ARP 老化与数据帧学习、无分片发送与重叠/乱序分片处理、无 MSI/MSI-X；套接字层见上文的阻塞 API（无 `select`/`poll`/UDP/IPv6 套接字）。NVMe 已接入（见下段），Wi-Fi/蓝牙尚未接入。后续借助 ACPI 与 PCIe 枚举真实设备，并按驱动能力与 IOMMU 条件逐步接入 SATA、Wi-Fi、蓝牙、GPU 加速、摄像头与电池/热管理。DMA 授权必须有地址范围、方向和解绑时的清理语义。

NVMe 由 `kernel/src/hw/nvme.rs` 承担：class 0x01/0x08 选中后映射 BAR0（寄存器窗 + 0x1000 起的门铃窗）、置内存空间与总线主控，`CC.EN=0` 等 `CSTS.RDY=0` 再以 `CSS=NVM`/`MPS=4 KiB`/`IOSQES=6`/`IOCQES=4` 使能；admin 与 I/O 队列对各自占用一页 4 KiB 对齐静态内存，提交项 64 B、完成项 16 B，门铃按 `0x1000 + (2*qid + {0 提交, 1 完成})*4` 写入；完成项按 DW3 的相位标签轮询（低半 CID、位 16 相位、31:17 状态）。命令侧有 IDENTIFY（控制器 / 活动命名空间列表 / 每命名空间 `NSZE`+`FLBAS`+`LBAF`）、`SET FEATURES` 队列数与两组 `CREATE` 队列命令；数据侧有 READ/WRITE/FLUSH，PRP1 指向模块自有 4 KiB DMA 页，超一页按整逻辑块切分，逻辑块 512 B 直读、更大逻辑块整块读后切窗并读改写。`hw/mod.rs` 探测后把控制器存进 `IrqLock<Option<Controller>>`；`persist.rs` 把 AHCI 与 NVMe 统一到 `Device` 枚举实现 `BlockDevice`，**挂载优先 NVMe 命名空间、否则退回 AHCI**，格式化/状态行带 `source=nvme|ahci`。边界：单 I/O 队列对、单命令在飞、轮询（无 MSI/MSI-X）、无命名空间管理与元数据、无 SGL、无实机验证。

安装路径由 `kernel/src/install.rs` 承担：它把全部装机载荷经签名写入卷、逐文件回读验签、把「路径 + 载荷 SHA-256」按固定顺序折叠成一份清单摘要，并写入 `/boot/installed`；这份记录同样受签名保护——构建期签下「文件数 + 载荷总字节 + 载荷摘要」的固定文本，安装器只在自算记录与签过记录逐字节一致时落盘，同时写入 `/boot/installed.sig`（`Ed25519 || LMS`，1356 B）；后续启动先重走证书链验证该签名，再重新计算摘要与记录比对，因此一张盘是否是完整安装可以不依赖安装它的那次启动、也不依赖单一 Ed25519 来判定。安装介质与被安装系统共用同一 UEFI 镜像（没有独立的安装 ISO），系统文件本身仍从启动介质加载，这是当前阶段如实声明的边界。

应用能力由可验证身份、包政策和用户授权共同派生。兼容程序默认隔离文件、网络、窗口注入和设备访问。威胁与阶段性安全属性见 [SECURITY.md](SECURITY.md)。

性能测量使用单调时钟和逐阶段时间戳。记录固件至首个内核日志、首个用户服务和桌面可交互的耗时，进一步量化 IPC 往返、调度延迟、合成帧时间、存储吞吐和内存占用。测试报告须注明配置、负载、样本量和分位数。桌面目标为 60 FPS，16.67 ms 帧预算，需在有输入和多窗口更新的负载下实测。

## 仓库边界

| 路径 | 职责 |
| --- | --- |
| `bootloader/` | UEFI 入口、文件访问、ELF 装载、固件交接 |
| `kernel/` | 自主内核入口、链接布局和逐步接管硬件的架构代码（`session.rs` 常驻会话、`proc.rs` 进程表、`apps.rs` 六个原生应用与爻言编辑器宿主、`gfx/cjk.rs` 由 `tools/gen_cjk.py` 生成的 CJK 点阵表、`drivers/mod.rs` 驱动注册表与签名白名单、`hw/ioapic.rs` 中断路由、`hw/ahci.rs` 块设备、`hw/xhci.rs` USB 主机控制器与 HID 输入、`hw/e1000.rs` 网卡与 IPv4 栈、`hw/virtio_gpu.rs` virtio-gpu 控制队列、`hw/ac97.rs` 音频与 `hw/hda.rs` HDA 控制器/编解码器与 PCM 输出/采集流、`hw/power.rs` ACPI 电源与关机、`hw/resume.rs` S3 唤醒向量与实模式 trampoline、`persist.rs` 卷与 A/B 槽位、`install.rs` 装机与安装摘要） |
| `kernel/userland/` | 由 `kernel/build.rs` 用 Rust 直接编译进数据卷的原生用户程序（`native_worker.rs`、`native_echo.rs`、`native_fork.rs`、`native_exec.rs`、`native_pipe.rs`）、`samples/` 下的 4 个爻言样例源文件与专用链接脚本 |
| `crates/hw-abi/` | ACPI RSDP/XSDT/FADT/MADT 与 ATA `IDENTIFY` 解码（含 MADT 的 I/O APIC 与 GSI 覆盖） |
| `crates/vfs/` | 分配式 ramfs 工作树：目录、文件、路径与容量上限，无宿主依赖 |
| `crates/vantheorfs/` | Vantheor FS 磁盘格式：双元数据块、绝对路径文件表、CRC-32、每文件 Ed25519 签名与验签、A/B 启动槽位状态机、单文件 16 KiB 槽位、按槽位区间分配（供系统区/数据区分层） |
| `crates/ipc/` | 有界消息通道与固定长度消息槽 |
| `crates/shellcmd/` | 终端的多方言命令解析：把 POSIX / CMD / PowerShell / macOS / 原生拼写映射成规范命令与规范开关，表驱动、`no_std`、可宿主单测 |
| `crates/runqueue/` | 每核运行队列策略：线程→核归属、运行中标记、可迁移（pinned）标记、静态优先级与同级轮转游标、同级时间片（`quantum`/`used`，默认 0 即每次派发轮转）、按优先级选受害者/窃取线程（等待 ≥2 才偷）、线程退休与槽位复用、每核 dispatch/迁移计数，`no_std`、无分配、21 项宿主测试；机器状态（`saved_rsp`/`ticks`）留在内核 |
| `crates/service/` | 内核态启动服务表：按名字记录依赖、优先级裁决、失败联动 `Blocked`、循环判 `Failed`，`no_std`、无分配，9 项宿主测试 |
| `crates/account/` | 账户与认证策略：定长账户表、加盐迭代 SHA-256 密码摘要、密码策略、失败计数与锁定、组授权、MFA 挑战/校验与重放防护，`no_std`、无分配，14 项宿主测试 |
| `crates/package/` | 软件包管理：定长目录与已装表、语义版本比较、依赖拓扑解析（缺依赖/最低版本/环全部拒绝）、先规划后提交的安装、在用卸载拒绝、升级保留上一版与回滚、规范编码 + 外部校验钩子的签名清单，`no_std`、无分配，13 项宿主测试 |
| `crates/ota/` | OTA 与回退：签名更新包（规范编码 + 校验钩子）、防回滚 floor、在途更新拒绝、尝试上限回退、20 字节日志的编码/恢复与损坏拒绝，`no_std`、无分配，11 项宿主测试 |
| `crates/otadiff/` | OTA 差分补丁：7 字节定宽 `COPY`/`INSERT` 指令流 + 字面量块、贪心块匹配编码、应用时的越界/操作码/截断/长度检查与目标 SHA-256 校验，`no_std`、无分配，11 项宿主测试 |
| `crates/dns/` | DNS 报文编解码：RFC 1035 查询构造（名称校验）、应答解析（压缩名跳过、CNAME/AAAA 过滤、rcode/截断位、越界拒绝），`no_std`、无分配，9 项宿主测试 |
| `crates/http/` | HTTP/1.x 客户端切片：URL 拆分（默认 80/`/`，拒绝非 `http://`、userinfo、IPv6 字面量、非法端口）、点分十进制校验、`GET`/`Host`/`Connection: close` 请求构造、状态行与头解析（头名大小写不敏感、`Content-Length`、chunked 拒绝）、正文长度界定，`no_std`、零分配，15 项宿主测试 |
| `crates/cap/` | 能力令牌表：16 槽、槽位 + 代次令牌、`GRANT` 子集派生、按端点撤销与拒绝计数，`no_std`、无分配，10 项宿主测试 |
| `crates/linux-abi/`、`crates/win-abi/` | ELF64 与 PE32+ 头部/段/导入解析，供兼容层装载使用 |
| `crates/uthread/` | Linux 用户线程表：tid 分配、运行/阻塞/退出状态、每线程恢复帧（含 `rbx`/`rbp`/`r12`–`r15`）与线程指针、`futex` 等待队列（按地址唤醒并返回个数）、轮转选下一可运行线程、退出/`exit_group` 与 tid 字一次性交出，`no_std`、无分配、10 项宿主测试；真正切栈与 `sysret` 由内核做 |
| `crates/ed25519/` | 纯 Rust Ed25519 验签，供发行清单信任链使用 |
| `crates/pqsign/` | 纯 Rust 后量子签名（RFC 8554 LMS/LM-OTS）与定长证书：`no_std` 验签路径 + 可选 `signer` 特性的构树签名，RFC 8554 附录 F 测试用例 1 固定为宿主测试 |
| `crates/boot-protocol/` | 加载器与内核共享的启动 ABI |
| `crates/memory/` | 无宿主依赖的物理页帧分配器及单元测试 |
| `crates/serial/` | 轮询 16550 串口 |
| `crates/integrity/` | SHA-256、hex、版本比较与 A/B 回滚状态机（构建期与内核共用） |
| `crates/browser/` | HTML 子集解析（行内强调位、`<pre>` 空白保留、等宽列 `<table>`、`<img>` 资产解析、`style` 属性、内联 `<style>` 与 `<link rel=stylesheet>` 资产的选择器子集）、PPM/`VRL1` 位图解码、单列块排版（对齐/margin/padding/规则线/表格单元格）与链接命中测试（`#![no_std]`、零分配，45 项宿主测试）；`kernel/src/browser.rs` 持有六张内置页面、两张内置位图、一个样式资产、一次抓取的 `http://` 页面（地址用自带字节的 `Address`）与滚动状态，`gfx::draw_browser` 负责绘制（第七个原生窗口） |
| `crates/compositor/` | 浏览器分片帧的软件合成器：重组 IPC 帧，并以统一图层树（原生窗口 + 浏览器帧，按 z 序）合成到 BGRA 扫描表面（`#![no_std]`，15 项宿主测试通过；已由 `kernel/src/compose.rs` 启动自检驱动） |
| `crates/yaoyan/` | 自创白话中文「爻言」语言的词法、语法、中文数字、字节码编译器、字节码容器与栈式 VM，以及机器码后端（`machine.rs`）与 ELF 映像（`elf.rs`），`#![no_std]` + alloc，含宿主单元测试 |
| `crates/editor/` | 爻言编辑器内核：多行缓冲（按码点定位光标）、插入/删除/换行自动缩进、16 级快照撤销与重做、着色分类（关键字/数字/文本/备注/标点/名字，词表直接取自 `crates/yaoyan`）、带行列的诊断，`#![no_std]` + alloc，13 项宿主测试 |
| `crates/yaoc/` | `yaoc` 命令行编译器：生成/运行/检查/反汇编/原生/自举/版本（宿主 std） |
| `lang/selfhost/` | 用爻言自身写的编译器（词法/语法/字节码/容器），`yaoc 自举` 验证固定点 |
| `lang/examples/` | 爻言示例源码（`.爻文`） |
| `tools/` | 宿主机构建、磁盘镜像和 QEMU 启动工具；`gen_cjk.ps1` 由随附文本生成 `kernel/src/gfx/cjk.rs` 点阵表 |
| `tests/` | 集成测试与可复用启动验证 |
| `docs/` | 模块接口、提案和验证约定 |
| `services/`、`drivers/` | 计划中的用户态系统服务与设备驱动 |
| `compat/` | 计划中的 Linux 与 Windows 用户态兼容运行时 |
| `graphics/`、`desktop/` | 计划中的图形系统与原生桌面 |
| `apps/`、`sdk/` | 计划中的系统应用与应用开发接口 |
| `release/` | 发行说明；实际版本化产物写入 `build/release/<version>/` |

采用 `python tools/vantheor.py build` 统一构建，`python tools/vantheor.py vmware-test` 进行当前实测。首轮 QEMU 启动基线独立保存。环境配置、产物位置和复现步骤见 [README.md](README.md) 与 [TESTING.md](TESTING.md)。
