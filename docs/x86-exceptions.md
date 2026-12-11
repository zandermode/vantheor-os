# x86_64 CPU 描述符与异常

内核首先接管启动处理器（BSP）的 GDT、TSS 和 IDT，然后接管页表。此模块为关键 CPU 异常提供独立 IST 栈与诊断路径。启动期间保持 IF 为 0。辅助处理器、APIC、外部 IRQ、定时器和常规页故障恢复处于后续阶段。运行结果以 [TESTING.md](../TESTING.md) 的实际日志和命令为准。

## 描述符接管

1. 在内核内存中构造 64 位 Ring 0 代码与数据描述符，其选择子为 `0x08` 和 `0x10`。64 位 TSS 描述符的选择子为 `0x18`，`RSP0` 指向启动栈顶，IST 指向内核保留的独立栈顶。
2. 加载 GDT，重新装载代码段选择子和所需的数据段选择子，再用 `ltr` 激活内核 TSS。避免在描述符切换期间启用可屏蔽中断。
3. 将向量 0 至 31 绑定到 64 位中断门，其他向量保留未安装状态。门的代码段指向内核 64 位代码描述符。保留栈、TSS 与 IDT 的内存必须随同内核页驻留。
4. 完成 IDT 装载后开始异常测试。来自硬件的同步故障以及 `INT3` 可在 IF 为 0 时验证，外部 IRQ 仍保持关闭。

GDT 提供当前代码段和 TSS 的选择子，TSS 保存 `RSP0` 和 IST 入口。在长模式中，IDT 门的非零 IST 编号让 CPU 在处理向量时选择 TSS 中相应的栈顶。双重故障通过独立栈可在常规栈不可用时保留诊断机会。[Intel SDM Vol. 3A](https://www.intel.com/content/www/us/en/content-details/874249/intel-64-and-ia-32-architectures-software-developer-s-manual-volume-3a-system-programming-guide-part-1.html)

| 向量 | 栈 |
| --- | --- |
| 8，双重故障 `#DF` | `IST1` |
| 14，页故障 `#PF` | `IST2` |
| 2，不可屏蔽中断 NMI | `IST3` |
| 3，断点 `#BP` | 当前运行栈 |

三个 IST 栈各为 16 KiB，栈下方各预留一个 4 KiB 保护页。内核接管页表时保持保护页缺页。NMI 仍可能在 IF 为 0 时到达，因此拥有独立栈。新 IDT 装载之前的短暂切换窗口依赖启动时不发生 NMI 或同步故障。当前入口会拒绝从固件继承已启用的 CET。[保护页验收](boot-memory.md)

## 入口和处理路径

- 无硬件错误码的异常入口补齐零值，有错误码的入口使用 CPU 压入的值。两条路径都记录实际向量并形成共同的陷阱帧。64 位异常门由 CPU 压入 `RIP`、`CS`、`RFLAGS`、`RSP` 和 `SS`，与是否切换特权级无关。
- `kernel/src/arch/exceptions.S` 在调用 Rust 处理函数前保存除 `RSP` 外的 15 个通用寄存器，清除方向标志，并满足 SysV AMD64 栈对齐。`kernel/src/arch/trap.rs` 处理陷阱与测试条件。允许返回时，汇编入口恢复上下文，移除统一的向量和错误码，再执行 `iretq`。
- `#BP` 是陷阱，保存的 `RIP` 指向 `INT3` 之后的指令。`#PF` 是故障，保存的 `RIP` 指向执行异常访存的指令。`#PF` 的错误码反映实际访问条件，处理器将故障线性地址写入 `CR2`。处理程序需在可能发生嵌套故障之前采集该地址。
- 仅预先启用且完全匹配探针条件的断点和页故障允许返回。页故障探针在验证故障指令、错误码、`CR2` 与栈后，将保存的 `RIP` 改到已知继续位置。其他异常在记录后停机。此路径无外部 IRQ 应答。

软件执行 `INT n` 与 CPU 因访存异常产生的 `#PF` 栈语义不同。页故障验收使用真实访存指令，目标为按测试环境确定的有效规范地址，避免把非规范地址产生的 `#GP` 误判为 `#PF`。[Intel SDM Vol. 3A](https://www.intel.com/content/www/us/en/content-details/874249/intel-64-and-ia-32-architectures-software-developer-s-manual-volume-3a-system-programming-guide-part-1.html)

## 验收判据

| 用例 | 可判定的来宾证据 |
| --- | --- |
| 常规引导 | UEFI 交接后进入独立内核，启动 ABI 检查通过，出现内核描述符装载日志 |
| `INT3` | 调试指令触发向量 3，无硬件错误码的入口填充值符合约定，处理后继续执行预期指令 |
| 页故障 `#PF` | CPU 从测试配置下未映射的 `0x0000_4000_0000_0000` 读取，触发向量 14。检查故障 `RIP`、硬件错误码 `0`、`CR2` 与测试地址一致，并在预期位置继续执行 |
| 独立 IST 栈 | 对应异常处理入口所在栈地址落入该向量指定的 IST 范围，与普通启动栈区间分离 |

默认内核装载描述符和异常入口。启用 `exception-probe` 的专用测试内核在表装载后执行 `INT3` 与页故障探针，两个探针均验证返回后才记录 `VANTHEOR kernel: exception probes passed`。

VMware Workstation 已通过正常启动和两项异常探针测试。首个里程碑的 QEMU 日志提供 ELF 加载、内存图和 UEFI 交接的历史基线。双重故障和 NMI 的实际触发验证属于后续工作。[测试记录](../TESTING.md)
