# Vantheor OS

[English](README.md) · [官方网站](https://vantheor.tianchengchuangxing.com/zh/) · [GitHub 发行版](https://github.com/zandermode/vantheor-os/releases) · [加入交流群](#交流群)

**一个能从 UEFI 启动、进入桌面，并可沿源码逐层读懂的 Rust 操作系统。**

Vantheor OS 是面向 x86-64 UEFI 平台的独立操作系统项目。项目希望把从开机到桌面可交互的全过程放在同一份代码里。你可以从源码追踪固件如何交出控制权，也可以直接启动预览镜像，在桌面上操作窗口、检查内核状态并运行内置工具。

![Vantheor OS 在 QEMU 中显示 Dock 双语提示](docs/desktop.png)

## 预览版 3 有哪些新功能

- 减少指针事件积压，让点击和窗口拖动更稳定。Dock 与窗口按钮增加悬停反馈，Dock 可显示双语提示。
- 系统内置浏览器可运行受支持的内联 JavaScript，并与 Windows 应用共用 DOM 实现。[Windows x64 下载包](https://github.com/zandermode/vantheor-os/releases/download/v0.1.0-preview.3/vantheor-browse-0.1.0-preview.3-windows-x86_64.zip) 附本机演示，支持前进、后退、常见图片格式、表单提交和会话 Cookie。网页兼容性仍在实验阶段。
- Linux 兼容层可运行随附的静态 musl 程序。QEMU 测试包含软件 TPM 的跨重启持久化、签名更新的暂存与确认，以及单独的 UEFI Secure Boot 测试。标准下载适用于开发虚拟机。

## 动手体验桌面

下载 [x86-64 UEFI 镜像 ZIP](https://github.com/zandermode/vantheor-os/releases/download/v0.1.0-preview.3/vantheor-os-0.1.0-preview.3-x86_64-uefi.zip)。压缩包包含 64 MiB GPT 原始磁盘镜像、SHA-256 校验和与中英文启动说明。将解压后的 `vantheor.img` 作为原始磁盘接入独立虚拟机，并分配至少 256 MiB 内存。

在 QEMU 中试用时，请换成配套的 x86-64 OVMF 固件路径，并为这台虚拟机准备一份可写的 `OVMF_VARS.fd` 副本。然后在解压目录执行。

```sh
qemu-system-x86_64 -machine q35 -m 256M -cpu qemu64,+rdrand -nic none \
  -drive if=pflash,format=raw,readonly=on,file=OVMF_CODE.fd \
  -drive if=pflash,format=raw,file=OVMF_VARS.fd \
  -drive if=virtio,format=raw,file=vantheor.img
```

进入桌面后，选中 Terminal 窗口，每输入一行就按一次回车。

```text
free
ls
theme
browse about:home
```

- `free` 显示内核堆占用与可用页帧。`ls` 会列出 `etc/`、`readme.txt`、`apps/` 和 `home/` 等根目录条目。
- `theme` 会立刻切换桌面配色。再运行一次即可切回原有主题。
- `browse about:home` 会在内置浏览器中打开本地页面。虚拟机无需联网即可完成这个演示。

你还可以在桌面上打开文件管理器、设置和系统监视器，或者打开自带的爻言编辑器试写一段小程序。

## 系统如何运行

1. **固件交接。** [Rust UEFI 引导器](bootloader) 装载独立的 ELF 内核，退出 UEFI Boot Services，并通过有版本的[引导接口](docs/boot-protocol.md)传递固件内存映射。
2. **内核运行。** [内核](kernel)接管页表、中断与定时器，提供进程调度、原生系统调用和进程间消息通道。
3. **桌面交互。** [软件合成器](kernel/src/gfx)将桌面绘制到帧缓冲，[窗口管理器](kernel/src/wm.rs)维护焦点与窗口层叠，桌面应用接收键盘和鼠标事件。

系统源码包括内置浏览器和爻言集成。独立发行版见 [Vane 浏览器](https://github.com/zandermode/vane)和[爻言编程语言](https://github.com/zandermode/yaoyan)。

## 预览版的范围

公开桌面预览版的验证环境为 QEMU 与 OVMF。设备覆盖与实机测试的现状请查看[硬件验证矩阵](VANTHEOR_HARDWARE_MATRIX.md)。镜像使用开发签名密钥，请将含敏感数据的磁盘留在虚拟机外。Linux ELF 与 Windows PE 兼容层已覆盖部分接口与测试程序，通用应用兼容仍处于实验阶段。

## 从源码构建

准备 Rust 1.85 或更新版本、可用的宿主链接器和 Python 3.10 或更新版本。在仓库根目录执行以下命令。

```sh
rustup target add x86_64-unknown-uefi x86_64-unknown-none x86_64-unknown-linux-musl x86_64-pc-windows-gnu
python tools/vantheor.py build
```

镜像生成在 `build/vantheor.img`。装好 QEMU 和配套的 OVMF 固件后，可用 `python tools/vantheor.py run` 启动镜像，或用 `python tools/vantheor.py test` 运行回归测试。[工程概览](OVERVIEW.zh-CN.md)、[系统架构](ARCHITECTURE.md)和[测试文档](TESTING.md)记录了其余开发入口。

## 交流群

使用微信扫码加入 **Vantheor OS 交流群**，也欢迎交流 Vane 浏览器和爻言编程语言。本期二维码于 2026 年 12 月 18 日前有效。

<a href="docs/community-wechat.png"><img src="docs/community-wechat.png" width="280" alt="加入 Vantheor OS 微信交流群的二维码"></a>

可通过 [GitHub Issues](https://github.com/zandermode/vantheor-os/issues/new/choose) 报告问题或提出建议。[贡献指南](CONTRIBUTING.md)说明构建和测试要求，[安全策略](SECURITY.md)说明如何私下报告安全漏洞。

## 许可证

项目自有源码采用 [Apache-2.0](LICENSE) 许可证。生成的字体与拼音数据见[第三方声明](THIRD_PARTY_NOTICES.md)。
