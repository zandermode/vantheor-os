# VANTHEOR OS 硬件支持与验证矩阵

- 更新日期：2026-12-10
- **总判定：全部已验证项目均为 QEMU + OVMF 虚拟硬件；真实 PC 硬件验证记录为 0 项。** 另有 VMware Workstation（EFI、1 vCPU、VMware SATA/`VMware Virtual SATA Hard Drive`）作为第二个虚拟平台，只覆盖 SATA AHCI 探测/读写/持久化与端口中断（该固件不写中断线，走 MSI）。
- 证据等级：`[Q]` QEMU 串口断言、`[A]` 宿主旁证（截图/WAV/抓包/读盘）、`[S]` 启动自检、`[N]` 无证据

## 1. 验证环境基线

| 项 | 当前取值 | 证据 | 风险 |
| --- | --- | --- | --- |
| 机器类型 | `q35` | [vantheor.py](tools/vantheor.py#L294) | 只有 q35（PCIe）；i440fx 未测 |
| 加速器 | `accel=tcg`（**无 KVM**） | 同上 | 无硬件虚拟化；时序/性能不代表实机 |
| 内存 | 256 MiB | [vantheor.py](tools/vantheor.py#L295) | 与实机 4 GiB+ 差异大；帧分配器上限 4 GiB |
| CPU | `qemu64,+rdrand` | [vantheor.py](tools/vantheor.py#L299) | 无 AVX/新指令；无 SMT/大小核 |
| SMP | 1–4（`boot-smp` 用 4） | [vantheor.py](tools/vantheor.py#L300) | 无 8 核以上、无 NUMA |
| 固件 | OVMF（CODE/VARS 4M 变体） | [vantheor.py](tools/vantheor.py#L257-L277) | 只有 edk2/OVMF；AMI/Insyde/Phoenix 未测 |
| 显示 | `-display none` / `egl-headless,gl=on` | [vantheor.py](tools/vantheor.py#L328) | 无真实面板/EDID 切换 |
| 串口 | COM1 → 文件 | [vantheor.py](tools/vantheor.py) | 实机需要 USB-TTL/DB9 |
| 磁盘 | `if=virtio` 引导盘 + `nvme` 或 `ide-hd` 数据盘 | [vantheor.py](tools/vantheor.py#L305、#L351-L355) | 无 SATA AHCI 实盘引导、无分区表 |

## 2. 设备矩阵

| 设备 | QEMU 型号 | 驱动文件 | 接口/机制 | 证据 | 已验证能力 | 未验证/限制 |
| --- | --- | --- | --- | --- | --- | --- |
| 固件帧缓冲 | OVMF GOP | `bootloader` | GOP | `[Q][A]` | 取分辨率与线性帧缓冲、桌面合成 | 真实 GPU 的 GOP 差异、EDID 热插拔 |
| PCI 枚举 | q35 根总线 | `hw/pci.rs` | 机制 #1（CF8/CFC） | `[Q]` | 扫描设备、找 BAR/capability | ECAM (MCFG)、SR-IOV、ACS、AER |
| ACPI | OVMF 表 | `hw/acpi.rs` | RSDP/XSDT/FADT/MADT | `[Q]` | 表发现、MADT AP 枚举、S5/复位寄存器 | DSDT/AML 解释、_OSI、热区 |
| 本地 APIC | qemu64 LAPIC | `arch/apic.rs` | xAPIC MMIO | `[Q]` | 定时器、IPI、EOI | x2APIC 模式 |
| I/O APIC | q35 | `hw/ioapic.rs` | 重定向表 | `[Q]` | IRQ1/IRQ12、AHCI/E1000 路由 | 中断亲和、MSI 重映射 |
| PS/2 键鼠 | q35 i8042 | `hw/input.rs` | IRQ1/IRQ12 | `[Q][A]` | 真实按键/指针事件 | 无触摸板/多点触控 |
| xHCI + USB HID | `qemu-xhci` + `usb-kbd` | `hw/xhci.rs` | 命令/事件环、端口复位 | `[Q]` | 引导键盘枚举与报告 | USB 3.x 超高速、Hub、热插拔、其他 HID（鼠标/触摸） |
| 有线网卡 | `e1000` | `hw/e1000.rs` | MMIO + 中断 | `[Q][A]`（pcap） | ARP/DHCP/ICMP/UDP/TCP/IPv6 NDP | 真实 Intel 网卡（e1000e/igb）、多队列、VLAN、WoL |
| 音频（旧） | `AC97` | `hw/ac97.rs` | 总线主控 DMA | `[Q][A]`（WAV） | 48/16 kHz 播放、PCM-in 编程 | 无真实采集源、无混音器 |
| 音频（HDA） | `intel-hda` + `hda-duplex` | `hw/hda.rs` | CORB/RIRB + 流描述符 | `[Q][A]`（WAV） | 编解码器枚举、播放、采集 DMA（静音） | 真实麦克风、流中断、音量控件、多流 |
| GPU（2D） | `virtio-vga` | `hw/virtio_gpu.rs` | control queue + MSI-X | `[Q][A]`（截图像素） | 资源创建/上传/扫描输出 | 接管整个桌面（桌面仍写 GOP） |
| GPU（3D） | `virtio-vga-gl` + virglrenderer | 同上 | `SUBMIT_3D` | `[Q]` | 能力探测、上下文/3D 资源、提交 NOP 流 | **渲染不可用**：宿主 `0x1205` 拒绝（需 Mesa 级状态对象） |
| 存储（AHCI） | q35 AHCI | `hw/ahci.rs` | MMIO + 端口 DMA + INTx/MSI | `[Q]` | IDENTIFY/DMA/FLUSH/复位重试/端口中断/重扫；中断路由按固件证据分流（写了中断线 → INTx，未写 → MSI） | 真实 SATA 盘、热插拔（QEMU 不置 `PxIS.PCS`）、NCQ、MSI-X |
| 存储（NVMe） | `nvme` | `hw/nvme.rs` | admin/IO 队列 | `[Q][A]`（宿主读盘） | 复位/IDENTIFY/队列对/读写/FLUSH | MSI-X 完成、多队列深度>1、热插拔、命名空间管理 |
| 存储（USB） | 无 | 无 | — | `[N]` | — | **完全缺失** |
| RTC | q35 CMOS | `hw/rtc.rs` | 端口 0x70/0x71 | `[Q]` | 启动读一次 UTC | 周期刷新、闹钟、时区 |
| RDRAND | `+rdrand` | `hw/rdrand.rs` | CPUID 门控 | `[Q]` | 熵池样本 | 无 RDSEED、无 TPM |
| 电源 | q35 | `hw/power.rs` | ACPI SCI/PM1a | `[Q]` | S5 关机、复位寄存器重启、S3 往返 | 实机 S3 差异、电池/热区 |
| 显示输出 | `screendump`（monitor） | — | QEMU monitor | `[A]` | 像素级核对 | 无真实显示器/多屏 |

## 3. 完全缺失的硬件类别

| 类别 | 现状 | 影响 |
| --- | --- | --- |
| USB 存储（BOT/UAS） | 无驱动 | 无法从 U 盘安装/读写 |
| 摄像头（UVC） | 无 | 无视频采集 |
| 电池 / 热区 / 风扇 | 无 | 笔记本无法显示电量、无温控 |
| Wi-Fi / 蓝牙 | 无 | 只能有线 |
| 多显示器 | 无 | 单屏 |
| 打印机 / 指纹 / 智能卡 | 无 | 企业场景不可用 |
| PCIe 热插拔 / AER | 无 | 服务器场景不可用 |
| 硬件看门狗（TCO/IPMI） | 无 | 死锁无法自恢复 |

## 4. 真实硬件验证计划（当前 0 项，需建立）

### 4.1 最小实机矩阵（首批 3 台）

| 编号 | 目标机型类别 | 关键验证点 | 通过判据 |
| --- | --- | --- | --- |
| HW-1 | Intel 桌面（Q370/B460 + i5/i7，UEFI，关闭 Secure Boot） | OVMF 之外的 GOP、PS/2 或 USB 键鼠、AHCI 引导、e1000e/igb 网卡、HDA | 启动到桌面；键盘可输入；网卡 DHCP 成功；HDA 播放有波形 |
| HW-2 | AMD 桌面（B550 + Ryzen，UEFI） | 同上 + x2APIC、不同 ACPI 表 | 同上；`apic base` 与 `ioapic` 行正常 |
| HW-3 | 笔记本（Intel/AMD，NVMe + 电池） | NVMe 引导、S3 唤醒、电池/热区（需先实现） | NVMe 读写；S3 唤醒后续跑命令；电池读数 |

### 4.2 实机取证方法（必须自动化）

1. **串口**：USB-TTL 接主板 COM 头或 USB 转串口；无串口的机器用「屏幕 + 拍照/OEM 日志」作为降级证据，并在报告中标注 `evidence=screen`。
2. **启动介质**：U 盘写 `build/vantheor.img` 的 FAT32 ESP 内容；同时保留 QEMU 镜像哈希以便对照。
3. **硬件快照**：启动后执行 `lspci` 等价命令（需新增 `hw dump` 命令）把 PCI 配置空间、ACPI 表头、MADT/DSDT 校验和写入数据卷，再回传宿主分析。
4. **失败隔离**：任一驱动 probe 失败必须继续启动（已有 `drivers` 失败隔离），并把失败原因写入 `/boot/hw.log`。
5. **回归门禁**：每台机器记录「内核提交号 + 固件版本 + 结果」，形成 `hardware/<machine>.json` 兼容性数据库。

### 4.3 兼容性数据库字段（建议 schema）

```
machine: {vendor, model, firmware:{vendor,version,secureboot}, cpu, ram}
devices: [{class, vendor_id, device_id, driver, status, reason}]
boot: {mode, duration_ms, serial_bytes, result}
notes: [..]
```

## 5. 硬件适配的架构要求（当前不满足）

1. **探测而非假设**：当前多处固定 BAR 索引/固定端口；实机需要通用 BAR 分配与重定位（含 64 位 BAR）。
2. **MSI/MSI-X 通用层**：MSI 已有通用层（`pci::capability`/`enable_msi`：能力链、32/64 位布局、掩码清零、逐项回读、关闭 INTx），但只有 AHCI 在用；virtio-gpu 是唯一用 MSI-X 的驱动，且表项写死在驱动内；向量池与多向量分配仍缺。
3. **PCIe ECAM**：实机多用 MCFG ECAM 而非 CF8；当前只实现机制 #1。
4. **固件差异**：OVMF 与 AMI/Insyde 的 GOP、ACPI、S3 行为不同；需要能力探测与降级路径。
5. **无 KVM 的时序假设**：TCG 下轮询超时（TSC 计数）与实机不同，需要基于时间的超时而非迭代次数。

## 6. 结论

- 「支持真实 PC 硬件」当前**没有任何证据**，只有 QEMU 设备模型证据。
- 最短路径是：先把 **NVMe + AHCI + e1000 + HDA + xHCI 键盘** 在 3 台实机上跑通（HW-1..HW-3），再扩到 Wi-Fi/摄像头/电池。
- 在此之前，任何「硬件兼容性」表述必须限定为「QEMU q35 + OVMF 已验证」。
