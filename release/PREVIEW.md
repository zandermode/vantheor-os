# Vantheor OS 0.1.0 Preview 1

This archive contains an experimental x86-64 UEFI boot disk. Use a disposable VM and attach the extracted `vantheor.img` as a raw disk. Configure UEFI firmware and at least 256 MiB of RAM. The optional writable data disk should be blank.

在独立虚拟机中试用。将解压后的 `vantheor.img` 作为原始磁盘挂载，启用 x86-64 UEFI 固件，并分配至少 256 MiB 内存。需要持久化时，可额外挂载一块空白数据盘。

## Verify · 校验

Linux and WSL

```sh
sha256sum -c SHA256SUMS
```

Windows PowerShell. Compare the result with `SHA256SUMS`. 将输出与 `SHA256SUMS` 对照。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\vantheor.img
```

## Boot with QEMU · 用 QEMU 启动

Edit the firmware paths to point to matching x86-64 OVMF code and variables files. Use a writable copy of the variables file for this VM.

将固件路径换成配套的 x86-64 OVMF 文件，并为虚拟机复制一份可写的变量文件。

```sh
qemu-system-x86_64 -machine q35 -m 256M -cpu qemu64,+rdrand -nic none \
  -drive if=pflash,format=raw,readonly=on,file=OVMF_CODE.fd \
  -drive if=pflash,format=raw,file=OVMF_VARS.fd \
  -drive if=virtio,format=raw,file=vantheor.img
```

Development signing keys are used in this preview. 本预览版使用开发签名密钥。

[Source and documentation · 源码与文档](https://github.com/2237915709ztq-cmyk/vantheor-os) · [Official site · 官网](https://vantheor.tianchengchuangxing.com)
