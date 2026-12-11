# Vantheor OS

[简体中文](README.zh-CN.md) · [Official website](https://vantheor.tianchengchuangxing.com/) · [GitHub Releases](https://github.com/2237915709ztq-cmyk/vantheor-os/releases) · [WeChat community](#community)

Vantheor OS is an experimental desktop operating system for x86-64 UEFI PCs. Its Rust bootloader loads a freestanding Rust kernel that provides memory management, scheduling, native processes, and a graphical desktop with its own compositor. The desktop includes a terminal, file browser, settings, and a Yaoyan editor.

The public preview uses development signing keys. Run it in a disposable VM with no sensitive data attached. Linux and Windows compatibility work covers selected interfaces and smoke tests.

![Vantheor OS desktop running in QEMU](docs/desktop.png)

## Download and boot

Download [the x86-64 UEFI image ZIP](https://github.com/2237915709ztq-cmyk/vantheor-os/releases/download/v0.1.0-preview.1/vantheor-os-0.1.0-x86_64-uefi.zip). The archive contains a 64 MiB raw GPT disk image, a SHA-256 checksum, and bilingual boot instructions. Attach the extracted disk image to a VM with x86-64 UEFI firmware.

## Build from source

Use Rust 1.85 or later, a working host linker, and Python 3.10 or later. Run these commands from the repository root.

```sh
rustup target add x86_64-unknown-uefi x86_64-unknown-none x86_64-pc-windows-gnu
python tools/vantheor.py build
```

The image is written to `build/vantheor.img`. With QEMU and matching OVMF firmware available, run `python tools/vantheor.py run` to boot it and `python tools/vantheor.py test` for the test suite. See the [engineering overview](OVERVIEW.zh-CN.md), [architecture](ARCHITECTURE.md), and [firmware and image tooling](TESTING.md) for details.

The OS workspace includes the browser rendering components and Yaoyan integration it builds against. Independently downloadable versions live in [Vane](https://github.com/2237915709ztq-cmyk/vane) and [Yaoyan](https://github.com/2237915709ztq-cmyk/yaoyan).

## Community

Scan the QR code in WeChat to join the **Vantheor OS community**. The group is also open to users of Vane and Yaoyan. This invitation is valid until December 18, 2026.

<a href="docs/community-wechat.png"><img src="docs/community-wechat.png" width="280" alt="QR code to join the Vantheor OS WeChat group"></a>

Report bugs or suggest improvements through [GitHub Issues](https://github.com/2237915709ztq-cmyk/vantheor-os/issues/new/choose). See the [contribution guide (Chinese)](CONTRIBUTING.md) for build and test expectations and the [security policy (Chinese)](SECURITY.md) for private vulnerability reporting.

## License

Project source is licensed under [Apache-2.0](LICENSE). [Third-party notices](THIRD_PARTY_NOTICES.md) cover generated font and pronunciation data.
