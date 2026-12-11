# Vantheor Linux 与 Windows 兼容子系统

两个兼容运行时都在 Vantheor 自有内核上执行 x86_64 用户态指令。每种运行时独立解析程序和构建进程环境，再通过 Vantheor 内存、线程、文件、网络、时钟与图形服务提供目标 ABI。当前阶段为设计，兼容应用基线将在完成进程隔离和基础服务后建立。

## 公共架构

1. 原生进程服务识别目标 ABI，根据包政策和用户选择创建受限人格与地址空间。
2. 兼容加载器解析程序、映射段和启动数据，建立应用可见的文件系统视图、句柄表及运行时代理。
3. 内核按进程人格识别外部 ABI 请求。少量需要原子特权操作的功能由内核机制完成。语义复杂的请求由受限服务处理，并按外部 ABI 完成错误映射、阻塞与取消。
4. 图形、输入、音频与网络使用同一组原生服务端点。外部 API 根据应用权限转换资源句柄和事件。

各人格维护独立的 ID、错误码、等待对象和名称解析。兼容能力不得扩张应用在 Vantheor 中的实际权限。外部可执行格式解析、文件路径处理、桥接指针及共享内存传递均受配额与边界检查。

内核侧网络目前只有 e1000 上的 IPv4/ICMP/UDP/DHCP 与单连接 TCP（ARP 解析网关、DORA 租约、
echo 往返、PCI INTx 接收中断、被动打开与主动连接的 SYN/ACK 握手、窗口与定时重传、FIN 关闭），
端点同一时刻只服务一条连接，尚无套接字系统调用、DNS 解析与 ARP 缓存，因此兼容层还无法提供
“可用的网络服务端点”：`socket`/`connect`/`send` 一类请求当前会明确失败，而不是被假装成功。

## Linux x86_64

ELF64 加载器支持按 `PT_LOAD` 建立映射，准备 `argc`、`argv`、`envp` 和 `auxv`。先验证静态可执行文件，随后引入 `PT_INTERP` 解释器启动、共享库、TLS、重定位和用户态动态链接器。应用测试固定 libc 版本及其运行依赖。[ELF gABI](https://gabi.xinuos.com/elf/) [AMD64 psABI](https://gitlab.com/x86-psABIs/x86-64-ABI)

| 递进范围 | 覆盖内容 |
| --- | --- |
| 静态 CLI | x86_64 系统调用入口，启动栈，基础退出、读写、时钟和内存映射 |
| 工具链依赖 | 进程和线程模型、文件描述符、管道、Unix Domain Socket、`mmap`、共享页、权限和 libc |
| 并发与动态程序 | `futex`、信号与信号栈、信号返回、`poll`、`epoll`、执行替换、动态链接及 ELF 共享库 |
| 一般应用 | 受限的 `/proc`、`/dev`，用户与组 ID 映射，桌面应用依赖的图形、剪贴板和音频桥 |

### 动态链接（当前实现）

内核内建加载器（不是用户态 `ld.so`）分两步工作。第一步按 `PT_LOAD` 把一个 `ET_DYN` 可执行文件与它 `DT_NEEDED` 指定的共享对象分别拷进各自 16 KiB 的内核缓冲区；第二步在缓冲区上应用重定位，然后才建立用户页——所以环 3 永远看不到半重定位的镜像，越界的 `r_offset` 只会让加载失败而不会写坏内核数据。

| 重定位 | 解析方式 |
| --- | --- |
| `R_X86_64_RELATIVE` | 模块基址 + addend |
| `R_X86_64_GLOB_DAT` / `JUMP_SLOT` | 先在本模块 `.dynsym` 找定义，否则按符号名在其他已加载模块的导出里找；找不到即失败 |
| `R_X86_64_64` | 同上，再叠加 addend |
| `R_X86_64_TPOFF64` | 模块静态 TLS 块相对线程指针的有符号偏移 + 符号在块内的偏移 + addend |

`PT_TLS` 模板按 x86-64 variant II 汇总：块尾就是线程指针，偏移为负；`.tdata` 按 `p_filesz` 真实拷入，`.tbss` 保持清零；线程指针所在页写 `%fs:0`/`%fs:16` 自指针，`IA32_FS_BASE` 在进入环 3 前指向它、退出后清零。动态符号数取自 `DT_HASH` 的 chain 长度（构建期以 `--hash-style=sysv` 保证存在），因此不需要解析 `DT_GNU_HASH` 的布谷鸟表。

夹具是链接器产物而不是手写镜像：`kernel/build.rs` 用 rustc 编出 `kernel/userland/linux_dyn_lib.rs` 与 `linux_dyn_main.rs` 的目标文件，再由 rust-lld 以 `-shared -soname libvn.so` 和 `-pie --no-dynamic-linker` 链接；两者的 SHA-256 都进发行签名清单（`dyn`/`dynlib`），启动时复算。实测证据：`VANTHEOR linux: dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 syscalls=2 exit=0`。

不支持并且不假装支持的：用户态 `ld.so`/glibc、`PT_INTERP`、多个 `DT_NEEDED` 的递归解析、`dlopen`/`dlsym`、`DT_INIT`/`DT_INIT_ARRAY`/`DT_FINI_ARRAY`、`R_X86_64_IRELATIVE`、`R_X86_64_COPY`、`TLS_GD`（没有 `__tls_get_addr`）、符号版本与 `DT_RPATH`。`PT_GNU_RELRO` 被忽略：`.got` 与 `.data.rel.ro` 落在同一页，页级权限无法只读化。外部发行版二进制仍未实测。

系统调用按编号、参数宽度、行为、错误和架构登记支持。`futex` 需要与内存对象和进程映射生命周期一致，`epoll` 与 `poll` 需要验证边沿、关闭和取消等事件行为。未知 Linux 系统调用以 `ENOSYS` 显式返回，已知调用按具体语义产生错误。[Linux 用户态 API](https://docs.kernel.org/userspace-api/index.html)

当前落地为 L1 切片（v5：40 余个调用号）：`write`/`writev`（≤8 段、累计 256 字节）、`open`/`close`/`read`/`lseek`（16 槽描述符表与 11 个虚拟 `/proc` 文件）、`getpid`、`gettid`、`uname`、`clock_gettime`、`mmap`/`munmap`（真实 PTE 与帧回收）、`brk`（真实堆页，上限 512 KiB）、`arch_prctl`（读写 FS 基址）、`set_tid_address`（按线程记录、退出时清零）、`getrandom`（内核熵池）、`socket`/`bind`/`listen`/`connect`/`accept`/`socketpair`/`sendto`/`recvfrom`（AF_UNIX，命名路径 + 字节队列）、`epoll_create1`/`epoll_ctl`/`epoll_wait`（4 个独立实例）、`rt_sigaction`/`rt_sigprocmask`/`kill`/`rt_sigreturn`（`SIGUSR1` 真实投递）、`clone`（`CLONE_VM|CLONE_THREAD`，子线程回到 `syscall` 之后、`rax=0`、`rsp` 为父线程给的栈）、`sched_yield`、`futex`（`FUTEX_WAIT` 重读字面值后真挂起并切走，`FUTEX_WAKE` 按地址唤醒并返回个数）、`exit`/`exit_group`（前者只退本线程，最后一个结束进程）。验证者是构建期嵌入的静态冒烟程序（110 次调用、状态 0 退出）加一对动态模块（见下节）；本机离线工具链没有 linux 目标，外部 glibc/musl 程序仍未实测。

线程模型的边界写在实现里：用户线程共享同一个地址空间，由兼容层在**单个内核线程**上多路复用，只在 `syscall` 边界切换（`FUTEX_WAIT`、`sched_yield`、线程退出），所以不会并行、也不会被定时器从用户态抢占；`clone` 没有 `CLONE_VM` 时是 fork，本层没有第二个地址空间，返回 `EINVAL` 而不是半复制。`FUTEX_WAIT_BITSET`/`FUTEX_REQUEUE`/超时/`FUTEX_CLOCK_REALTIME` 返回 `ENOSYS`；没有优先级、CPU 亲和、线程组信号（信号仍全进程共享，投给正在运行的线程）、pthread 运行时与线程局部析构；描述符表全进程共用（等价于隐含 `CLONE_FILES`）。若 `FUTEX_WAIT` 时没有任何其它可运行线程，真实 Linux 会永久阻塞，这里返回 `EDEADLK` 并打印 `VANTHEOR linux: futex wait refused address=… runnable=0`——把死锁说清楚比让整机挂死更有用。

## Windows x86_64

PE32+ 加载器读取节和数据目录，检查相对地址及尺寸，进行基址重定位、DLL 依赖解析、导入绑定、TLS 初始化和异常展开注册。用户态运行时构建所需 PEB、TEB、进程参数与环境，遵循 Windows x64 对齐和调用协议。将支持范围绑定到被验证的用户态 API、结构与应用版本。[Microsoft PE 格式](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format)

| 层 | 覆盖内容 |
| --- | --- |
| 映像和运行时 | PE32+、导入与导出、DLL、TLS、异常、CRT 所需启动行为 |
| NT 用户态语义 | 进程及线程、句柄、对象命名、同步对象、等待与取消、NTSTATUS 映射 |
| Win32 平台 | 文件路径和共享语义、环境变量、错误码、注册表服务、消息队列及线程局部状态 |
| 桌面和多媒体 | 窗口、消息循环、GDI 软件输出、音频和输入。随后按 Direct3D 版本与图形后端能力扩展 |

Windows 路径处理需解决驱动器、UNC、相对路径、大小写和命名空间规则。注册表运行在独立服务中，为兼容前缀隔离配置并落实权限。未知入口或导入以明确的加载/运行错误呈现，记录 DLL 名、API、应用版本和失败阶段。直接调用版本相关 NT 系统调用的程序逐项标记支持范围。

## 兼容性验收

测试集记录软件名称、版本、架构、依赖、镜像指纹、测试输入、可复现命令和观测结果。Linux 从可自行构建的静态程序、基础 CLI、工具链再到桌面软件。Windows 从最小 PE32+、有 DLL 依赖的控制台程序、基础 Win32 窗口再到复杂 GUI。每个应用分别检验启动、实际任务、文件与退出语义。只有完成已记录任务才标记通过。
