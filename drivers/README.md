# Vantheor 设备驱动

计划以 PCIe 发现、IRQ 和 MMIO 资源授权为入口，首批块设备、网络和输入驱动在 QEMU 中验证。设备资源及 DMA 的所有权见 [系统架构](../ARCHITECTURE.md)。早期启动串口现位于 `crates/serial/`。

内核态驱动框架（设备表、匹配、能力校验、签名白名单）在 [`kernel/src/drivers/mod.rs`](../kernel/src/drivers/mod.rs)；本目录留给后续的用户态驱动与厂商适配代码。
