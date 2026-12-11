# Vantheor OS

[English](README.md) · [官方网站](https://vantheor.tianchengchuangxing.com/zh/) · [GitHub 发行版](https://github.com/2237915709ztq-cmyk/vantheor-os/releases) · [加入交流群](#交流群)

Vantheor OS 是面向 x86-64 UEFI PC 的实验性桌面操作系统。系统使用 Rust 编写的 UEFI 引导器和独立内核，具备内存管理、进程调度、图形合成和窗口管理。桌面内置终端、文件管理器、设置和爻言编辑器。

公开预览版使用开发签名密钥。请在独立虚拟机内试用，并避免挂载含敏感数据的磁盘。Linux 和 Windows 兼容层目前覆盖部分接口和冒烟测试。

![在 QEMU 中运行的 Vantheor OS 桌面](docs/desktop.png)

## 下载与启动

从 GitHub 下载 [x86-64 UEFI 镜像 ZIP](https://github.com/2237915709ztq-cmyk/vantheor-os/releases/download/v0.1.0-preview.1/vantheor-os-0.1.0-x86_64-uefi.zip)。压缩包包含 64 MiB GPT 原始磁盘镜像、SHA-256 校验和及中英文启动说明。解压后，将镜像作为磁盘挂载到启用 x86-64 UEFI 固件的虚拟机。

## 从源码构建

准备 Rust 1.85 或更新版本、可用的宿主链接器和 Python 3.10 或更新版本。在仓库根目录执行以下命令。

```sh
rustup target add x86_64-unknown-uefi x86_64-unknown-none x86_64-pc-windows-gnu
python tools/vantheor.py build
```

镜像生成在 `build/vantheor.img`。装好 QEMU 和配套的 OVMF 固件后，可用 `python tools/vantheor.py run` 启动镜像，或用 `python tools/vantheor.py test` 运行回归测试。[工程概览](OVERVIEW.zh-CN.md)、[系统架构](ARCHITECTURE.md)和[测试文档](TESTING.md)记录了其余开发入口。

操作系统工作区保留了内核构建所依赖的浏览器渲染与爻言集成代码。独立版请访问 [Vane 浏览器](https://github.com/2237915709ztq-cmyk/vane)及[爻言编程语言](https://github.com/2237915709ztq-cmyk/yaoyan)。

## 交流群

使用微信扫码加入 **Vantheor OS 交流群**，也欢迎交流 Vane 浏览器和爻言编程语言。本期二维码于 2026 年 12 月 18 日前有效。

<a href="docs/community-wechat.png"><img src="docs/community-wechat.png" width="280" alt="加入 Vantheor OS 微信交流群的二维码"></a>

可通过 [GitHub Issues](https://github.com/2237915709ztq-cmyk/vantheor-os/issues/new/choose) 报告问题或提出建议。[贡献指南](CONTRIBUTING.md)说明构建和测试要求，[安全策略](SECURITY.md)说明如何私下报告安全漏洞。

## 许可证

项目自有源码采用 [Apache-2.0](LICENSE) 许可证。生成的字体与拼音数据见[第三方声明](THIRD_PARTY_NOTICES.md)。
