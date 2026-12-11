# Vantheor OS 技术文档

| 文档 | 状态 | 内容 |
| --- | --- | --- |
| [启动 ABI](boot-protocol.md) | v1 引导接口 | UEFI 交接、寄存器、布局和验证规则 |
| [x86_64 CPU 描述符与异常](x86-exceptions.md) | Phase 1 异常里程碑 | GDT、TSS、IDT、IST、陷阱帧与 VMware 验收判据 |
| [x86_64 启动内存接管](boot-memory.md) | Phase 1 内存里程碑 | 物理页帧、CR3 切换、4 KiB 页权限与栈保护 |
| [原生 ABI](native-abi.md) | 草案 | 用户线程、系统调用、能力和 IPC |
| [Vantheor FS](vantheor-fs.md) | Phase 9 切片 A 最小实现 | 当前 512B 扇区/双元数据块/32 项路径表/≤16 KiB 文件、`boot.state` A/B 持久化、按槽位区间分配（系统区/数据区）；目录、事务、快照仍为设计 |
| [兼容子系统](compatibility.md) | 设计 | Linux ELF64、Windows PE32+、资源映射和应用验收 |
| [Vantheor Graphics 与 Desktop](graphics-desktop.md) | 设计 | 合成、输入、GPU、桌面与原生应用 |
| [发行与完整性](../RELEASE.md) | Phase 8 部分实现 | 版本化清单、SHA-256 注入、启动与安装期校验、A/B 回滚策略与未实现项 |

面向整个系统的结构见 [ARCHITECTURE.md](../ARCHITECTURE.md)，当前实测范围见 [TESTING.md](../TESTING.md)。
