# VANTHEOR OS 关键架构决策记录（ADR）

- 格式：Context / Decision / Consequences / Status
- Status：`已接受`、`提议`、`待定`（需在里程碑前拍板）、`已废弃`
- 编号规则：ADR-001 起，不复用编号

---

## ADR-001 内核形态：分层单体，逐步外移用户态驱动

**Context**：当前是一个单体内核（37,600 行），所有驱动同特权级；任务书要求稳定、安全、可维护，但没有要求微内核。

**Decision**：保留**分层单体内核**作为主形态；驱动先加运行期故障边界（看门狗 + 设备级隔离），再在 M8 后择机把高风险驱动（GPU、USB、网络）外移到用户态驱动宿主（IPC + DMA 授权 + IOMMU）。

**Consequences**
- 正：不重写现有稳定模块；改动可增量、可回归。
- 负：用户态驱动需要 IPC 性能与 IOMMU（QEMU 有 vIOMMU，实机需 VT-d/AMD-Vi）。
- 约束：任何新驱动必须提供 `probe/detach` 对称生命周期，为将来外移留接口。

**Status**：已接受。

---

## ADR-002 语言与运行时：内核 Rust no_std，爻言定位用户态

**Context**：任务书要求保留并发展爻言，同时明确「不要为纯自研仓促替换已稳定的 Rust 内核模块」。

**Decision**：内核与启动器保持 Rust `no_std`；爻言定位为**用户态应用语言**，通过稳定的 `RuntimeAbi`（35 槽，版本化）调用系统服务；不把爻言引入内核关键路径（调度、内存、中断）。

**Consequences**
- 正：内核稳定性不受语言实验影响；爻言可独立演进。
- 负：需要 ABI 版本管理与向后兼容测试。
- 约束：任何 `RuntimeAbi` 变更必须递增版本并提供旧脚本运行证据。

**Status**：已接受。

---

## ADR-003 用户地址空间：从固定 2 MiB 改为按需多级映射

**Context**：`USER_WINDOW_BYTES = 2 << 20`、`MAX_IMAGE = 16 KiB`、`MAX_PAGES = 64`。这直接限制应用、兼容层、浏览器与 `mmap`。

**Decision**：保留 4 级页表与 `USER_BASE`，把用户窗口扩到 ≥1 GiB，按需建页；镜像/栈/`mmap` 按需增长；共享窗口单独分区并扩到 ≥64 MiB。

**Consequences**
- 正：解除所有上层容量瓶颈。
- 负：页表构建、`munmap`、COW、shm、兼容层全部需要回归；帧统计口径变化。
- 约束：必须有 1 GiB 映射与 100k 页随机写读的自动化用例。

**Status**：已接受（T-04）。

---

## ADR-004 用户指针访问：统一 `copy_from_user/copy_to_user`

**Context**：现有校验只做区间检查，未映射地址会把内核拖进 #PF。

**Decision**：所有 syscall 缓冲区必须走 `copy_from_user/copy_to_user`；实现逐页校验（`PRESENT|USER`），SMAP 下用 `stac/clac`；失败返回 `EFAULT`。

**Consequences**
- 正：消除一类内核 DoS 与潜在越权读。
- 负：每次拷贝有页表遍历开销 → 保留「整段已映射」快速路径。
- 约束：新增 syscall 若直接解引用用户指针，代码评审必须拒绝。

**Status**：已接受（T-05）。

---

## ADR-005 启用 SMEP/SMAP

**Context**：CR4 未置位，内核可执行/读写用户页。

**Decision**：CPUID 检测后置位 SMEP/SMAP；#PF 处理区分「内核访问用户页」并打标；不支持的 CPU 打印 `smep=unsupported` 并继续（但 release 构建要求支持）。

**Consequences**
- 正：显著提高利用门槛。
- 负：暴露所有隐式内核访问用户内存的旧代码，需要一次性修复。
- 约束：`boot-smep` 负向场景必须存在。

**Status**：已接受（T-06）。

---

## ADR-006 权限模型：进程凭证 + capability，而非纯 ACL

**Context**：当前权限只存在于登录会话层，内核无 uid/gid。

**Decision**：引入 `Credential{uid,gid,groups,capabilities}`；文件权限用 POSIX 风格 `mode/uid/gid`；特权操作按 capability 检查（`CAP_SYS_NICE/BOOT/NET_BIND/ADMIN`）；不引入完整 SELinux 式 MAC。

**Consequences**
- 正：与任务书「多用户安全边界」直接对齐，改动可控。
- 负：所有进程创建路径、所有文件访问路径都要检查；需要默认最小权限。
- 约束：默认进程 uid=nobody；内核线程持有全部 cap。

**Status**：已接受（T-09/T-10/T-11）。

---

## ADR-007 文件系统：保留自研 Vantheor FS，升级为 inode + 日志

**Context**：现有格式是 32 槽扁平表，16 KiB/64 B 路径，无法承载应用与恢复分区。替换为 ext4/FAT 会失去「每文件签名 + 路径绑定」的自主特性。

**Decision**：保留自研格式，升级到 v4：inode + 目录项 + 位图 + 写前日志（或元数据 CoW），保留双超级块、CRC 与「路径 + payload 摘要」签名；提供 v3→v4 迁移与回滚；宿主可运行 `fsck`。

**Consequences**
- 正：自主可控、签名语义延续。
- 负：工作量集中在 `crates/vantheorfs`，且安装/OTA/审计同时受影响。
- 约束：断电注入 100 次必须全部可恢复。

**Status**：已接受（T-13/T-14）。

---

## ADR-008 存储加密：v4 引入每文件 AEAD（延后到 M3 后半）

**Context**：当前无静态加密，离线读盘可得全部内容。

**Decision**：v4 格式预留加密字段；M3 后半实现每文件 AEAD（ChaCha20-Poly1305），密钥由账户密钥 + 文件盐派生；无会话时只可读系统区。

**Consequences**
- 正：满足「用户数据完整性/机密性」。
- 负：密钥管理与恢复（忘记密码=数据不可读）需要产品决策。
- 约束：加密为可选特性开关，默认开启于发行构建。

**Status**：提议（需产品确认密钥恢复策略）。

---

## ADR-009 网络：先分层，再做多路复用；不上完整 BSD 栈

**Context**：协议与驱动混在 3,754 行单文件；无监听队列/`poll`/UDP 套接字。

**Decision**：拆 `net/` 分层并把纯协议逻辑放入可宿主测试的 crate；实现监听队列、`poll`、UDP 与 Reno 拥塞控制；**不**移植完整 BSD 栈（lwIP/smoltcp 也不直接引入），保持自研可控。

**Consequences**
- 正：可测试、可演进；避免许可证与集成风险。
- 负：功能补齐速度慢于复用现成栈。
- 约束：`e1000.rs` 必须 ≤1,200 行；协议单测 ≥30 项。

**Status**：已接受（T-16..T-21）。

---

## ADR-010 图形：GPU 3D 设「决策点」，不无限投入

**Context**：`SUBMIT_3D` 被宿主 `0x1205` 拒绝，需要 Mesa 级状态对象；完整 virgl 前端是数月级工程。

**Decision**：M5 设**明确决策点**：
- 方案 A：实现最小状态对象（rasterizer/framebuffer/shader）跑通一个三角形，证明路径可用；
- 方案 B：放弃 3D，专注 2D 加速（`TRANSFER`/`FLUSH` 全屏 blit）+ CPU 合成优化。
两个方案都必须达到「8 窗口 60 fps」。若 A 在限定迭代内无法跑通三角形，转 B 并记录 ADR 修订。

**Consequences**
- 正：避免在不可控方向无限投入。
- 负：B 方案下「GPU 加速」只到 2D。
- 约束：不得在文档中把「提交被拒」描述为「支持 3D」。

**Status**：待定（M5 前拍板）。

---

## ADR-011 发行签名：保留 Ed25519 + LMS，但必须失败关闭

**Context**：生产密钥缺失时会回退开发种子；LMS 状态不持久化；根每次构建重建。

**Decision**：
1. `release` 构建在生产密钥缺失时**必须失败**（显式 `--dev` 才允许开发密钥）；
2. 根密钥固定、长期使用，签发型密钥；LMS 状态文件记录已用叶并防回滚；
3. 离线双半签名（Ed25519 + LMS）由 `tools/keys/` 完成，内核只验签；
4. 审计密钥移出镜像（TPM 或外部服务）。

**Consequences**
- 正：满足任务书硬性要求；吊销与轮换可审计。
- 负：构建流程更重；开发者需要显式开关。
- 约束：`keys=development` 的镜像不得被 `release` 流程接受。

**Status**：已接受（T-28/T-29/T-30）。

---

## ADR-012 可信启动：Secure Boot 与 TPM 二选一先落地

**Context**：OVMF 只带微软 db；本机无 `swtpm`；两者都未实现。

**Decision**：优先 **Secure Boot 自定义密钥库**（可用 OVMF 的 `ModeSetup`/`virt-fw-vars` 注入 PK/KEK/db，可自动化），TPM 作为第二优先级（需要 `swtpm` 或实机 TPM 2.0）。两者都落地前，发行文档必须写明「信任根自证」的限制。

**Consequences**
- 正：可在 CI 中自动化验证。
- 负：自定义密钥库与用户实机兼容性（用户需导入证书）需要文档。
- 约束：未签名 loader 必须被固件拒绝（有测试）。

**Status**：已接受（T-31）。

---

## ADR-013 兼容层：独立进程 + syscall 白名单（目标态）

**Context**：Linux/Win32 兼容层运行在内核上下文，直接调用内核子系统。

**Decision**：目标态是兼容层作为独立进程（独立 CR3、受限 syscall 白名单、capability 最小集）；过渡期先在现有路径上补齐 `EFAULT`/`ENOSYS` 与负向测试。先支持静态 musl 二进制，再做动态链接。

**Consequences**
- 正：第三方二进制崩溃不会拖垮内核。
- 负：需要 IPC 与性能评估（syscall 转发开销）。
- 约束：外部 musl 程序运行成功是 M6 的硬门槛。

**Status**：已接受（方向），实现待 M6。

---

## ADR-014 测试与证据：场景 + 断言 + 宿主旁证三件套

**Context**：现有 37 场景纪律很好，但存在「只有启动自检」「截图未逐像素」「无负向用例」等薄弱点。

**Decision**：
1. 每个能力声明必须对应 `tools/vantheor.py` 中的场景 + 明确断言；
2. 涉及像素/波形/抓包的能力必须有宿主侧旁证（`[A]`）；
3. 安全相关能力必须有负向用例（拒绝路径）；
4. 新增 CI 门禁（T-03）机器校验 1–2 条。

**Consequences**
- 正：防止「测试通过 = 功能完整」的误判。
- 负：新增功能的前置成本变高。
- 约束：任何 PR 删除断言即视为回归。

**Status**：已接受（T-01/T-03）。

---

## ADR-015 多架构：ARM64 先行，RISC-V 次之

**Context**：只有 x86_64；`crates/hal` 有接口但无第二实现。

**Decision**：先把 `arch/` 收敛为可替换边界（T-36），再在 QEMU `virt` 上做 ARM64（GICv3 + PL011 + PSCI），RISC-V 64 随后；每架构独立 CI 矩阵；不以「能编译」作为支持标准。

**Consequences**
- 正：架构无关代码比例可度量（目标 ≥70%）。
- 负：是独立大工程，不能与 M2–M5 争抢同一批文件。
- 约束：`kernel/src/arch/x86_64` 之外不得出现 `asm!`。

**Status**：已接受（M9）。

---

## ADR-016 验证基线：接受 TCG，但结论必须标注环境

**Context**：所有 QEMU 场景都是 `accel=tcg`（无 KVM），256 MiB 内存，q35 + OVMF。

**Decision**：继续以 TCG 作为 CI 基线（可移植、无嵌套虚拟化依赖），但在性能类结论（吞吐、帧率、超时）中必须标注「TCG 环境」，并在 M8 实机上复测后才可写入能力表。

**Consequences**
- 正：CI 稳定；避免把 TCG 数字当实机性能。
- 负：性能回归发现更晚。
- 约束：`VANTHEOR_HARDWARE_MATRIX.md` 的每条性能数据必须标环境。

**Status**：已接受。

---

## ADR-017 崩溃可观测性：最小崩溃转储 + 看门狗

**Context**：panic 只打印并停驻，无转储、无看门狗。

**Decision**：panic/异常路径写最小转储（向量、错误码、CR2、RIP/RSP、最近 16 帧栈回溯、当前 pid）到数据卷 `/boot/crash.log`；启 NMI/APIC 定时看门狗检测长时间无 tick。

**Consequences**
- 正：稳定性问题可离线分析。
- 负：转储路径本身必须无锁/无分配，需谨慎实现。
- 约束：转储写入失败不得递归 panic（用保留槽位）。

**Status**：提议（M0 后可选做）。

---

## ADR-018 Win32 回调：内核构造用户帧调用窗口过程，`int 0x3f` 返回

**Context**：Win32 的 `DispatchMessageA` 必须在 ring 3 调用程序注册的 `WNDCLASSEXA.lpfnWndProc` 并把它的 `LRESULT` 返回给调用者；内核不能直接 `call` 用户函数指针，也不该用「脚本化跳过窗口过程」来冒充消息分发。

**Decision**：内核把当前 `int 0x41` 门控帧复制到模块私有的 `DISPATCH_FRAME` 挂起，在程序自己的栈上预留返回地址与 32 字节 shadow space（保持 16 字节对齐），用 `user_callback_frame` 构造 ring 3 帧并 `iretq` 进窗口过程；过程返回时落到注入 stub 页的 `int 0x3f; ret`，`handle_callback` 取 RAX 作为 `LRESULT` 写回挂起帧并恢复它，于是原来的 `DispatchMessageA` 带着真实返回值返回。向量取 `0x3f`（`0x42` 已是 ACPI SCI）。只保留一份挂起帧，嵌套 `DispatchMessageA` 被拒绝而不是覆盖状态；窗口过程地址在 `RegisterClassExA` 时校验必须落在镜像可执行节 `TEXT_START..TEXT_END` 内。

**Consequences**
- 正：消息循环、窗口过程与返回值都是真实执行路径；`messages windows=2 posted=12 dispatched=12 paints=2 defproc=4` 里的 `dispatched` 就是 `iretq` 次数。
- 负：每个兼容程序只有一个挂起帧，因此不支持 `SendMessageA` 的递归调用与嵌套分发；窗口过程故障等同兼容程序致命异常。
- 约束：`GetMessageA` 仍不阻塞（没有输入源接到窗口），阻塞语义随输入投递（T-38）一起做。

**Status**：已接受并实现（`kernel/src/windows.rs`、`arch/trap.rs`）；`SendMessageA` 与嵌套分发待 T-38。

## ADR-019 动态链接：内核内建加载器先重定位再建页，静态 TLS 用 variant II

**Context**：T-25 要把 Linux 兼容层从「静态 CLI」推进到「真实共享库 + PIE」。可选路径有三种：把 glibc 的 `ld.so` 搬进来当用户态程序、引入一个自研用户态 `ld.so`、或让内核在建立用户地址空间时就完成重定位。前两条都要先有 `PT_INTERP`、文件映射 `mmap`、`clone` 线程与完整 libc 语义，而这些本身都还没做；第三条可以把「加载、重定位、TLS 装配」压在一个可复算的启动路径里，且天然不会让用户态看到半重定位的镜像。

**Decision**：内核内建加载器（`run_dynamic`）。步骤固定为：解析 `PT_DYNAMIC`/`PT_TLS` → 把每个模块的 `PT_LOAD` 段拷进各自 16 KiB 内核缓冲区 → 在缓冲区上应用 `RELATIVE`/`GLOB_DAT`/`JUMP_SLOT`/`R_X86_64_64`/`TPOFF64`（每次写入先做 `r_offset + 8 ≤ 缓冲区` 边界检查，越界即启动失败）→ 按 `PT_TLS` 汇总静态块并写入 TLS 页（块尾即线程指针，`.tdata` 拷贝、`.tbss` 清零）→ 一次性建页、`activate_root` → 写 `%fs:0`/`%fs:16` 自指针页并在进 ring 3 前设 `IA32_FS_BASE` → 退出后清 `FS` 与切换回内核根。`DT_NEEDED` 必须逐字节等于被加载库的 `DT_SONAME`，否则拒绝启动；符号解析先看本模块 `.dynsym` 的定义、再看其他模块导出的符号，找不到即失败。`DT_HASH` 的 chain 长度作为动态符号数（构建期用 `--hash-style=sysv` 保证存在）。

**Consequences**
- 正：一条可复算证据链覆盖五类重定位与 TLS——`dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 exit=0`；`value` 既是内核从自己的 TLS 页读到的 `.tdata` 初值，也是程序经 `%fs:0` 读回并按它决定退出码的量。共享库是链接器产物而非手写 blob，`-soname`/`DT_NEEDED`/`.rela.plt` 都由 rust-lld 生成。
- 负：没有 `ld.so`，所以没有 `dlopen`/`dlsym`、没有 `DT_INIT(_ARRAY)`、没有多依赖递归，也不能加载外部发行版二进制；`PT_GNU_RELRO` 只是被忽略（`.got` 与 `.data.rel.ro` 同页，页粒度无法只读化）。
- 约束：只支持一个 `DT_NEEDED`；`TLS_GD`/`__tls_get_addr`、`IRELATIVE`、`COPY`、符号版本均不支持，遇到未知重定位类型按启动失败处理而不是跳过。

**Status**：已接受并实现（`crates/linux-abi`、`kernel/src/linux.rs`、`kernel/userland/linux_dyn_*`、`kernel/build.rs`、`kernel/src/release.rs`）。
