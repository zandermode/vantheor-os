# Vantheor 发行工程

Phase 8 已实现带 SHA-256 清单的版本化发行流程、启动期与安装期内容完整性校验，以及仅宿主测试的 A/B 回滚状态机。详细流程、实测证据与未实现项（签名信任根、Secure Boot、持久化槽位、恢复分区、网络更新）见 [RELEASE.md](../RELEASE.md)。安全边界见 [安全架构](../SECURITY.md)。

```powershell
python tools/vantheor.py release --version 0.1.0
```

产物写入 `build/release/<version>/`，包括 `BOOTX64.EFI`、`KERNEL.ELF`、`vantheor.img` 与 `manifest.json`。
