# Vantheor x86_64 启动 ABI v3

本文定义加载器与内核之间的 ABI。共享类型位于 `crates/boot-protocol/`。UEFI 入口使用固件的 x64 ABI，独立内核入口使用 SysV AMD64 ABI，两个边界通过加载器中的交接指令衔接。[UEFI 2.11 x64 平台约定](https://uefi.org/specs/UEFI/2.11/02_Overview.html) [x86-64 psABI](https://gitlab.com/x86-psABIs/x86-64-ABI)

## 内核文件与 CPU 状态

- 独立内核来自 `/VANTHEOR/KERNEL.ELF`，为小端 x86_64 ELF64 `ET_EXEC`。原型使用 `PT_LOAD` 物理与链接地址相同的固定布局，基址为 `0x02000000`。
- 加载器先向固件保留内核装载范围和 128 KiB 栈，复制各段文件内容并将 `p_filesz` 之后、`p_memsz` 之内的区域清零。
- 成功退出 UEFI Boot Services 后，交接点位于 64 位模式和 Ring 0。加载器关闭可屏蔽中断，清除方向标志，切到专用栈后通过 `call` 到达 `e_entry`。调用前 `RSP` 为 16 字节对齐，第一参数在 `RDI` 中。内核入口语义为 `extern "sysv64"` 且无正常返回。
- 内核入口继承固件的地址转换及描述符表。验证交接后，内核加载自己的 GDT、TSS、IDT 和 IST，并切换到自己的四级页表。中断路由和引导资源回收各自需要独立验收。[异常与描述符接管](x86-exceptions.md) [页表接管](boot-memory.md)

## 启动信息布局

结构使用 `#[repr(C)]`、小端、8 字节对齐。`BootInfo` v3 长 112 字节。地址为 64 位的引导期恒等映射地址，范围采用起点包含、终点排除的区间。

| 偏移 | 字段 | 类型 | 含义 |
| --- | --- | --- | --- |
| 0 | `magic` | `u64` | 8 字节 ASCII `VANTHEOR` |
| 8 | `version` | `u32` | ABI 版本，当前为 `3` |
| 12 | `size` | `u32` | 结构字节长度，v3 为 `112` |
| 16 | `memory_map` | `MemoryMap` | 最后一次成功取得的 UEFI 内存图 |
| 48 | `kernel_start` | `u64` | 内核装载范围起点 |
| 56 | `kernel_end` | `u64` | 内核装载范围末端后一字节 |
| 64 | `stack_start` | `u64` | 专用栈页起点 |
| 72 | `stack_size` | `u64` | 专用栈字节长度 |
| 80 | `framebuffer` | `Framebuffer` | GOP 线性帧缓冲（v2 起） |
| 104 | `acpi_rsdp` | `u64` | UEFI 配置表中的 ACPI RSDP 物理地址（v3 起），零表示固件未提供 |

| `Framebuffer` 内部偏移 | 字段 | 类型 | 含义 |
| --- | --- | --- | --- |
| 0 | `address` | `u64` | 帧缓冲物理基址 |
| 8 | `width` | `u32` | 可见宽度（像素） |
| 12 | `height` | `u32` | 可见高度（像素） |
| 16 | `stride` | `u32` | 每扫描线像素数（含右侧填充） |
| 20 | `pixel_format` | `u32` | `0` = RGBX，`1` = BGRX |

| `MemoryMap` 内部偏移 | 字段 | 类型 | 含义 |
| --- | --- | --- | --- |
| 0 | `address` | `u64` | 描述符缓冲区地址 |
| 8 | `byte_len` | `u64` | 有效字节数 |
| 16 | `descriptor_size` | `u64` | 固件返回的描述符步长 |
| 24 | `descriptor_version` | `u32` | 固件返回的版本 |
| 28 | `reserved` | `u32` | v1 写入零 |

内存描述符按固件返回的步长遍历。UEFI v1 描述符可识别前缀长 40 字节，类型、物理起点、虚拟起点、页数和属性分别位于偏移 0、8、16、24、32。每页 4096 字节。描述符数为有效字节数除以步长，解析前需验证整除和范围计算。[UEFI 内存图与描述符](https://uefi.org/specs/UEFI/2.11/07_Services_Boot_Services.html#efi-boot-services-getmemorymap)

## 生命周期与错误路径

引导器用 `EfiLoaderCode` 为内核保留页，用 `EfiLoaderData` 保存栈、`BootInfo` 和内存图。内核读取交接信息期间，所有缓冲区必须继续有效。未来引入物理页分配器时，从最终内存图建立明确的保留范围，内核镜像、使用中的栈、保留缓冲区以及仍在使用的页表均不得分配给其他对象。

`GetMemoryMap()` 返回当前映射键。加载器在两次调用之间保持已取得的图有效，随后调用 `ExitBootServices()`。遇到过期键时重新获取内存图并重试。退出后通过端口 I/O 输出交接状态。固件规定退出成功后 Boot Services 和基于设备句柄的协议即结束。[UEFI 退出引导服务](https://uefi.org/specs/UEFI/2.11/07_Services_Boot_Services.html#efi-boot-services-exitbootservices)

内核自检包含 RFLAGS 的 IF 与 DF、RSP 所处范围、装载段的数据与 BSS 证据、`BootInfo` 结构及交接对象是否由内存图覆盖。自检后进行描述符表接管。正常内核报告结果后停驻，异常探针构建先验证真实断点和页故障，原有 QEMU 测试构建可通过专用设备返回宿主退出码。
