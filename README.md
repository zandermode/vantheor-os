# Vantheor OS

[简体中文](README.zh-CN.md) · [Official website](https://vantheor.tianchengchuangxing.com/) · [GitHub Releases](https://github.com/zandermode/vantheor-os/releases) · [WeChat community](#community)

**A Rust-based desktop OS you can boot, explore, and trace back to the source.**

Vantheor OS is an independent x86-64 UEFI operating system project. Its goal is to make the whole route from power-on to an interactive desktop visible in one codebase. You can follow the firmware handoff in the source, then boot the preview and see the resulting window system respond to input.

![Vantheor OS desktop in QEMU with a bilingual Dock tooltip](docs/desktop.png)

## What's new in Preview 3

- Desktop pointers and dragging are steadier. Dock tiles and window controls highlight on hover, and the Dock shows bilingual tooltips.
- The built-in browser can now run supported inline JavaScript and share a DOM implementation with the Windows app. The [Windows x64 ZIP](https://github.com/zandermode/vantheor-os/releases/download/v0.1.0-preview.3/vantheor-browse-0.1.0-preview.3-windows-x86_64.zip) includes a local demo, history controls, and support for common image formats, form submission, and session cookies. Web compatibility remains experimental.
- The Linux compatibility layer runs a bundled static musl program. The QEMU test suite includes software TPM persistence, signed update staging and confirmation, and a separate UEFI Secure Boot lab. The standard download is a developer VM image.

## Try the desktop

Download the [x86-64 UEFI image ZIP](https://github.com/zandermode/vantheor-os/releases/download/v0.1.0-preview.3/vantheor-os-0.1.0-preview.3-x86_64-uefi.zip). It contains a 64 MiB raw GPT disk image, a SHA-256 checksum, and bilingual boot instructions. In a disposable VM, attach the extracted `vantheor.img` as a raw disk and allocate at least 256 MiB of RAM.

For QEMU, run this from the extracted archive directory after pointing the firmware paths to a matching x86-64 OVMF pair. Use a writable copy of `OVMF_VARS.fd` for this VM.

```sh
qemu-system-x86_64 -machine q35 -m 256M -cpu qemu64,+rdrand -nic none \
  -drive if=pflash,format=raw,readonly=on,file=OVMF_CODE.fd \
  -drive if=pflash,format=raw,file=OVMF_VARS.fd \
  -drive if=virtio,format=raw,file=vantheor.img
```

When the desktop loads, focus its Terminal window and enter these commands one at a time.

```text
free
ls
theme
browse about:home
```

- `free` reports kernel heap usage and available page frames. `ls` shows the root entries, including `etc/`, `readme.txt`, `apps/`, and `home/`.
- `theme` changes the desktop palette immediately. Run it again to return to the original theme.
- `browse about:home` opens an internal page in the built-in browser. This demo works with the VM network disconnected.

You can also explore Files and Settings from the desktop, check the system monitor, or open the built-in Yaoyan editor to try a small program.

## How it works

1. **Firmware handoff.** The [Rust UEFI bootloader](bootloader) loads a freestanding ELF kernel, exits UEFI Boot Services, and passes the firmware memory map across a versioned [boot interface](docs/boot-protocol.md).
2. **Kernel runtime.** The [kernel](kernel) switches to its own page tables, sets up interrupts and timers, and provides process scheduling, native system calls, and message channels.
3. **Interactive desktop.** The [software compositor](kernel/src/gfx) draws into the framebuffer. The [window manager](kernel/src/wm.rs) tracks focus and stacking, and desktop apps receive keyboard and pointer events.

The source includes the built-in browser and Yaoyan integration. For separate releases, see [Vane](https://github.com/zandermode/vane) and [Yaoyan](https://github.com/zandermode/yaoyan).

## Preview limits

QEMU with OVMF is the tested environment for the public desktop preview. The project’s [hardware matrix](VANTHEOR_HARDWARE_MATRIX.md) documents device coverage and the current gaps in physical-PC testing. The image uses development signing keys. Keep sensitive disks outside the VM. Linux ELF and Windows PE compatibility cover selected interfaces and test programs, and general application compatibility is still experimental.

## Build from source

Use Rust 1.85 or later, a working host linker, and Python 3.10 or later. Run these commands from the repository root.

```sh
rustup target add x86_64-unknown-uefi x86_64-unknown-none x86_64-unknown-linux-musl x86_64-pc-windows-gnu
python tools/vantheor.py build
```

The image is written to `build/vantheor.img`. With QEMU and matching OVMF firmware available, run `python tools/vantheor.py run` to boot it and `python tools/vantheor.py test` for the test suite. See the [engineering overview](OVERVIEW.zh-CN.md), [architecture](ARCHITECTURE.md), and [firmware and image tooling](TESTING.md) for details.

## Community

Scan the QR code in WeChat to join the **Vantheor OS community**. The group is also open to users of Vane and Yaoyan. This invitation is valid until December 18, 2026.

<a href="docs/community-wechat.png"><img src="docs/community-wechat.png" width="280" alt="QR code to join the Vantheor OS WeChat group"></a>

Report bugs or suggest improvements through [GitHub Issues](https://github.com/zandermode/vantheor-os/issues/new/choose). See the [contribution guide (Chinese)](CONTRIBUTING.md) for build and test expectations and the [security policy (Chinese)](SECURITY.md) for private vulnerability reporting.

## License

Project source is licensed under [Apache-2.0](LICENSE). [Third-party notices](THIRD_PARTY_NOTICES.md) cover generated font and pronunciation data.
