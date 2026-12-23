"""Build and verify VANTHEOR's x86-64 development boot image."""

import argparse
from dataclasses import dataclass
import hashlib
import json
from math import isfinite
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time
import zlib

from image import write_image


ROOT = Path(__file__).resolve().parents[1]
CARGO_TARGET = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
BUILD = ROOT / "build"
TOOLS = BUILD / "toolchain"
IMAGE = BUILD / "vantheor.img"
TEST_IMAGE = BUILD / "vantheor-test.img"
PROBE_IMAGE = BUILD / "vantheor-exception-probe.img"
QEMU_SUCCESS = 33  # (0x10 << 1) | 1, from the test-only kernel feature.
LOADER_START = "VANTHEOR loader: UEFI x86_64"
ELF_LOADED = "VANTHEOR loader: ELF loaded"
BOOT_SERVICES_EXITED = "VANTHEOR loader: ExitBootServices OK"
KERNEL_START = "VANTHEOR kernel: entry x86_64"
TABLES_INSTALLED = "VANTHEOR kernel: GDT TSS IDT installed"
BOOT_PREFIX = (LOADER_START, ELF_LOADED, "VANTHEOR loader: GOP ", BOOT_SERVICES_EXITED, KERNEL_START,
               "VANTHEOR kernel: stack and CPU flags verified",
               "VANTHEOR kernel: ELF data and BSS verified",
               "VANTHEOR kernel: boot ABI v3 map descriptors=",
               "VANTHEOR kernel: boot checks passed", TABLES_INSTALLED,
               "VANTHEOR arch: hal target=x86_64",
               "VANTHEOR kernel: own CR3=", "VANTHEOR kernel: frames verified usable=",
               "VANTHEOR kernel: page permissions verified guards=4",
               "VANTHEOR security: wx audit pages=")
BOOT_TAIL = ("VANTHEOR kernel: heap ready arenas=",
             "VANTHEOR kernel: heap self-test passed",
             "VANTHEOR clock: source=cmos utc=",
             "VANTHEOR entropy: sources=",
             "VANTHEOR hw: pci devices=",
             "VANTHEOR hw: ahci ",
             "VANTHEOR hw: acpi rsdp=",
             "VANTHEOR drivers: summary ",
             "VANTHEOR persist: ",
             "VANTHEOR kernel: vfs ready nodes=",
             "VANTHEOR volume: pq anchors=",
             "VANTHEOR audit: restore ",
             "VANTHEOR release: certificate root serial=",
             "VANTHEOR release: certificate leaf serial=",
             "VANTHEOR release: revocation entries=",
             "VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=",
             "VANTHEOR release: ledger schema=",
             "VANTHEOR release: verify linux sha256=",
             "VANTHEOR release: verify windows sha256=",
             "VANTHEOR release: verify package sha256=",
             "VANTHEOR kernel: APIC base=",
             "VANTHEOR smp: ap online=",
             "VANTHEOR kernel: ipc ready channel=",
             "VANTHEOR ipc: capability ",
             "VANTHEOR kernel: scheduler ready threads=6 limit=",
             "VANTHEOR sched: priority ",
             "VANTHEOR sched: quantum ",
             "VANTHEOR kernel: preemption verified switches=",
             "VANTHEOR scheduler: kernel threads=",
             "VANTHEOR stability: soak ticks=",
             "VANTHEOR smp: ap ticks=",
             "VANTHEOR sched: queues cpus=",
             "VANTHEOR sched: wake ipi sent=",
             'VANTHEOR ipc: received "hello from thread B"',
             "VANTHEOR shell: ready",
             "VANTHEOR shell: done commands=",
             "VANTHEOR kernel: ring 3 syscall verified cs=0x23",
             "VANTHEOR user: hello from ring 3",
             "VANTHEOR kernel: user exit status=0",
             "VANTHEOR linux: ELF loaded entry=",
             "VANTHEOR linux: auxv entries=",
             "VANTHEOR linux: startup signals=",
             "VANTHEOR linux: compat services proc_opens=",
             "VANTHEOR linux: compat verified syscalls=",
             "VANTHEOR linux: threads clones=",
             "VANTHEOR windows: PE loaded base=",
             "VANTHEOR windows: hello from PE32+",
             "VANTHEOR windows: version compat=",
             "VANTHEOR windows: window class=",
             "VANTHEOR windows: import dispatch ok",
             "VANTHEOR windows: compat verified imports=",
             "VANTHEOR windows: compat services registry opens=",
             "VANTHEOR windows: messages windows=",
             "VANTHEOR kernel: framebuffer ready ",
             "VANTHEOR wm: windows=",
             "VANTHEOR wm: terminal moved ",
             "VANTHEOR input: i8042 status=",
             "VANTHEOR input: events=4 focus=files pointer=",
             "VANTHEOR wm: zorder=",
             "VANTHEOR desktop: frame ready checksum=",
             "VANTHEOR gfx: repaint pixels=",
             "VANTHEOR gfx: theme dark=",
             "VANTHEOR browser: ",
             "VANTHEOR release: install package sha256=",
             "VANTHEOR wm: snap ",
             "VANTHEOR apps: session windows=",
             "VANTHEOR apps: theme switch light=",
             "VANTHEOR apps: keyboard focus cycles=",
             "VANTHEOR apps: keyboard reverse cycles=",
             "VANTHEOR apps: shell history recalls=",
             "VANTHEOR apps: window drag moves=",
             "VANTHEOR apps: shell edit cursor_moves=",
             "VANTHEOR wm: controls maximize=",
             "VANTHEOR editor: open=",
             "VANTHEOR font: cjk glyphs=",
             "VANTHEOR yaoyan: file lines=",
             "VANTHEOR apps: frame ready checksum=",
             "VANTHEOR apps: accent updated accent=",
             "VANTHEOR user: browser frame produced bytes=256 ring3",
             "VANTHEOR compose: window=",
             "VANTHEOR services: registered=6 started=6 failed=0 blocked=0",
             "VANTHEOR account: deny user=admin",
             "VANTHEOR account: mfa user=admin state=challenge",
             "VANTHEOR account: lockout user=guest failures=3",
             "VANTHEOR account: users=2 logins=4",
             "VANTHEOR package: install name=studio count=3 order=",
             "VANTHEOR package: reject name=base reason=in-use",
             "VANTHEOR package: upgrade name=gfx from=1.1.0 to=1.2.0",
             "VANTHEOR package: summary installed=2",
             "VANTHEOR ota: delta ",
             "VANTHEOR ota: ",
             "VANTHEOR attest: records=",
             "VANTHEOR audit: events=",
             "VANTHEOR hw: ioapic ",
             "VANTHEOR input: irq enabled controller=",
             "VANTHEOR session: ready")
BOOT_MESSAGES = BOOT_PREFIX + BOOT_TAIL
EXCEPTION_MESSAGES = (
    "VANTHEOR kernel: #BP", "VANTHEOR kernel: #PF", "VANTHEOR kernel: exception probes passed",
    "VANTHEOR kernel: stack guard #PF vector=14", "VANTHEOR kernel: guard probe returned",
)
PROBE_MESSAGES = BOOT_PREFIX + EXCEPTION_MESSAGES + BOOT_TAIL
PERSIST_BOOT1 = (
    "VANTHEOR persist: formatted seq=2 sectors=16384",
    "VANTHEOR persist: state boots=1 slot=A pending=B result=staged saved=yes",
    "VANTHEOR persist: slot confirmed active=A boots=1 saved=yes",
)
PERSIST_BOOT2 = (
    "VANTHEOR persist: state boots=2 slot=B pending=B result=pending saved=yes",
    "VANTHEOR persist: slot confirmed active=B boots=2 saved=yes",
)


def cargo(*args: str) -> None:
    environment = {**os.environ, "CARGO_TARGET_DIR": str(CARGO_TARGET), "CARGO_BUILD_BUILD_DIR": str(CARGO_TARGET)}
    subprocess.run(["cargo", *args], cwd=ROOT, env=environment, check=True)


def build(feature: str | None = None) -> tuple[bytes, bytes]:
    loader_target = "x86_64-unknown-uefi"
    kernel_target = "x86_64-unknown-none"
    common = ("build", "--release", "--locked", "--target")
    cargo(*common, loader_target, "-p", "vantheor-bootloader", "--bin", "vantheor-bootloader")
    flags = ("--features", feature) if feature else ()
    cargo(*common, kernel_target, "-p", "vantheor-kernel", *flags)

    loader = (CARGO_TARGET / loader_target / "release" / "vantheor-bootloader.efi").read_bytes()
    kernel = (CARGO_TARGET / kernel_target / "release" / "vantheor-kernel").read_bytes()
    destination = {None: IMAGE, "qemu-test-exit": TEST_IMAGE, "exception-probe": PROBE_IMAGE}[feature]
    write_image(destination, loader, kernel)
    # Keep both artifacts available even when Cargo reuses the kernel output path for the test build.
    if not feature:
        (BUILD / "BOOTX64.EFI").write_bytes(loader)
        (BUILD / "KERNEL.ELF").write_bytes(kernel)
    print(f"Built {destination}", flush=True)
    return loader, kernel


RELEASE_SCHEMA = "vantheor-release/1"


def release(version: str) -> Path:
    """Builds a versioned release image plus a SHA-256 digest manifest."""
    if re.fullmatch(r"\d+(\.\d+){0,3}", version) is None:
        raise ValueError("release version must be dotted numeric, e.g. 0.8.0")
    loader, kernel = build()
    output = BUILD / "release" / version
    output.mkdir(parents=True, exist_ok=True)
    sources = (("BOOTX64.EFI", loader), ("KERNEL.ELF", kernel), ("vantheor.img", IMAGE.read_bytes()))
    artifacts = []
    for name, data in sources:
        (output / name).write_bytes(data)
        artifacts.append({
            "name": name,
            "file": name,
            "sha256": hashlib.sha256(data).hexdigest(),
            "size": len(data),
        })
    rustc = subprocess.run(["rustc", "--version"], capture_output=True, text=True, check=True).stdout.strip()
    manifest = {
        "schema": RELEASE_SCHEMA,
        "version": version,
        "created_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "rustc": rustc,
        "targets": {"bootloader": "x86_64-unknown-uefi", "kernel": "x86_64-unknown-none"},
        "artifacts": artifacts,
    }
    manifest_path = output / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    verify_release(output)
    print(f"VANTHEOR release: manifest {manifest_path} version={version} artifacts={len(artifacts)}", flush=True)
    return output


def verify_release(directory: Path) -> dict:
    """Re-reads a release directory and confirms every recorded digest."""
    manifest_path = directory / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != RELEASE_SCHEMA:
        raise ValueError("release manifest schema mismatch")
    artifacts = manifest.get("artifacts", [])
    if not artifacts:
        raise ValueError("release manifest lists no artifacts")
    for artifact in artifacts:
        path = directory / artifact["file"]
        if not path.is_file():
            raise ValueError(f"release artifact missing: {artifact['file']}")
        data = path.read_bytes()
        if len(data) != artifact["size"]:
            raise ValueError(f"release artifact size mismatch: {artifact['file']}")
        if hashlib.sha256(data).hexdigest() != artifact["sha256"]:
            raise ValueError(f"release artifact digest mismatch: {artifact['file']}")
        print(f"VANTHEOR release: artifact {artifact['file']} sha256={artifact['sha256']}", flush=True)
    print(f"VANTHEOR release: manifest verified artifacts={len(artifacts)}", flush=True)
    return manifest


@dataclass(frozen=True)
class Firmware:
    qemu: Path
    code: Path
    variables: Path


def discover_firmware() -> Firmware:
    local_qemu = TOOLS / "qemu-msys2/bin/qemu-system-x86_64.exe"
    qemu_path = os.environ.get("VANTHEOR_QEMU")
    if not qemu_path:
        qemu_path = str(local_qemu) if os.name == "nt" and local_qemu.is_file() else shutil.which("qemu-system-x86_64")
    if qemu_path is None and os.name == "nt":
        installed = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "qemu/qemu-system-x86_64.exe"
        if installed.is_file():
            qemu_path = str(installed)
    if not qemu_path or not (qemu := Path(qemu_path).resolve()).is_file():
        raise ValueError("QEMU x86-64 not found. Set VANTHEOR_QEMU to the executable path or add it to PATH.")

    explicit_code = os.environ.get("VANTHEOR_OVMF_CODE")
    explicit_variables = os.environ.get("VANTHEOR_OVMF_VARS")
    if explicit_code or explicit_variables:
        if not explicit_code or not explicit_variables:
            raise ValueError("Set both VANTHEOR_OVMF_CODE and VANTHEOR_OVMF_VARS for the matching firmware pair.")
        code, variables = Path(explicit_code).resolve(), Path(explicit_variables).resolve()
        if not code.is_file() or not variables.is_file():
            raise ValueError("VANTHEOR_OVMF_CODE and VANTHEOR_OVMF_VARS must name existing files.")
        return Firmware(qemu, code, variables)

    name_pairs = (("edk2-x86_64-code.fd", "edk2-i386-vars.fd"),
                  ("OVMF_CODE_4M.fd", "OVMF_VARS_4M.fd"), ("OVMF_CODE.fd", "OVMF_VARS.fd"),
                  ("OVMF_CODE.4m.fd", "OVMF_VARS.4m.fd"))
    directories = [qemu.parent, qemu.parent / "share", qemu.parent / "share/qemu",
                   qemu.parent.parent / "share/qemu", Path("/usr/share/OVMF"), Path("/usr/share/edk2/x64")]
    for directory in directories:
        for code_name, variables_name in name_pairs:
            code, variables = directory / code_name, directory / variables_name
            if code.is_file() and variables.is_file():
                return Firmware(qemu, code, variables)
    raise ValueError("OVMF firmware pair not found. Set VANTHEOR_OVMF_CODE and VANTHEOR_OVMF_VARS.")


def qemu_command(firmware: Firmware, directory: Path, image: Path,
                 serial: str, test_exit: bool = False, monitor: str = "none",
                 data_image: Path | None = None,
                 usb: bool = False,
                 network: bool = False, gpu: bool = False, gpu_gl: bool = False,
                 audio: bool = False, hda: bool = False, hda_backend: str = "wav",
                 host_forward: int | None = None, host_forward_guest: int = 2323,
                 reboot: bool = False,
                 smp: int = 1, nvme: bool = False) -> list[str]:
    shutil.copyfile(firmware.code, directory / "CODE.fd")
    shutil.copyfile(firmware.variables, directory / "VARS.fd")
    # Use a private copy and ASCII guest file names for file backends on Windows.
    # QEMU's snapshot backend can reject non-ASCII paths when creating its overlay.
    shutil.copyfile(image, directory / "disk.img")
    machine = "q35,accel=tcg,i8042=off" if usb else "q35,accel=tcg"
    command = [str(firmware.qemu), "-machine", machine, "-m", "256M",
               # The default qemu64 model has no RDRAND, so the kernel's entropy
               # pool would only ever see cycle-counter jitter. Adding the flag
               # makes the hardware source real instead of hypothetical.
               "-cpu", "qemu64,+rdrand",
               "-smp", str(smp),
               "-display", "none", "-serial", serial, "-monitor", monitor, "-nic", "none",
               "-boot", "order=c",
               "-drive", "if=pflash,unit=0,format=raw,readonly=on,file=CODE.fd",
               "-drive", "if=pflash,unit=1,format=raw,file=VARS.fd",
               "-drive", "if=virtio,format=raw,file=disk.img"]
    if not reboot:
        # Every normal scenario wants a failing guest to stop, not reboot-loop.
        command += ["-no-reboot"]
    if usb:
        # A machine with no PS/2 controller: the only keyboard is a real USB HID
        # device behind the xHCI controller, so every keystroke comes over USB.
        command += ["-device", "qemu-xhci", "-device", "usb-kbd"]
    if network:
        # A real e1000 NIC on QEMU's user-mode network; SLIRP answers ARP for the
        # virtual gateway, so a request/reply pair proves both ring directions.
        netdev = "user,id=n0"
        if host_forward is not None:
            # The host forwards a local TCP port to the guest listener, so the
            # kernel's TCP state machine is driven by a real peer connection.
            netdev += f",hostfwd=tcp:127.0.0.1:{host_forward}-:{host_forward_guest}"
        command += ["-device", "e1000,netdev=n0", "-netdev", netdev]
    if gpu:
        # A virtio-gpu card: a second VGA-class device the kernel can talk to
        # through its own control queue instead of only the firmware's GOP.
        # The GL variant adds virglrenderer 3D commands and needs a display
        # backend with OpenGL; egl-headless provides one without a window.
        if gpu_gl:
            command[command.index("-display") + 1] = "egl-headless,gl=on"
            command += ["-vga", "none", "-device", "virtio-vga-gl"]
        else:
            command += ["-vga", "none", "-device", "virtio-vga"]
    if audio:
        # An AC'97 codec whose playback goes to a WAV file, so the samples the
        # guest plays can be inspected on the host.
        command += ["-audiodev", "wav,id=snd0,path=audio.wav",
                    "-device", "AC97,audiodev=snd0"]
    if hda:
        # The same wave backend behind an Intel HDA controller and codec, so the
        # driver sees the register window and codec verbs a real controller has.
        # `none` advertises an input path, which the wav backend does not, so the
        # capture scenario swaps the backend to prove the input DMA engine.
        backend = "wav,id=snd1,path=audio.wav" if hda_backend == "wav" else f"{hda_backend},id=snd1"
        command += ["-audiodev", backend,
                    "-device", "intel-hda", "-device", "hda-duplex,audiodev=snd1"]
    if data_image is not None:
        # A second disk the kernel owns: blank on first boot. By default it hangs
        # off the q35 AHCI controller; with `nvme` it is a namespace of a real
        # NVMe controller instead, so the kernel drives its own queue pairs.
        shutil.copyfile(data_image, directory / "data.img")
        if nvme:
            command += ["-drive", "if=none,id=vhdata,format=raw,file=data.img",
                        "-device", "nvme,drive=vhdata,serial=vantheor"]
        else:
            command += ["-drive", "if=none,id=vhdata,format=raw,file=data.img",
                        "-device", "ide-hd,drive=vhdata,bus=ide.2"]
    for data_directory in (firmware.qemu.parent / "share", firmware.qemu.parent.parent / "share/qemu"):
        if (data_directory / "kvmvapic.bin").is_file():
            try:
                option_rom_path = Path(os.path.relpath(data_directory, directory))
            except ValueError:  # Windows binaries may be installed on a separate drive.
                option_rom_path = data_directory
            command += ["-L", option_rom_path.as_posix()]
            break
    if test_exit:
        command += ["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"]
    return command


def stop(process: subprocess.Popen) -> None:
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def test_vm(firmware: Firmware, image: Path, name: str, timeout: float,
            expected: tuple[str, ...], *, test_exit: bool = False, rejected: bool = False,
            kernel: bool = True) -> None:
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        serial = f"file:../{log_path.name}"
        command = qemu_command(firmware, directory, image, serial, test_exit)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout
                if test_exit:
                    code = process.wait(timeout=timeout)
                    if code != QEMU_SUCCESS:
                        raise ValueError(f"expected QEMU status {QEMU_SUCCESS}, got {code}")
                else:
                    while True:
                        if process.poll() is not None:
                            raise ValueError(f"QEMU quit before the final marker, status {process.returncode}")
                        if log_path.exists() and expected[-1] in log_path.read_text(errors="replace"):
                            time.sleep(0.3)
                            if process.poll() is not None:
                                raise ValueError(f"QEMU quit immediately after the marker, status {process.returncode}")
                            break
                        if time.monotonic() >= deadline:
                            raise ValueError(f"timed out waiting for {expected[-1]!r}")
                        time.sleep(0.05)
            except (ValueError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, expected, rejected=rejected, kernel=kernel)
    print(f"PASS {name} -> {log_path}", flush=True)


def check_serial(log_path: Path, expected: tuple[str, ...], *, rejected: bool = False,
                 kernel: bool = True) -> None:
    name = log_path.stem
    actual = log_path.read_text(encoding="ascii", errors="replace") if log_path.exists() else ""
    position = 0
    for marker in expected:
        location = actual.find(marker, position)
        if location < 0:
            raise ValueError(f"{name}: missing or unordered marker {marker!r}; see {log_path}")
        position = location + len(marker)
    if rejected:
        if any(marker in actual for marker in (ELF_LOADED, BOOT_SERVICES_EXITED, KERNEL_START)):
            raise ValueError(f"{name}: rejected image advanced past validation; see {log_path}")
    else:
        if "VANTHEOR kernel: error" in actual or "VANTHEOR kernel: panic" in actual or "VANTHEOR loader: error" in actual:
            raise ValueError(f"{name}: unexpected boot error; see {log_path}")
        if kernel and not re.search(r"VANTHEOR kernel: boot ABI v3 map descriptors=[1-9]\d* conventional pages=[1-9]\d*", actual):
            raise ValueError(f"{name}: missing positive UEFI memory map counts; see {log_path}")


def check_persistence(actual: str, log_path: Path, expected: tuple[str, ...], *,
                      formatted: bool) -> None:
    for marker in expected:
        if marker not in actual:
            raise ValueError(f"{log_path.stem}: missing persistence marker {marker!r}; see {log_path}")
    if not formatted and "VANTHEOR persist: formatted" in actual:
        raise ValueError(f"{log_path.stem}: data disk was reformatted on a later boot; see {log_path}")


def verify_attestation(actual: str, label: str) -> None:
    """Recomputes the boot ledger's SHA-256 chain and confirms the printed head.

    The kernel prints every retained audit event in insertion order, then folds
    each canonical record (``seq|kind|subject|object|status|tick\\n``) into a
    rolling hash that starts at 32 zero bytes. Rebuilding the same chain here
    proves the ledger an offline reader sees is exactly what the kernel emitted.
    """
    events = re.findall(
        r"^VANTHEOR audit: event seq=(\d+) kind=(\S+) subject=(\S+) object=(\S+) status=(\S+) tick=(\d+)$",
        actual, re.MULTILINE)
    head = re.search(r"^VANTHEOR attest: records=(\d+) head=([0-9a-f]{64})$", actual, re.MULTILINE)
    ledger = re.search(r"^VANTHEOR release: ledger schema=(\S+) sha256=([0-9a-f]{64})$", actual, re.MULTILINE)
    if not ledger:
        raise ValueError(f"{label}: missing ledger schema binding")
    if ledger[1] != "vantheor-audit/1" or ledger[2] != hashlib.sha256(ledger[1].encode("ascii")).hexdigest():
        raise ValueError(f"{label}: ledger schema is not bound to its printed digest")
    if not head:
        raise ValueError(f"{label}: missing or malformed attestation head")
    if not events:
        raise ValueError(f"{label}: attestation chain is empty")
    if int(head[1]) != len(events):
        raise ValueError(f"{label}: attestation records {head[1]} != printed events {len(events)}")
    chain = bytes(32)
    for seq, kind, subject, item, status, tick in events:
        record = f"{seq}|{kind}|{subject}|{item}|{status}|{tick}\n".encode("ascii")
        chain = hashlib.sha256(chain + record).digest()
    if chain.hex() != head[2]:
        raise ValueError(f"{label}: attestation head does not match recomputed chain")
    print(f"PASS {label} attestation events={len(events)} head={head[2]}", flush=True)


def host_tests() -> None:
    host = os.environ.get("VANTHEOR_HOST_TARGET")
    host_flags = ("--target", host) if host else ()
    cargo("test", "--locked", "--lib", "-p", "vantheor-account", "-p", "vantheor-boot-protocol", "-p", "vantheor-bootloader", "-p", "vantheor-browser", "-p", "vantheor-memory",
          "-p", "vantheor-memory", "-p", "vantheor-ota",
          "-p", "vantheor-package", "-p", "vantheor-vfs", "-p", "vantheor-ipc", "-p", "vantheor-linux-abi", "-p", "vantheor-win-abi", "-p", "vantheor-hw-abi",
          "-p", "vantheor-integrity", "-p", "vantheor-fs", "-p", "vantheor-ed25519", "-p", "vantheor-pqsign", "-p", "vantheor-compositor", "-p", "vantheor-yaoyan", "-p", "vantheor-editor", "-p", "vantheor-service", "-p", "vantheor-runqueue",
          "-p", "vantheor-ime", "-p", "vantheor-tls", "-p", "vantheor-vasm", "-p", "vantheor-vacc", "-p", "vantheor-hal",
          "-p", "vantheor-shellcmd", "-p", "vantheor-theme", "-p", "vantheor-otadiff", "-p", "vantheor-dns", "-p", "vantheor-cap",
          "-p", "vantheor-x509", "-p", "vantheor-entropy", "-p", "vantheor-http", "-p", "vantheor-uthread", "-p", "vantheor-js", "-p", "vantheor-tpm", *host_flags)
    subprocess.run([sys.executable, "-m", "unittest", "discover", "-s", "tests", "-v"], cwd=ROOT, check=True)


def selfhost_test() -> None:
    """Builds `yaoc` and verifies the Yaoyan self-hosting fixed point."""
    host = os.environ.get("VANTHEOR_HOST_TARGET")
    host_flags = ("--target", host) if host else ()
    cargo("build", "--locked", "-p", "vantheor-yaoc", *host_flags)
    directory = CARGO_TARGET / (host or "") / "debug"
    binary = directory / ("yaoc.exe" if os.name == "nt" else "yaoc")
    completed = subprocess.run(
        [str(binary), "自举", "lang/selfhost/compiler.爻文", "lang/examples/words.爻文"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=True,
    )
    output = completed.stdout + completed.stderr
    fixed = [line for line in output.splitlines() if "固定点成立" in line]
    if not fixed:
        raise ValueError("Yaoyan bootstrap did not report a fixed point")
    if "输出 7 行，与宿主编译结果一致" not in output:
        raise ValueError("Yaoyan bootstrap sample output differs from the host compiler")
    print(f"PASS selfhost {fixed[0].strip()}", flush=True)


def native_test(firmware: Firmware, loader: bytes, timeout: float) -> None:
    """Compiles a Yaoyan program to machine code and boots it through the loader.

    The image is written by `yaoc 原生`: Yaoyan source becomes x86-64 machine code
    inside an ELF64 executable, so the program the VM could interpret now runs
    directly on the CPU, with no interpreter and no Rust kernel below it.
    """
    host = os.environ.get("VANTHEOR_HOST_TARGET")
    host_flags = ("--target", host) if host else ()
    cargo("build", "--locked", "-p", "vantheor-yaoc", *host_flags)
    binary = CARGO_TARGET / (host or "") / "debug" / ("yaoc.exe" if os.name == "nt" else "yaoc")
    native = BUILD / "yaoyan-native.爻像"
    subprocess.run([str(binary), "原生", "lang/examples/原生.爻文", str(native)], cwd=ROOT, check=True)
    image = BUILD / "yaoyan-native.img"
    write_image(image, loader, native.read_bytes())
    test_vm(firmware, image, "boot-yaoyan-native", timeout,
            (LOADER_START, ELF_LOADED, BOOT_SERVICES_EXITED, "YY-NATIVE\n7"), test_exit=True, kernel=False)


def wait_for_marker(log_path: Path, marker: str, process: subprocess.Popen,
                    deadline: float, name: str) -> None:
    while True:
        if process.poll() is not None:
            raise ValueError(f"{name}: QEMU quit before {marker!r}, status {process.returncode}")
        if log_path.exists() and marker in log_path.read_text(errors="replace"):
            return
        if time.monotonic() >= deadline:
            raise ValueError(f"{name}: timed out waiting for {marker!r}")
        time.sleep(0.05)


def type_keys(monitor: socket.socket, text: str, delay: float = 0.09) -> None:
    """Presses `text` one key at a time through the QEMU monitor."""
    # QEMU spells non-alphanumeric keys by name rather than by the character.
    names = {" ": "spc", "/": "slash", "-": "minus", "=": "equal", ".": "dot",
             ",": "comma", ";": "semicolon", "'": "apostrophe", ":": "shift-semicolon",
             "_": "shift-minus", ">": "shift-dot", "<": "shift-comma",
             "|": "shift-backslash"}
    for character in text:
        key = names.get(character, character)
        # QEMU spells shifted letters as `shift-<lower>`; a bare uppercase name
        # is not a key, so the capital letters of a password need the modifier.
        if character.isalpha() and character.isupper():
            key = f"shift-{character.lower()}"
        monitor.sendall(f"sendkey {key}\n".encode("ascii"))
        time.sleep(delay)


def shell_test(firmware: Firmware, timeout: float) -> None:
    """Types POSIX, CMD, PowerShell and native spellings into one terminal."""
    name = "boot-shell"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    script = ("ls", "dir", "cat /etc/motd", "type /etc/motd", "ls -l", "dir /w",
              "ver", ":ming", ":lie", "dir /q", "cls", "theme", "theme", "nice")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    # Repeated spellings (two `theme` toggles) need a per-command
                    # count so the marker wait cannot return on the earlier line.
                    seen: dict[str, int] = {}
                    for line_command in script:
                        type_keys(monitor, line_command)
                        monitor.sendall(b"sendkey ret\n")
                        seen[line_command] = seen.get(line_command, 0) + 1
                        wait_for_count(log_path,
                                       f'VANTHEOR session: command="{line_command}"',
                                       seen[line_command], process, deadline, name)
                    # Both priority-demo processes must reach the CPU before the
                    # session is told to quit, so their start lines reach the log.
                    wait_for_marker(log_path, "name=nice-low", process, deadline, name)
                    wait_for_marker(log_path, "name=nice-high", process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    replies = dict(re.findall(r'^VANTHEOR session: command="([^"]*)" reply="([^"]*)"',
                              actual, re.MULTILINE))
    missing = [line_command for line_command in script if line_command not in replies]
    if missing:
        raise ValueError(f"{name}: the session never ran {missing}; see {log_path}")
    if not replies["ls"]:
        raise ValueError(f"{name}: ls produced no listing; see {log_path}")
    if replies["dir"] != replies["ls"]:
        raise ValueError(f"{name}: dir and ls disagree ({replies['dir']!r} vs {replies['ls']!r})")
    if replies["type /etc/motd"] != replies["cat /etc/motd"]:
        raise ValueError(f"{name}: type and cat disagree; see {log_path}")
    if replies["ver"] != "VANTHEOR 0.8 X86_64" or replies[":ming"] != replies["ver"]:
        raise ValueError(f"{name}: ver/:ming did not resolve to uname; see {log_path}")
    if replies[":lie"] != replies["ls"]:
        raise ValueError(f"{name}: the native listing spelling failed; see {log_path}")
    if replies["ls -l"] == replies["ls"]:
        raise ValueError(f"{name}: -l did not change the listing; see {log_path}")
    if replies["dir /w"] != replies["ls -l"]:
        raise ValueError(f"{name}: the CMD /w switch did not translate to -l; see {log_path}")
    if replies["dir /q"] != "FLAG NOT IMPLEMENTED":
        raise ValueError(f"{name}: an unimplemented switch was accepted; see {log_path}")
    if replies["cls"]:
        raise ValueError(f"{name}: cls answered with output; see {log_path}")
    # Two toggles must walk the desktop through light and back to dark, which
    # proves the palette is a runtime switch and not a boot-time constant.
    exchanges = re.findall(r'^VANTHEOR session: command="([^"]*)" reply="([^"]*)" .* theme=(\w+)$',
                           actual, re.MULTILINE)
    themes = [(reply, state) for line_command, reply, state in exchanges
              if line_command == "theme"]
    if themes != [("THEME LIGHT", "LIGHT"), ("THEME DARK", "DARK")]:
        raise ValueError(f"{name}: theme toggled {themes!r}; see {log_path}")
    traces = set(re.findall(r"^VANTHEOR cli: (\S+) (\S+)->(\S+)$", actual, re.MULTILINE))
    expected = {("cmd", "dir", "ls"), ("cmd", "type", "cat"), ("cmd", "ver", "uname"),
                ("native", ":ming", "uname"), ("native", ":lie", "ls"), ("cmd", "cls", "clear")}
    if not expected.issubset(traces):
        raise ValueError(f"{name}: missing shell traces {expected - traces}; see {log_path}")
    # Process priority: the low-weight copy was queued first, so only the weight
    # can explain the high-weight copy starting first. The echoed syscall line
    # also proves ring 3 reached SYS_SET_NICE with the inherited weight.
    nice = re.search(r'^VANTHEOR session: command="nice" reply="NICE LOW=(\d+) HIGH=(\d+)"',
                     actual, re.MULTILINE)
    if not nice:
        raise ValueError(f"{name}: the nice command did not queue both weights; see {log_path}")
    low_pid, high_pid = nice[1], nice[2]
    try:
        low_start = actual.index(f"VANTHEOR proc: start pid={low_pid} name=nice-low")
        high_start = actual.index(f"VANTHEOR proc: start pid={high_pid} name=nice-high")
    except ValueError as error:
        raise ValueError(f"{name}: a priority demo process never started; see {log_path}") from error
    if high_start > low_start:
        raise ValueError(f"{name}: the higher weight did not start first; see {log_path}")
    if f"VANTHEOR proc: nice pid={high_pid} old=3 new=1" not in actual:
        raise ValueError(f"{name}: the high-weight process did not inherit its weight; see {log_path}")
    print(f"PASS {name} -> {log_path} spellings={len(script)} traces={len(traces)} "
          f"themes={'->'.join(state for _, state in themes)} "
          f"nice=high-first({high_pid} before {low_pid})", flush=True)


def interactive_test(firmware: Firmware, timeout: float) -> None:
    """Types into the live session through real PS/2 interrupts."""
    name = "boot-interactive"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "free")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="free"', process,
                                    deadline, name)
                    monitor.sendall(b"mouse_move 40 30\n")
                    time.sleep(0.4)
                    type_keys(monitor, "ls")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="ls"', process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    lines = re.findall(
        r'^VANTHEOR session: command="([^"]*)" reply="([^"]*)" commands=(\d+) events=(\d+) '
        r'frames=(\d+) key_irqs=(\d+) mouse_irqs=(\d+) pointer=(-?\d+),(-?\d+)(?: theme=\w+)?$',
        actual, re.MULTILINE)
    if len(lines) < 2:
        raise ValueError(f"{name}: the session did not execute both typed commands; see {log_path}")
    first, second = lines[0], lines[1]
    if first[0] != "free" or second[0] != "ls":
        raise ValueError(f"{name}: typed commands did not arrive intact ({first[0]!r}, {second[0]!r})")
    if int(second[5]) <= 0:
        raise ValueError(f"{name}: IRQ1 never fired for real keystrokes; see {log_path}")
    if int(second[6]) <= 0:
        raise ValueError(f"{name}: IRQ12 never fired for the PS/2 mouse; see {log_path}")
    if (int(first[7]), int(first[8])) == (int(second[7]), int(second[8])):
        raise ValueError(f"{name}: the mouse did not move the pointer; see {log_path}")
    if not first[1] or not second[1]:
        raise ValueError(f"{name}: a typed command produced no response; see {log_path}")
    if int(second[2]) < 2 or int(second[3]) < 8:
        raise ValueError(f"{name}: session counters did not advance; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def pointer_frames_test(firmware: Firmware, timeout: float) -> None:
    """Proves pointer motion repaints damage instead of whole frames.

    A frame is composed straight into the scanout buffer, so re-composing the
    desktop for every mouse report is what made the screen flicker: the report
    rate is far above the time a frame takes. The test types `free`, moves the
    pointer twenty times, then types `ls`; the frame counter between the two
    commands may only grow by the three keystrokes of `ls` plus Enter.
    """
    name = "boot-pointer-frames"
    moves = 20
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "free")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="free"', process,
                                    deadline, name)
                    for _ in range(moves):
                        monitor.sendall(b"mouse_move 6 4\n")
                        time.sleep(0.05)
                    time.sleep(0.4)
                    type_keys(monitor, "ls")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="ls"', process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    lines = re.findall(
        r'^VANTHEOR session: command="([^"]*)" reply="([^"]*)" commands=(\d+) events=(\d+) '
        r'frames=(\d+) key_irqs=(\d+) mouse_irqs=(\d+) pointer=(-?\d+),(-?\d+)(?: theme=\w+)?$',
        actual, re.MULTILINE)
    if len(lines) < 2:
        raise ValueError(f"{name}: the session did not run both commands; see {log_path}")
    first, second = lines[0], lines[1]
    if (int(first[7]), int(first[8])) == (int(second[7]), int(second[8])):
        raise ValueError(f"{name}: the pointer did not move; see {log_path}")
    if int(second[6]) <= int(first[6]):
        raise ValueError(f"{name}: IRQ12 never fired for the motion reports; see {log_path}")
    # `ls` plus Enter is three key events; motion must not add a frame on top.
    grown = int(second[4]) - int(first[4])
    if grown > 8:
        raise ValueError(f"{name}: {moves} motion reports cost {grown} full frames; "
                         f"see {log_path}")
    print(f"PASS {name} -> {log_path} moves={moves} frames={grown}", flush=True)


def usb_test(firmware: Firmware, timeout: float) -> None:
    """Types into the session through a real USB HID keyboard on xHCI."""
    name = "boot-usb"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", usb=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "free")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="free"', process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, (
        "VANTHEOR hw: xhci bar=0x",
        "VANTHEOR usb: port=",
        "VANTHEOR usb: device slot=1 vid=0x",
        "VANTHEOR usb: interface=0 protocol=1 endpoint=0x81",
        "VANTHEOR usb: hid ready slot=1 kind=keyboard",
        "VANTHEOR input: i8042 status=0xff online=false",
        "VANTHEOR input: irq unavailable reason=i8042 offline",
        "VANTHEOR session: ready",
        "VANTHEOR usb: key usage=",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    lines = re.findall(
        r'^VANTHEOR session: command="([^"]*)" reply="([^"]*)" commands=(\d+) events=(\d+) '
        r'frames=(\d+) key_irqs=(\d+) mouse_irqs=(\d+) pointer=(-?\d+),(-?\d+)(?: theme=\w+)?$',
        actual, re.MULTILINE)
    if len(lines) != 1 or lines[0][0] != "free":
        raise ValueError(f"{name}: the USB keyboard did not type the command; see {log_path}")
    keys = len(re.findall(r"^VANTHEOR usb: key usage=", actual, re.MULTILINE))
    if keys < 5:
        raise ValueError(f"{name}: only {keys} HID key reports arrived; see {log_path}")
    if int(lines[0][5]) != 0:
        raise ValueError(f"{name}: IRQ1 fired although the PS/2 controller is absent; see {log_path}")
    if not lines[0][1]:
        raise ValueError(f"{name}: the typed command produced no response; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def ime_test(firmware: Firmware, timeout: float) -> None:
    """Toggles the pinyin input method and types a Chinese command name."""
    name = "boot-ime"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    monitor.sendall(b"sendkey ctrl-spc\n")
                    wait_for_marker(log_path, 'VANTHEOR ime: active=1 text=""', process, deadline, name)
                    type_keys(monitor, "lie")
                    wait_for_marker(log_path, 'VANTHEOR ime: active=1 text="lie"', process, deadline, name)
                    # The first candidate for "lie" is 列, the shell's listing verb.
                    monitor.sendall(b"sendkey 1\n")
                    wait_for_marker(log_path, "toggles=1 commits=1", process, deadline, name)
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="列"', process, deadline, name)
                    monitor.sendall(b"sendkey ctrl-spc\n")
                    wait_for_marker(log_path, "VANTHEOR ime: active=0", process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="utf-8", errors="replace")
    compose = re.search(r'^VANTHEOR ime: active=1 text="lie" candidates=(\d+) page=(\d+)/(\d+) '
                        r'first=(\S+)', actual, re.MULTILINE)
    if not compose:
        raise ValueError(f"{name}: the composition line is missing; see {log_path}")
    if int(compose[1]) < 1:
        raise ValueError(f"{name}: \"lie\" offered no candidates; see {log_path}")
    if compose[4] != "列":
        raise ValueError(f"{name}: the first candidate for \"lie\" was {compose[4]!r}; see {log_path}")
    commit = re.search(r'^VANTHEOR ime: active=1 text="" candidates=0 .*commits=1$', actual,
                       re.MULTILINE)
    if not commit:
        raise ValueError(f"{name}: the commit was not logged; see {log_path}")
    replies = dict(re.findall(r'^VANTHEOR session: command="([^"]*)" reply="([^"]*)"',
                              actual, re.MULTILINE))
    if not replies.get("列"):
        raise ValueError(f"{name}: the Chinese command produced no reply; see {log_path}")
    print(f"PASS {name} -> {log_path} pinyin=lie candidates={int(compose[1])} "
          f"page={compose[2]}/{compose[3]} first={compose[4]} command=列", flush=True)


def toolchain_test(firmware: Firmware, timeout: float) -> None:
    """Runs the program the in-repo C toolchain built into the kernel."""
    name = "boot-toolchain"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "toolchain")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR toolchain: hello from C", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    image = re.search(r"^VANTHEOR toolchain: image bytes=(\d+) measured=(\d+) functions=(\d+) "
                      r"strings=(\d+) entry=main compiler=vacc assembler=vasm linker=vld$",
                      actual, re.MULTILINE)
    if not image:
        raise ValueError(f"{name}: the toolchain image line is missing; see {log_path}")
    if image[1] != image[2]:
        raise ValueError(f"{name}: the measured size {image[2]} differs from the image "
                         f"size {image[1]}; see {log_path}")
    if int(image[3]) < 2 or int(image[4]) < 2:
        raise ValueError(f"{name}: the compiler reported {image[3]} functions and "
                         f"{image[4]} strings; see {log_path}")
    if "VANTHEOR toolchain: loop sum=55" not in actual:
        raise ValueError(f"{name}: the compiled loop produced no output; see {log_path}")
    queued = re.search(r"^VANTHEOR toolchain: queued pid=(\d+) name=c-demo$", actual,
                       re.MULTILINE)
    if not queued:
        raise ValueError(f"{name}: the compiled program was not queued; see {log_path}")
    if f"VANTHEOR proc: exit pid={queued[1]} status=0" not in actual:
        raise ValueError(f"{name}: pid {queued[1]} did not exit with status 0; see {log_path}")
    print(f"PASS {name} -> {log_path} bytes={image[1]} functions={image[3]} "
          f"strings={image[4]} output=\"hello from C\" loop=55 exit=0", flush=True)


def volume_test(firmware: Firmware, timeout: float) -> None:
    """Writes a file from the live session, reboots, and reads it back."""
    data_image = BUILD / "volume-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    replies: list[tuple[str, str]] = []
    for boot in (1, 2):
        name = f"boot-volume-{boot}"
        log_path = BUILD / f"{name}.serial.log"
        qemu_log_path = BUILD / f"{name}.qemu.log"
        log_path.unlink(missing_ok=True)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 2
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        type_keys(monitor, "save note hello")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path, 'VANTHEOR session: command="save note hello"',
                                        process, deadline, name)
                        type_keys(monitor, "cat note")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path, 'VANTHEOR session: command="cat note"',
                                        process, deadline, name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)

        actual = log_path.read_text(encoding="ascii", errors="replace")
        volume = re.search(r"^VANTHEOR volume: mounted=(\d+) loaded=(\d+) seeded=(\d+) nodes=(\d+) "
                           r"signed=(\d+) verified=(\d+) rejected=(\d+)$",
                           actual, re.MULTILINE)
        saved = re.search(r'^VANTHEOR session: command="save note hello" reply="([^"]*)"',
                          actual, re.MULTILINE)
        readback = re.search(r'^VANTHEOR session: command="cat note" reply="([^"]*)"',
                             actual, re.MULTILINE)
        if not volume or volume[1] != "1":
            raise ValueError(f"{name}: the data volume was not mounted; see {log_path}")
        if not saved or not readback:
            raise ValueError(f"{name}: the save/cat commands did not reach the terminal; see {log_path}")
        replies.append((saved[1], readback[1]))

        # The volume keeps an absolute path per file, so the boot state lives in
        # /boot and the installed programs in /apps instead of a flat name.
        for path, signed in (("/boot/state", 0), ("/apps/worker", 1)):
            entry = re.search(
                rf'^VANTHEOR volume: file path="{re.escape(path)}" bytes=(\d+) lba=(\d+) signed=(\d+)$',
                actual, re.MULTILINE)
            if not entry or int(entry[3]) != signed:
                raise ValueError(f"{name}: the volume did not report {path} signed={signed}; see {log_path}")
        if int(volume[5]) != 12 or int(volume[6]) != 12 or int(volume[7]) != 0:
            raise ValueError(f"{name}: installed payload was not signature-verified: {volume.groups()}; see {log_path}")
        # Every trusted payload must also match the digest list inside the
        # post-quantum signed manifest, not just its on-disk Ed25519 signature.
        anchored = re.search(r"^VANTHEOR volume: pq anchors=(\d+) source=release-certificate$",
                             actual, re.MULTILINE)
        if not anchored or int(anchored[1]) != 12:
            raise ValueError(f"{name}: payload digests were not anchored in the signed manifest; see {log_path}")

        if boot == 1:
            # Four Yaoyan sources plus the eight native programs are installed
            # once; only the text files are small enough to mirror into ramfs.
            if int(volume[3]) != 12:
                raise ValueError(f"{name}: the shipped samples and programs were not installed to disk; see {log_path}")
            if int(volume[2]) != 4:
                raise ValueError(f"{name}: first boot did not read back what it installed; see {log_path}")
            if "DISK=YES" not in saved[1]:
                raise ValueError(f"{name}: the save command did not report a disk write: {saved[1]!r}")
        else:
            if "VANTHEOR persist: formatted" in actual:
                raise ValueError(f"{name}: the volume was reformatted on the second boot; see {log_path}")
            if volume[3] != "0":
                raise ValueError(f"{name}: the volume was seeded twice; see {log_path}")
            if int(volume[2]) < 5:
                raise ValueError(f"{name}: the saved file was not restored from disk; see {log_path}")
            if readback[1] != "hello":
                raise ValueError(f"{name}: the restored file lost its contents: {readback[1]!r}")
    if replies[0] != replies[1]:
        raise ValueError("boot-volume: the disk write changed across the restart")
    print(f"PASS boot-volume -> {BUILD / 'boot-volume-2.serial.log'}", flush=True)


OTA_BOOT1 = (
    "VANTHEOR ota: journal floor=1 pending=none tries=0 source=default",
    "VANTHEOR ota: rollback generation=3 attempts=2 state=rolled-back",
    "VANTHEOR recovery: reason=attempt-limit generation=3 restored=1 files=2 verified=2",
    "VANTHEOR ota: boot state=idle floor=1",
    "VANTHEOR ota: reject reason=unsigned generation=2",
    "VANTHEOR ota: reject reason=bad-signature generation=2",
    "VANTHEOR ota: reject generation=1 reason=anti-rollback",
    "VANTHEOR ota: apply generation=2 files=2 verified=2",
    "VANTHEOR ota: staged generation=2 slot=B journal=saved",
    "VANTHEOR ota: summary floor=1 pending=yes staged=1 confirmed=0 rollbacks=0 rejections=3",
)
OTA_BOOT2 = (
    "VANTHEOR persist: state boots=2 slot=B pending=B result=pending",
    "VANTHEOR ota: journal floor=1 pending=2 tries=0 source=volume",
    "VANTHEOR ota: boot generation=2 attempt=1 state=pending",
    "VANTHEOR ota: confirmed generation=2 floor=2 journal=saved",
    "VANTHEOR ota: summary floor=2 pending=none staged=0 confirmed=1 rollbacks=0 rejections=0",
)


def ota_test(firmware: Firmware, timeout: float) -> None:
    """Stages a signed update, reboots from the other slot, and confirms it."""
    data_image = BUILD / "ota-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    for boot, expected in ((1, OTA_BOOT1), (2, OTA_BOOT2)):
        name = f"boot-ota-{boot}"
        log_path = BUILD / f"{name}.serial.log"
        qemu_log_path = BUILD / f"{name}.qemu.log"
        log_path.unlink(missing_ok=True)
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 2
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)
        check_serial(log_path, BOOT_MESSAGES)
        check_serial(log_path, expected)
    print(f"PASS boot-ota -> {BUILD / 'boot-ota-2.serial.log'} generations=1->2", flush=True)


def audit_test(firmware: Firmware, timeout: float) -> None:
    """Proves the audit ring is signed, rotated and saved by the exit paths.

    No `audit save` is typed: the ledger has to be persisted by `reboot` and
    `shutdown` themselves. Three boots are needed because rotation only becomes
    visible one boot later: boot 1 saves, boot 2 verifies and rotates, boot 3
    verifies both the current snapshot and the rotated copy.
    """
    name = "boot-audit"
    data_image = BUILD / "audit-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        # `reboot=True` keeps QEMU's reboot loop enabled, so the two terminal
        # reboots really restart the guest; the data disk survives them.
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image, reboot=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 4
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    # Boot 1: the reboot command is the only thing that can have
                    # written the snapshot.
                    type_keys(monitor, "reboot")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR audit: persistence reason=reboot",
                                    process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR power: reboot source=", process,
                                    deadline, name)
                    wait_for_count(log_path, LOADER_START, 2, process, deadline, name)
                    wait_for_count(log_path, "VANTHEOR session: ready", 2, process, deadline, name)
                    # Boot 2: the saved snapshot must verify before this boot
                    # records its own events, then this reboot rotates it.
                    wait_for_count(log_path, "VANTHEOR audit: restore records=", 2,
                                   process, deadline, name)
                    type_keys(monitor, "reboot")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_count(log_path, "VANTHEOR audit: persistence reason=reboot", 2,
                                   process, deadline, name)
                    wait_for_count(log_path, LOADER_START, 3, process, deadline, name)
                    wait_for_count(log_path, "VANTHEOR session: ready", 3, process, deadline, name)
                    # Boot 3: both the current snapshot and the rotated copy must
                    # verify, and the shutdown command has to save before S5.
                    wait_for_count(log_path, "VANTHEOR audit: restore records=", 3,
                                   process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR audit: restore previous records=",
                                    process, deadline, name)
                    type_keys(monitor, "shutdown")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR audit: persistence reason=shutdown",
                                    process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR power: shutdown s5", process,
                                    deadline, name)
                    code = process.wait(timeout=timeout)
                    if code != 0:
                        raise ValueError(f"{name}: QEMU did not exit on S5, status {code}")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    persisted = re.findall(
        r"^VANTHEOR audit: persistence reason=(\w+) records=(\d+) bytes=(\d+) "
        r"digest=([0-9a-f]{64}) signature=ok rotated=(\w+) status=ok$",
        actual, re.MULTILINE)
    if [entry[0] for entry in persisted] != ["reboot", "reboot", "shutdown"]:
        raise ValueError(f"{name}: the exit paths did not persist the ledger: {persisted}; "
                         f"see {log_path}")
    for reason, records, size, _digest, _rotated in persisted:
        if int(records) < 5 or int(size) == 0:
            raise ValueError(f"{name}: {reason} saved an empty ledger; see {log_path}")
    # The first save has nothing to rotate; every later one keeps the snapshot
    # it replaced, which is what boot 3 verifies as `restore previous`.
    if [entry[4] for entry in persisted] != ["no", "yes", "yes"]:
        raise ValueError(f"{name}: rotation did not start on the second save: "
                         f"{[entry[4] for entry in persisted]}; see {log_path}")
    restored = re.findall(
        r"^VANTHEOR audit: restore records=(\d+) digest=([0-9a-f]{64}) "
        r"signature=ok status=ok$", actual, re.MULTILINE)
    if len(restored) != 2:
        raise ValueError(f"{name}: expected two verified restores, saw {restored}; see {log_path}")
    previous = re.findall(
        r"^VANTHEOR audit: restore previous records=(\d+) digest=([0-9a-f]{64}) "
        r"signature=ok status=ok$", actual, re.MULTILINE)
    if len(previous) != 1:
        raise ValueError(f"{name}: the rotated snapshot was not verified: {previous}; "
                         f"see {log_path}")
    if restored[0][1] != persisted[0][3]:
        raise ValueError(f"{name}: boot 2 restored {restored[0][1]}, boot 1 saved "
                         f"{persisted[0][3]}; see {log_path}")
    if restored[1][1] != persisted[1][3]:
        raise ValueError(f"{name}: boot 3 restored {restored[1][1]}, boot 2 saved "
                         f"{persisted[1][3]}; see {log_path}")
    if previous[0][1] != persisted[0][3]:
        raise ValueError(f"{name}: the rotation copy is not boot 1's snapshot "
                         f"({previous[0][1]}); see {log_path}")
    if int(restored[0][0]) != int(persisted[0][1]):
        raise ValueError(f"{name}: the restored record count differs from the saved one; "
                         f"see {log_path}")
    if "status=corrupt" in actual:
        raise ValueError(f"{name}: a persisted snapshot failed verification; see {log_path}")
    print(f"PASS {name} -> {log_path} boots=3 reasons="
          f"{','.join(entry[0] for entry in persisted)} records={int(restored[1][0])} "
          f"digest={persisted[0][3][:16]} rotated=1", flush=True)


def tamper_release_manifest(data: bytearray) -> int:
    """Flips one recorded digest digit inside the embedded release manifest.

    The manifest is `name=hex` text inside the kernel image. Changing a digit
    leaves the image loadable but no longer matches either half of the hybrid
    signature, which is exactly the state an attacker without the release key can
    reach. The offset is returned so the caller can report what it touched.
    """
    pattern = re.compile(rb"linux=([0-9a-f]{64})\n")
    match = pattern.search(data)
    if match is None:
        raise ValueError("the kernel image has no readable release manifest")
    offset = match.start(1)
    data[offset] = ord("0") if data[offset] != ord("0") else ord("1")
    return offset


def production_key_directory() -> Path | None:
    """Mirror the kernel build's signing-key selection."""
    directory = ROOT / "tools" / "keys" / "release"
    seeds = ("release_ed25519.seed", "release_root_lms.seed")
    return directory if all((directory / name).is_file() for name in seeds) else None


def release_test(firmware: Firmware, timeout: float) -> None:
    """Proves which key the image trusts and that a re-signed manifest is refused."""
    name = "boot-release-keys"
    test_vm(firmware, IMAGE, name, timeout, BOOT_MESSAGES)
    log_path = BUILD / f"{name}.serial.log"
    actual = log_path.read_text(encoding="ascii", errors="replace")
    signed = re.search(r"^VANTHEOR release: signature hybrid .* verify=ok signer=([0-9a-f]{16}) "
                       r"root=([0-9a-f]{16}) manifest=\d+ bytes volume_digests=(\d+) "
                       r"keys=(\w+)$", actual, re.MULTILINE)
    if not signed:
        raise ValueError(f"{name}: missing or malformed release signature line; see {log_path}")
    production = production_key_directory()
    if production is not None:
        public_key = production / "release_ed25519.pub"
        recorded = next((line.strip() for line in public_key.read_text(encoding="ascii").splitlines()
                         if line.strip() and not line.startswith("#")), "")
        if signed[4] != "production":
            raise ValueError(f"{name}: production keys are present but the image reports "
                             f"keys={signed[4]}; see {log_path}")
        if signed[1] != recorded[:16]:
            raise ValueError(f"{name}: the image verifies against signer={signed[1]}, the "
                             f"checked-in production key is {recorded[:16]}; see {log_path}")
    elif signed[4] != "development":
        raise ValueError(f"{name}: no production key pair exists but the image reports "
                         f"keys={signed[4]}; see {log_path}")
    tpm_checks = (
        (r"^VANTHEOR loader: secureboot enabled=(?:0|1|unknown) setup=(?:0|1|unknown)$",
         "the loader did not report the firmware Secure Boot variables"),
        (r"^VANTHEOR tpm: pcr bank=sha256 pcrs=8 extended=7 digest=[0-9a-f]{64}$",
         "the TPM PCR bank was not measured"),
        (r"^VANTHEOR tpm: secureboot enabled=[01] measured=pcr7$",
         "Secure Boot state was not measured into PCR 7"),
        (r"^VANTHEOR tpm: seal policy=0,1,2,3,4,5 bytes=32 unseal=ok match=1$",
         "the sealed secret did not unseal under the measured PCRs"),
        (r"^VANTHEOR tpm: tamper pcr=1 unseal=rejected reason=policy-mismatch$",
         "a changed measured PCR was not refused"),
        (r"^VANTHEOR tpm: tamper blob=1 unseal=rejected reason=integrity$",
         "a tampered sealed blob was not refused"),
        (r"^VANTHEOR tpm: quote nonce=16 signer=ed25519 verify=ok$",
         "the attestation quote did not verify"),
        (r"^VANTHEOR external musl hello sum=2080$",
         "the external static musl program did not print through libc stdout"),
        (r"^VANTHEOR linux: external image=musl-static relocations=\d+ pages=\d+ "
         r"base=0x8000040000 stack=0x80001f0000 syscalls=\d+ unknown=0 exit=0$",
         "the external static libc program did not exit cleanly"),
    )
    for pattern, problem in tpm_checks:
        if not re.search(pattern, actual, re.MULTILINE):
            raise ValueError(f"{name}: {problem}; see {log_path}")

    tampered_image = BUILD / "release-tamper.img"
    data = bytearray(IMAGE.read_bytes())
    offset = tamper_release_manifest(data)
    tampered_image.write_bytes(bytes(data))

    tampered = "boot-release-tamper"
    tampered_log = BUILD / f"{tampered}.serial.log"
    qemu_log_path = BUILD / f"{tampered}.qemu.log"
    tampered_log.unlink(missing_ok=True)
    rejection = "release: manifest ed25519 signature invalid"
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, tampered_image,
                               f"file:../{tampered_log.name}", False)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout
                wait_for_marker(tampered_log, f"VANTHEOR kernel: error: {rejection}",
                                process, deadline, tampered)
            except (ValueError, OSError) as error:
                raise ValueError(f"{tampered}: {error}; logs: {tampered_log}, {qemu_log_path}") from error
            finally:
                stop(process)
    refused = tampered_log.read_text(encoding="ascii", errors="replace")
    if "VANTHEOR release: signature hybrid" in refused:
        raise ValueError(f"{tampered}: the tampered manifest still verified; see {tampered_log}")
    if "VANTHEOR session: ready" in refused:
        raise ValueError(f"{tampered}: the boot continued past the bad manifest; see {tampered_log}")
    if "VANTHEOR kernel: boot checks passed" not in refused:
        raise ValueError(f"{tampered}: the tampered image failed before release verification; "
                         f"see {tampered_log}")
    print(f"PASS {name} -> {log_path} keys={signed[4]} signer={signed[1]} "
          f"PASS {tampered} -> {tampered_log} tampered_offset=0x{offset:x}", flush=True)


def spill_payload(number: int, size: int = 8 * 1024) -> bytes:
    """The deterministic payload the kernel writes for spill artifact `number`."""
    key = (number * 37) % 256
    return bytes((index ^ key) & 0xFF for index in range(size))


def storage_test(firmware: Firmware, timeout: float) -> None:
    """Proves the system/data separation and the one-way overflow.

    Application payload and user files must stay in the data region, a full
    system region must borrow free data slots automatically, and the read-only
    boot medium must stay byte-identical because nothing ever writes it.
    """
    name = "boot-storage"
    data_image = BUILD / "storage-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    system_before = hashlib.sha256(IMAGE.read_bytes()).hexdigest()
    data_before = hashlib.sha256(data_image.read_bytes()).hexdigest()
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    # Three spills fit the system region; the fourth one is the
                    # automatic overflow that has to borrow a data slot.
                    for count in (1, 2, 3, 4):
                        type_keys(monitor, "spill")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_count(log_path, 'VANTHEOR session: command="spill"',
                                       count, process, deadline, name)
                    type_keys(monitor, "storage")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="storage"',
                                    process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        shutil.copyfile(directory / "data.img", data_image)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    layout = re.search(r"^VANTHEOR storage: layout system_slots=(\d+) data_slots=(\d+) "
                       r"slot_bytes=(\d+)$", actual, re.MULTILINE)
    if not layout or (layout[1], layout[2], layout[3]) != ("4", "28", "16384"):
        raise ValueError(f"{name}: the volume did not report its region layout; see {log_path}")
    if not re.search(r"^VANTHEOR storage: policy system=system->data user=data "
                     r"overflow=one-way reverse=refused$", actual, re.MULTILINE):
        raise ValueError(f"{name}: the one-way policy was not reported; see {log_path}")
    policy = re.search(r"^VANTHEOR storage: usage borrowed=(\d+) boot=read-only "
                       r"apps=data user=data$", actual, re.MULTILINE)
    if not policy or policy[1] != "0":
        raise ValueError(f"{name}: a fresh volume did not start with no borrowed space; see {log_path}")

    # Application payload is allocated in the data region: every /apps file has
    # to start at or after the first data slot.
    data_start = FS_DATA_START + 4 * FS_FILE_SECTORS
    apps = re.findall(r'^VANTHEOR volume: file path="(/apps/[^"]*)" bytes=(\d+) lba=(\d+) '
                      r'signed=(\d+)$', actual, re.MULTILINE)
    if len(apps) < 12:
        raise ValueError(f"{name}: the installed payload is missing from the volume; see {log_path}")
    for path, _, lba, _ in apps:
        if int(lba) < data_start:
            raise ValueError(f"{name}: {path} was allocated in the system region; see {log_path}")
    state = re.search(r'^VANTHEOR volume: file path="/boot/state" bytes=(\d+) lba=(\d+) signed=0$',
                      actual, re.MULTILINE)
    if not state or int(state[2]) >= data_start:
        raise ValueError(f"{name}: the boot state left the system region; see {log_path}")

    # The first three spills fit the system region, the fourth borrows data space.
    for number in (1, 2, 3):
        line = re.search(rf'^VANTHEOR storage: spill path="/boot/spill-{number}" bytes=8192 '
                         r'slot=(\d+) pool=system borrowed=0 ', actual, re.MULTILINE)
        if not line or int(line[1]) >= 4:
            raise ValueError(f"{name}: spill {number} was not placed in the system region; see {log_path}")
    overflow = re.search(r'^VANTHEOR storage: spill path="/boot/spill-4" bytes=8192 '
                         r'slot=(\d+) pool=data borrowed=8192 reason=system-region-full ',
                         actual, re.MULTILINE)
    if not overflow or int(overflow[1]) < 4:
        raise ValueError(f"{name}: the full system region did not borrow data space; see {log_path}")

    # 12 applications, the update journal plus the four OTA/recovery payload
    # files, the two TPM NV files (primary seed and sealed blob) and the spilled
    # artifact: all of them are data-region files.
    summary = re.search(r'^VANTHEOR session: command="storage" reply="SYS 4/4 DATA 20/28 '
                        r'BORROW=8192"', actual, re.MULTILINE)
    if not summary:
        raise ValueError(f"{name}: the terminal did not report the borrowed bytes; see {log_path}")

    # On-disk proof: the spilled bytes are in a data slot, the user payload is
    # too, and the boot medium is exactly the image that was booted.
    index, payload = volume_entry(data_image, "/boot/spill-4")
    if index < 4 or payload != spill_payload(4):
        raise ValueError(f"{name}: /boot/spill-4 slot={index} does not hold the written bytes")
    if volume_entry(data_image, "/apps/worker")[0] < 4:
        raise ValueError(f"{name}: /apps/worker was allocated in the system region on disk")
    if volume_entry(data_image, "/boot/state")[0] >= 4:
        raise ValueError(f"{name}: /boot/state left the system region on disk")
    if hashlib.sha256(IMAGE.read_bytes()).hexdigest() != system_before:
        raise ValueError(f"{name}: the system disk changed during the session")
    if hashlib.sha256(data_image.read_bytes()).hexdigest() == data_before:
        raise ValueError(f"{name}: the data disk did not change during the session")
    if "VANTHEOR storage: ready " not in actual:
        raise ValueError(f"{name}: the storage usage report is missing; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


# Offsets of the version 3 VANTHEOR FS metadata layout (`crates/vantheorfs`).
FS_SECTOR = 512
FS_BLOCK_SECTORS = 17
FS_ENTRY_BYTES = 256
FS_MAX_FILES = 32
FS_PATH_BYTES = 64
FS_FLAGS = FS_PATH_BYTES + 1
FS_LEN = FS_PATH_BYTES + 4
FS_CRC = FS_PATH_BYTES + 8
FS_BLOCK_CRC = 28
FS_DATA_START = 2 * FS_BLOCK_SECTORS
FS_FILE_SECTORS = 32


def tamper_signed_file(image: Path, volume_path: str) -> None:
    """Rewrites one signed file so its CRC still matches but its signature does not.

    Flipping a payload byte alone would be caught by the CRC, so the CRC and the
    metadata block checksum are recomputed too: only the Ed25519 signature can
    still tell that the file is not the one the build signed.
    """
    data = bytearray(image.read_bytes())
    block_bytes = FS_BLOCK_SECTORS * FS_SECTOR
    chosen = None
    for slot in (0, 1):
        start = slot * block_bytes
        block = data[start:start + block_bytes]
        if block[:8] != b"VTHRFS01":
            continue
        seq = int.from_bytes(block[12:20], "little")
        for index in range(FS_MAX_FILES):
            offset = 32 + index * FS_ENTRY_BYTES
            if block[offset + FS_FLAGS] & 1 == 0:
                continue
            length = block[offset + FS_PATH_BYTES]
            if block[offset:offset + length] != volume_path.encode():
                continue
            if chosen is None or seq > chosen[0]:
                chosen = (seq, slot, index)
    if chosen is None:
        raise ValueError(f"volume image has no entry for {volume_path}")
    _, slot, index = chosen
    start = slot * block_bytes
    offset = start + 32 + index * FS_ENTRY_BYTES
    payload = (FS_DATA_START + index * FS_FILE_SECTORS) * FS_SECTOR
    length = int.from_bytes(data[offset + FS_LEN:offset + FS_LEN + 4], "little")
    data[payload + 1] ^= 0x01
    crc = zlib.crc32(bytes(data[payload:payload + length]))
    data[offset + FS_CRC:offset + FS_CRC + 4] = crc.to_bytes(4, "little")
    block = bytearray(data[start:start + block_bytes])
    block[FS_BLOCK_CRC:FS_BLOCK_CRC + 4] = b"\0\0\0\0"
    checksum = zlib.crc32(bytes(block))
    data[start + FS_BLOCK_CRC:start + FS_BLOCK_CRC + 4] = checksum.to_bytes(4, "little")
    image.write_bytes(bytes(data))


def signature_test(firmware: Firmware, timeout: float) -> None:
    """Tampered volume content is rejected even when its CRC is repaired."""
    name = "boot-signature"
    data_image = BUILD / "signature-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))

    def boot(label: str) -> str:
        log_path = BUILD / f"{label}.serial.log"
        qemu_log_path = BUILD / f"{label}.qemu.log"
        log_path.unlink(missing_ok=True)
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 2
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, label)
                except (ValueError, OSError) as error:
                    raise ValueError(f"{label}: {error}; logs: {log_path}, {qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)
        return log_path.read_text(encoding="ascii", errors="replace")

    first = boot("boot-signature-1")
    volume = re.search(r"^VANTHEOR volume: mounted=(\d+) loaded=(\d+) seeded=(\d+) nodes=(\d+) "
                       r"signed=(\d+) verified=(\d+) rejected=(\d+)$", first, re.MULTILINE)
    if not volume or int(volume[5]) != 12 or int(volume[6]) != 12 or int(volume[7]) != 0:
        raise ValueError(f"{name}: the first boot did not verify the installed programs: {volume and volume.groups()}")

    tamper_signed_file(data_image, "/apps/echo")

    second = boot("boot-signature-2")
    rejected = re.search(r'^VANTHEOR volume: rejected path="/apps/echo" reason=signature$',
                         second, re.MULTILINE)
    volume = re.search(r"^VANTHEOR volume: mounted=(\d+) loaded=(\d+) seeded=(\d+) nodes=(\d+) "
                       r"signed=(\d+) verified=(\d+) rejected=(\d+)$", second, re.MULTILINE)
    if not rejected:
        raise ValueError(f"{name}: the tampered /apps/echo was not rejected; see {BUILD / 'boot-signature-2.serial.log'}")
    if not volume or int(volume[1]) != 1 or int(volume[6]) != 11 or int(volume[7]) != 1:
        raise ValueError(f"{name}: the volume report did not count the rejected file: {volume and volume.groups()}")
    if "VANTHEOR session: ready" not in second:
        raise ValueError(f"{name}: the kernel did not reach a session after the rejection")
    print(f"PASS {name} -> {BUILD / 'boot-signature-2.serial.log'}", flush=True)


def proc_test(firmware: Firmware, timeout: float) -> None:
    """Starts two native programs from disk and checks real scheduling."""
    name = "boot-procs"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    data_image = BUILD / "procs-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "run worker")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'STARTED PID=1', process, deadline, name)
                    type_keys(monitor, "run echo")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'STARTED PID=2', process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=2 status=3", process,
                                    deadline, name)
                    type_keys(monitor, "ps")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'command="ps"', process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=1 status=7", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    starts = re.findall(r"^VANTHEOR proc: start pid=(\d+) name=(\S+) root=(0x[0-9a-f]+)$",
                        actual, re.MULTILINE)
    if len(starts) < 2:
        raise ValueError(f"{name}: fewer than two processes started; see {log_path}")
    if starts[0][1] != "worker" or starts[1][1] != "echo":
        raise ValueError(f"{name}: unexpected program order {starts}; see {log_path}")
    if starts[0][2] == starts[1][2]:
        raise ValueError(f"{name}: both processes share one address space; see {log_path}")
    for step in ("worker step 1", "worker step 2", "worker step 3", "echo here and leaving"):
        if step not in actual:
            raise ValueError(f"{name}: missing user output {step!r}; see {log_path}")
    if "VANTHEOR proc: exit pid=1 status=7" not in actual:
        raise ValueError(f"{name}: worker did not exit with 7; see {log_path}")
    # The echo process must finish while the sleeping worker is still alive.
    echo_exit = actual.index("VANTHEOR proc: exit pid=2 status=3")
    worker_second = actual.index("worker step 2")
    if echo_exit > worker_second:
        raise ValueError(f"{name}: the processes ran one after another, not concurrently; see {log_path}")
    listed = re.search(r'^VANTHEOR session: command="ps" reply="([^"]*)"', actual, re.MULTILINE)
    if not listed or "worker" not in listed[1]:
        raise ValueError(f"{name}: ps did not list the live worker; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def fork_test(firmware: Firmware, timeout: float) -> None:
    """Runs the fork/wait and exec programs and checks frame reclamation."""
    name = "boot-forks"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    data_image = BUILD / "forks-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "run fork")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "fork parent reaped child", process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=1 status=0", process,
                                    deadline, name)
                    type_keys(monitor, "run exec")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "echo here and leaving", process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=3 status=3", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    starts = re.findall(r"^VANTHEOR proc: start pid=(\d+) name=(\S+) root=(0x[0-9a-f]+)$",
                        actual, re.MULTILINE)
    if len(starts) != 3:
        raise ValueError(f"{name}: expected three processes (parent, child, exec); see {log_path}")
    if [entry[1] for entry in starts] != ["fork", "fork", "exec"]:
        raise ValueError(f"{name}: unexpected process names {starts}; see {log_path}")
    fork = re.search(r"^VANTHEOR proc: fork parent=1 child=2 root=(0x[0-9a-f]+) nice=(\d+) inherited=yes$",
                     actual, re.MULTILINE)
    if not fork:
        raise ValueError(f"{name}: fork did not report a child pid; see {log_path}")
    if fork[1] == starts[0][2]:
        raise ValueError(f"{name}: the child shares the parent address space; see {log_path}")
    for line in ("VANTHEOR proc: fork test begin", "fork child running", "fork parent waiting",
                 "fork parent reaped child", "VANTHEOR proc: exit pid=2 status=5",
                 "VANTHEOR proc: exit pid=1 status=0"):
        if line not in actual:
            raise ValueError(f"{name}: missing fork evidence {line!r}; see {log_path}")
    if actual.index("VANTHEOR proc: fork child running") > actual.index("fork parent reaped child"):
        raise ValueError(f"{name}: the parent did not wait for a running child; see {log_path}")
    if "VANTHEOR proc: exec failed" in actual:
        raise ValueError(f"{name}: exec did not replace the process image; see {log_path}")
    # The exec'd process must be the same pid that started the exec image.
    if not re.search(r"^VANTHEOR proc: exec pid=3 name=echo root=0x[0-9a-f]+ "
                     r"previous=0x[0-9a-f]+$", actual, re.MULTILINE):
        raise ValueError(f"{name}: exec did not report a new image for pid 3; see {log_path}")
    reclaims = re.findall(
        r"^VANTHEOR proc: reclaim pid=(\d+) frames=(\d+) free=(\d+) reason=(\w+)$",
        actual, re.MULTILINE)
    # `fork` returns before the parent reaches `wait`, so whether the child is
    # collected straight from a blocked parent (`exit`) or from the zombie queue
    # on the parent's later `wait` call (`wait`) is a scheduler race. Both are
    # the same accounting path; the pid order and the frame counts are not racy.
    if [entry[0] for entry in reclaims] != ["2", "1", "3", "3"]:
        raise ValueError(f"{name}: unexpected reclamation sequence {reclaims}; see {log_path}")
    if reclaims[0][3] not in ("exit", "wait"):
        raise ValueError(f"{name}: the child was not collected: {reclaims}; see {log_path}")
    if [entry[3] for entry in reclaims[1:]] != ["exit", "exec", "exit"]:
        raise ValueError(f"{name}: unexpected reclamation reasons {reclaims}; see {log_path}")
    # Each address space owns eight frames. The pool therefore alternates
    # between "idle" and "idle minus eight" as a live process is torn down and
    # the next one is started; a leak would pull the idle level down per cycle.
    free = [int(entry[2]) for entry in reclaims]
    if free[1] != free[3] or free[0] != free[2] or free[1] - free[0] != 8:
        raise ValueError(f"{name}: address spaces leaked or over-released frames: {reclaims}; see {log_path}")
    if free[3] != max(free):
        raise ValueError(f"{name}: the pool never returned to its idle size: {reclaims}; see {log_path}")
    if {entry[1] for entry in reclaims} != {"8"}:
        raise ValueError(f"{name}: address spaces did not own equal frame counts: {reclaims}; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def wide_test(firmware: Firmware, timeout: float) -> None:
    """Eleven processes coexist, so the table grows past its old eight slots."""
    name = "boot-wide"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    data_image = BUILD / "wide-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "run many")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "STARTED PID=1", process, deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: many forked all", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: many reaped all", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=1 status=0", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    starts = re.findall(r"^VANTHEOR proc: start pid=(\d+) name=(\S+) root=(0x[0-9a-f]+)$",
                        actual, re.MULTILINE)
    if len(starts) != 11:
        raise ValueError(f"{name}: {len(starts)} of 11 processes started; see {log_path}")
    if sorted(int(entry[0]) for entry in starts) != list(range(1, 12)):
        raise ValueError(f"{name}: unexpected process ids {starts}; see {log_path}")
    if len({entry[2] for entry in starts}) != 11:
        raise ValueError(f"{name}: the eleven processes do not own private address spaces; see {log_path}")
    # The parent forks all ten children before it waits, so every child holds a
    # slot at the same time: eleven live processes, past the old eight-slot cap.
    forked = actual.index("VANTHEOR proc: many forked all")
    if actual.index("VANTHEOR proc: many reaped all") < forked:
        raise ValueError(f"{name}: the parent reaped before it finished forking; see {log_path}")
    reaps = re.findall(r"^VANTHEOR proc: reclaim pid=(\d+) frames=8 free=\d+ reason=(\w+)$",
                       actual, re.MULTILINE)
    if len(reaps) != 11:
        raise ValueError(f"{name}: {len(reaps)} of 11 address spaces were reclaimed: {reaps}; see {log_path}")
    if "process limit reached" in actual or "VANTHEOR proc: many fork failed" in actual:
        raise ValueError(f"{name}: the kernel refused a process inside the new table; see {log_path}")
    # The kernel-thread table grew on the heap as well: six kernel threads are
    # live from boot, and the four extra ones must have been scheduled.
    ready = re.search(r"^VANTHEOR kernel: scheduler ready threads=(\d+) limit=(\d+)$",
                      actual, re.MULTILINE)
    if not ready or int(ready[1]) != 6 or int(ready[2]) < 6:
        raise ValueError(f"{name}: the kernel-thread table did not grow past four slots; see {log_path}")
    idle = re.search(r"^VANTHEOR scheduler: kernel threads=(\d+) limit=(\d+) idle_ticks=(\d+)$",
                     actual, re.MULTILINE)
    if not idle or int(idle[1]) != 6 or int(idle[3]) == 0:
        raise ValueError(f"{name}: the extra kernel threads were never scheduled; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def pipe_test(firmware: Firmware, timeout: float) -> None:
    """Runs the pipe program and checks blocking, EOF and copy-on-write."""
    name = "boot-pipes"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    data_image = BUILD / "pipes-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "run pipe")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=1 status=0", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: reclaim pid=1", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    pipe = re.search(r"^VANTHEOR proc: pipe pid=(\d+) read=(\d+) write=(\d+) pipe=(\d+)$",
                     actual, re.MULTILINE)
    if not pipe or pipe[4] != "0":
        raise ValueError(f"{name}: the pipe was not created; see {log_path}")
    if int(pipe[2]) < 2 or int(pipe[3]) <= int(pipe[2]):
        raise ValueError(f"{name}: pipe descriptors are not a read/write pair: {pipe.groups()}; see {log_path}")
    blocked = re.search(r"^VANTHEOR proc: pipe block pid=(\d+) pipe=0 write=0$", actual, re.MULTILINE)
    if not blocked:
        raise ValueError(f"{name}: the parent never blocked on an empty pipe; see {log_path}")
    written = re.search(r"^VANTHEOR proc: pipe write pid=(\d+) pipe=0 bytes=(\d+)$",
                        actual, re.MULTILINE)
    read = re.search(r"^VANTHEOR proc: pipe read pid=(\d+) pipe=0 bytes=(\d+)$",
                     actual, re.MULTILINE)
    if not written or not read:
        raise ValueError(f"{name}: the pipe transfer never completed; see {log_path}")
    if int(written[2]) == 0 or written[2] != read[2]:
        raise ValueError(f"{name}: the reader did not receive the written bytes; see {log_path}")
    if actual.index(blocked[0]) > actual.index(written[0]):
        raise ValueError(f"{name}: the reader did not block before the writer produced data; see {log_path}")
    if "pipe payload: hello from child" not in actual:
        raise ValueError(f"{name}: the parent did not print what it read from the pipe; see {log_path}")
    if "VANTHEOR proc: pipe eof pid=1 pipe=0" not in actual:
        raise ValueError(f"{name}: the closed pipe did not report end-of-file; see {log_path}")
    if "VANTHEOR proc: pipe parent read eof" not in actual:
        raise ValueError(f"{name}: the user program did not observe EOF; see {log_path}")
    for line in ("VANTHEOR proc: exit pid=2 status=3", "VANTHEOR proc: exit pid=1 status=0"):
        if line not in actual:
            raise ValueError(f"{name}: missing pipe exit evidence {line!r}; see {log_path}")

    # Copy-on-write: both sides fault on the stack page they shared after fork.
    cows = re.findall(r"^VANTHEOR memory: cow page=(0x[0-9a-f]+) shared=(0x[0-9a-f]+) "
                      r"private=(0x[0-9a-f]+) free=(\d+) faults=(\d+) pid=(\d+)$",
                      actual, re.MULTILINE)
    if len(cows) < 2:
        raise ValueError(f"{name}: fork did not share pages copy-on-write; see {log_path}")
    if any(entry[1] == entry[2] for entry in cows):
        raise ValueError(f"{name}: the fault did not move the page to a private frame; see {log_path}")
    if len({entry[2] for entry in cows}) != len(cows):
        raise ValueError(f"{name}: two processes were given the same private frame: {cows}; see {log_path}")

    reclaims = re.findall(
        r"^VANTHEOR proc: reclaim pid=(\d+) frames=(\d+) free=(\d+) reason=(\w+)$",
        actual, re.MULTILINE)
    if [entry[0] for entry in reclaims] != ["2", "1"]:
        raise ValueError(f"{name}: unexpected reclamation sequence {reclaims}; see {log_path}")
    if reclaims[0][3] not in ("exit", "wait") or reclaims[1][3] != "exit":
        raise ValueError(f"{name}: unexpected reclamation reasons {reclaims}; see {log_path}")
    if reclaims[0][1] != reclaims[1][1]:
        raise ValueError(f"{name}: parent and child address spaces differ in size: {reclaims}; see {log_path}")
    # The child's space is released while the parent is still live, so the pool
    # must be short by exactly the parent's frames until the parent exits.
    if int(reclaims[1][2]) - int(reclaims[0][2]) != int(reclaims[1][1]):
        raise ValueError(f"{name}: shared frames were released with the child: {reclaims}; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def select_test(firmware: Firmware, timeout: float) -> None:
    """Runs the select program: named pipe attach, two-pipe mask, timeout."""
    name = "boot-select"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    data_image = BUILD / "select-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "run select")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR proc: select test begin", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: select named ready", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=1 status=0", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: reclaim pid=1", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    # The first anonymous pipe hands out descriptors 2 and 3, the second 4 and 5,
    # so the named read end lands on 6 and its write end on 7: the table really
    # grew from four descriptors to eight.
    anon = re.search(r"^VANTHEOR proc: pipe pid=1 read=(\d+) write=(\d+) pipe=(\d+)$",
                     actual, re.MULTILINE)
    if not anon or (int(anon[1]), int(anon[2])) != (2, 3):
        raise ValueError(f"{name}: the first pipe did not start at descriptor 2; see {log_path}")
    created = re.search(r'^VANTHEOR proc: pipe open pid=1 name="select\.chan" mode=0 '
                        r'fd=(\d+) pipe=(\d+) readers=(\d+) writers=(\d+)$', actual, re.MULTILINE)
    if not created or int(created[1]) != 6 or (int(created[3]), int(created[4])) != (1, 0):
        raise ValueError(f"{name}: the named pipe was not created by the read end: {created and created.groups()}; see {log_path}")
    attached = re.search(r'^VANTHEOR proc: pipe open pid=1 name="select\.chan" mode=1 '
                         r'fd=(\d+) pipe=(\d+) readers=(\d+) writers=(\d+)$', actual, re.MULTILINE)
    if (not attached or int(attached[1]) != 7 or attached[2] != created[2]
            or (int(attached[3]), int(attached[4])) != (1, 1)):
        raise ValueError(f"{name}: the write end did not attach to the same pipe: {attached and attached.groups()}; see {log_path}")
    child_attach = re.search(rf'^VANTHEOR proc: pipe open pid=2 name="select\.chan" mode=1 '
                             rf'fd=(\d+) pipe={created[2]} readers=(\d+) writers=(\d+)$',
                             actual, re.MULTILINE)
    if not child_attach or int(child_attach[2]) != 1 or int(child_attach[3]) != 2:
        raise ValueError(f"{name}: the child did not attach to the named pipe; {child_attach and child_attach.groups()}; see {log_path}")
    # The child inherits the parent's descriptors, so it opens a free slot again.
    if int(child_attach[1]) != 2:
        raise ValueError(f"{name}: the child did not reuse the descriptor it closed; see {log_path}")

    data_fd = int(anon[1])
    named_fd = int(created[1])
    mask = f"{(1 << data_fd) | (1 << named_fd):#x}"
    blocks = re.findall(rf"^VANTHEOR proc: select block pid=1 mask={mask} timeout=(\d+)$",
                        actual, re.MULTILINE)
    if len(blocks) != 2 or any(int(value) < 2 for value in blocks):
        raise ValueError(f"{name}: the parent did not block twice on mask {mask}; see {log_path}")
    resumes = re.findall(rf"^VANTHEOR proc: select resume pid=1 mask={mask} ready=(0x[0-9a-f]+) source=(\w+)$",
                         actual, re.MULTILINE)
    if [int(entry[0], 16) for entry in resumes] != [1 << data_fd, 1 << named_fd]:
        raise ValueError(f"{name}: select reported the wrong ready set: {resumes}; see {log_path}")
    if [entry[1] for entry in resumes] != ["pipe", "pipe"]:
        raise ValueError(f"{name}: a ready mask was not reported by a pipe event: {resumes}; see {log_path}")
    if not re.search(rf"^VANTHEOR proc: select timeout pid=1 mask={1 << 2:#x} deadline=(\d+)$",
                     actual, re.MULTILINE):
        raise ValueError(f"{name}: the empty pipe did not time out; see {log_path}")

    for line in ("select payload: hello from child", "VANTHEOR proc: select data ready",
                 "select payload: hello from named", "VANTHEOR proc: select named ready",
                 "VANTHEOR proc: select timeout ok", "VANTHEOR proc: select parent done",
                 "VANTHEOR proc: exit pid=2 status=3", "VANTHEOR proc: exit pid=1 status=0"):
        if line not in actual:
            raise ValueError(f"{name}: missing select evidence {line!r}; see {log_path}")
    for wrong in ("select first mask wrong", "select second mask wrong", "select timeout masked",
                  "select named open failed", "select named attach failed"):
        if wrong in actual:
            raise ValueError(f"{name}: the program reported {wrong!r}; see {log_path}")
    # The first payload must arrive before the parent acknowledges the child, and
    # the named message only after that acknowledgement: that ordering is what
    # makes the two masks deterministic.
    first_write = re.search(r"^VANTHEOR proc: pipe write pid=2 pipe=0 bytes=(\d+)$",
                            actual, re.MULTILINE)
    if not first_write or int(first_write[1]) == 0:
        raise ValueError(f"{name}: the child never wrote the anonymous pipe; see {log_path}")
    if actual.index(resumes[0][0]) > actual.index("VANTHEOR proc: select data ready"):
        raise ValueError(f"{name}: the first select did not return before the read; see {log_path}")
    if actual.index("VANTHEOR proc: select named ready") < actual.index(resumes[1][0]):
        raise ValueError(f"{name}: the second select returned without pipe data; see {log_path}")
    reclaims = re.findall(
        r"^VANTHEOR proc: reclaim pid=(\d+) frames=(\d+) free=(\d+) reason=(\w+)$",
        actual, re.MULTILINE)
    if [entry[0] for entry in reclaims] != ["2", "1"] or {entry[1] for entry in reclaims} != {"8"}:
        raise ValueError(f"{name}: unexpected reclamation sequence {reclaims}; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def shm_test(firmware: Firmware, timeout: float) -> None:
    """Runs the shm program: shared segment across fork, aliasing, copy-on-write."""
    name = "boot-shm"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    data_image = BUILD / "shm-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "run shm")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR proc: shm test begin", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: shm parent done", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: exit pid=1 status=0", process,
                                    deadline, name)
                    wait_for_marker(log_path, "VANTHEOR proc: reclaim pid=1", process,
                                    deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    created = re.search(r"^VANTHEOR shm: create pid=1 id=(\d+) pages=2 bytes=8192 segments=(\d+)$",
                        actual, re.MULTILINE)
    if not created or int(created[2]) != 1:
        raise ValueError(f"{name}: the segment was not created once; {created and created.groups()}; see {log_path}")
    identifier = created[1]
    maps = re.findall(rf"^VANTHEOR shm: map pid=1 id={identifier} base=(0x[0-9a-f]+) pages=2$",
                      actual, re.MULTILINE)
    if len(maps) != 2:
        raise ValueError(f"{name}: the segment was not mapped twice; {maps}; see {log_path}")
    # The first mapping lands at the start of the shared window and the second
    # one page-aligned run above it: two descriptors of one segment, one set of
    # frames.
    first, second = (int(value, 16) for value in maps)
    if first != 0x8000100000 or second != first + 2 * 4096:
        raise ValueError(f"{name}: the shared window placed the mappings wrong: {maps}; see {log_path}")
    unmaps = re.findall(r"^VANTHEOR shm: unmap pid=1 base=(0x[0-9a-f]+) pages=(\d+)$",
                        actual, re.MULTILINE)
    if [int(entry[0], 16) for entry in unmaps] != [second, first] or any(
            int(entry[1]) != 2 for entry in unmaps):
        raise ValueError(f"{name}: the shared mappings were not released; {unmaps}; see {log_path}")
    closed = re.search(r"^VANTHEOR shm: close pid=1 id=(\d+) frames=2 released=(\d+)$",
                       actual, re.MULTILINE)
    if not closed or closed[1] != identifier or int(closed[2]) != 2:
        raise ValueError(f"{name}: closing the segment did not free both frames; {closed and closed.groups()}; see {log_path}")

    for line in ("VANTHEOR proc: shm shared write seen",
                 "VANTHEOR proc: shm second mapping aliased",
                 "VANTHEOR shm: child overwrote it",
                 "VANTHEOR proc: shm parent done",
                 "VANTHEOR proc: exit pid=2 status=4",
                 "VANTHEOR proc: exit pid=1 status=0"):
        if line not in actual:
            raise ValueError(f"{name}: missing shared-memory evidence {line!r}; see {log_path}")
    for wrong in ("shm not shared", "shm stack not private", "shm alias diverged",
                  "shm alias not aliased", "shm second mapping wrong", "shm create failed",
                  "shm map failed", "shm unmap failed", "shm close failed"):
        if wrong in actual:
            raise ValueError(f"{name}: the program reported {wrong!r}; see {log_path}")

    # The stack page still goes through copy-on-write: the child's write to its
    # own copy must fault into a private frame, exactly like plain `fork`.
    cows = re.findall(r"^VANTHEOR memory: cow page=(0x[0-9a-f]+) shared=(0x[0-9a-f]+) "
                      r"private=(0x[0-9a-f]+) free=(\d+) faults=(\d+) pid=(\d+)$",
                      actual, re.MULTILINE)
    if not cows or any(entry[1] == entry[2] for entry in cows):
        raise ValueError(f"{name}: the private stack page was not copied; {cows}; see {log_path}")
    if len({entry[2] for entry in cows}) != len(cows):
        raise ValueError(f"{name}: both sides were given the same private frame; {cows}; see {log_path}")
    if actual.index("VANTHEOR proc: shm shared write seen") < actual.index(
            "VANTHEOR proc: exit pid=2 status=4"):
        raise ValueError(f"{name}: the parent read the segment before the child exited; see {log_path}")
    reclaims = re.findall(r"^VANTHEOR proc: reclaim pid=(\d+) frames=(\d+) free=(\d+) reason=(\w+)$",
                          actual, re.MULTILINE)
    if [entry[0] for entry in reclaims] != ["2", "1"]:
        raise ValueError(f"{name}: unexpected reclamation sequence {reclaims}; see {log_path}")
    # The child's two shared leaves must not be counted as frames it owns: the
    # segment keeps them alive after the child's address space is gone.
    if int(reclaims[0][1]) == 0:
        raise ValueError(f"{name}: the child's address space held no frames; {reclaims}; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def net_test(firmware: Firmware, timeout: float) -> None:
    """Boots with a real e1000 NIC and drives ARP, DHCP, ICMP, IRQ, and TCP."""
    name = "boot-net"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    payload = b"VANTHEOR-TCP"
    request = b"GET / HTTP/1.0\r\n\r\n"
    response = b"VANTHEOR-CLIENT-OK 200"
    active_port = 2324
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        host_port = probe.getsockname()[1]
    # The kernel opens its own connection to the host alias 10.0.2.2:2324 as
    # soon as the session loop starts, so this listener must exist before the
    # VM boots; otherwise the SYN is retried three times and reported failed.
    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        listener.bind(("127.0.0.1", active_port))
        listener.listen(1)
    except OSError as error:
        raise ValueError(f"{name}: cannot listen on 127.0.0.1:{active_port} for the "
                         f"active client: {error}") from error
    observed: dict[str, object] = {}

    def serve_active_client() -> None:
        """Accepts the guest's outbound connection and answers its request."""
        try:
            listener.settimeout(60)
            with listener.accept()[0] as connection:
                connection.settimeout(30)
                received = b""
                while len(received) < len(request):
                    chunk = connection.recv(64)
                    if not chunk:
                        break
                    received += chunk
                observed["request"] = received
                connection.sendall(response)
        except OSError as error:
            observed["error"] = str(error)

    server = threading.Thread(target=serve_active_client, daemon=True)
    server.start()
    # The TLS peer is OpenSSL behind tools/tls_server.py: the guest connects to
    # 10.0.2.2:4443, which the user-mode network maps to the host's loopback.
    tls_port = 4443
    tls_log = BUILD / "boot-net.tls.log"
    tls_request = BUILD / "boot-net.tls-request.bin"
    tls_log.unlink(missing_ok=True)
    tls_request.unlink(missing_ok=True)
    with tls_log.open("wb") as tls_output:
        tls_server = subprocess.Popen(
            [sys.executable, str(ROOT / "tools" / "tls_server.py"),
             "--port", str(tls_port), "--cert", str(BUILD / "tls-cert.pem"),
             "--request", str(tls_request), "--timeout", str(timeout)],
            cwd=ROOT, stdout=tls_output, stderr=subprocess.STDOUT)
    deadline = time.monotonic() + 60
    while "PORT=" not in tls_log.read_text(errors="replace"):
        if tls_server.poll() is not None:
            raise ValueError(f"{name}: the TLS server exited before listening: "
                             f"{tls_log.read_text(errors='replace')}")
        if time.monotonic() > deadline:
            raise ValueError(f"{name}: the TLS server did not bind port {tls_port}")
        time.sleep(0.05)
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", network=True,
                               host_forward=host_port)
        # The dump proves the IPv6 frames on the wire: the guest's solicitation
        # and advertisement plus the peer's solicitation cannot be inferred from
        # the kernel log alone.
        command += ["-object", "filter-dump,id=netdump,netdev=n0,file=../boot-net.pcap"]
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                # The listener is installed during boot and stays installed: the
                # outbound demo is started by the accepted connection itself, so
                # the forwarded host connection can arrive at any time.
                wait_for_marker(log_path, "VANTHEOR net: tcp endpoints server=listening",
                                process, deadline, name)
                with socket.create_connection(("127.0.0.1", host_port), timeout=10) as client:
                    client.settimeout(20)
                    client.sendall(payload)
                    echoed = b""
                    while len(echoed) < len(payload):
                        chunk = client.recv(64)
                        if not chunk:
                            break
                        echoed += chunk
                    if echoed != payload:
                        raise ValueError(f"{name}: TCP echo mismatch {echoed!r}; "
                                         f"logs: {log_path}, {qemu_log_path}")
                wait_for_marker(log_path, "VANTHEOR net: tcp closed", process,
                                time.monotonic() + timeout, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    server.join(timeout=5)
    listener.close()
    if tls_server.poll() is None:
        tls_server.kill()
    tls_server.wait(timeout=10)
    tls_text = tls_log.read_text(errors="replace")
    tls_expected = b"GET / HTTP/1.0\r\nHost: vantheor.local\r\n\r\n"
    if ("CIPHER=TLS_CHACHA20_POLY1305_SHA256" not in tls_text
            or "VERSION=TLSv1.3" not in tls_text):
        raise ValueError(f"{name}: OpenSSL did not complete a TLS 1.3 handshake with the "
                         f"guest: {tls_text.strip()!r}")
    if not tls_request.is_file() or tls_request.read_bytes() != tls_expected:
        raise ValueError(f"{name}: the TLS server did not receive {tls_expected!r}: "
                         f"{tls_request.read_bytes() if tls_request.is_file() else None!r}")
    if observed.get("request") != request:
        raise ValueError(f"{name}: the guest did not send {request!r} to 10.0.2.2:{active_port}: "
                         f"{observed}; logs: {log_path}, {qemu_log_path}")

    check_serial(log_path, (
        "VANTHEOR hw: pci devices=",
        "VANTHEOR net: e1000 bar=0x",
        "VANTHEOR net: arp request target=10.0.2.2 tx=1",
        "VANTHEOR net: arp reply from=10.0.2.2 mac=",
        "VANTHEOR net: arp cache target=10.0.2.2 mac=",
        "VANTHEOR net: dhcp discover transaction=",
        "VANTHEOR net: dhcp offer address=",
        "VANTHEOR net: dhcp request address=",
        "VANTHEOR net: dhcp ack address=",
        "VANTHEOR net: ipv4 configured address=",
        "VANTHEOR net: icmp echo id=",
        "VANTHEOR net: dns selftest name=\"example.com\"",
        "VANTHEOR net: dns query name=\"example.com\"",
        "VANTHEOR net: driver ready ",
        "VANTHEOR net: fragment reassembled id=",
        "VANTHEOR net: fragment selftest parts=2 bytes=40 datagrams=1 ok=1",
        "VANTHEOR net: ipv6 link-local ",
        "VANTHEOR net: ipv6 selftest checks=5/5",
        "VANTHEOR net: ipv6 global ",
        "VANTHEOR net: ipv6 ndp target=",
        "VANTHEOR net: icmpv6 echo source=",
        "VANTHEOR net: udp6 echo source=",
        "VANTHEOR net: ipv6 summary link_local=1 global=1 solicitations_answered=",
        "VANTHEOR net: tcp listen port=2323",
        "VANTHEOR net: tcp endpoints server=listening client=idle concurrent=yes",
        "VANTHEOR tls: connect target=10.0.2.2:4443 local_port=",
        "VANTHEOR tls: handshake cipher=0x1303 group=x25519 ",
        "VANTHEOR tls: request bytes=40 sent=yes",
        "VANTHEOR tls: response bytes=",
        "VANTHEOR tls: close sent=yes acknowledged=",
        "VANTHEOR net: irq route line=",
        "VANTHEOR net: irq line=",
        "VANTHEOR net: tcp syn peer=",
        "VANTHEOR net: tcp established peer=",
        "VANTHEOR net: tcp connect scheduled reason=inbound-established",
        "VANTHEOR net: tcp connect target=10.0.2.2:2324",
        "VANTHEOR net: tcp connected peer=10.0.2.2:2324 role=client",
        "VANTHEOR net: tcp client request bytes=18 sent=yes",
        "VANTHEOR net: tcp client response bytes=22",
        "VANTHEOR net: tcp client fin state=fin-wait",
    ))
    # The server's data phase and the client's handshake run on two independent
    # endpoints, so their lines interleave in either order: presence is asserted
    # here, while the client-side chain above stays strictly ordered.
    for marker in ("VANTHEOR net: tcp concurrent server=established client=closed",
                   "VANTHEOR net: tcp received bytes=",
                   "VANTHEOR net: tcp retransmit segment=data attempt=1",
                   "VANTHEOR net: tcp concurrent server=established client=syn-sent",
                   "VANTHEOR net: tcp concurrent server=established client=established"):
        check_serial(log_path, (marker,))
    # The two connections close independently, so the closing events of the
    # server and of the client may interleave: only their presence is asserted.
    for marker in ("VANTHEOR net: tcp client closed state=closed",
                   "VANTHEOR net: tcp concurrent server=established client=closed",
                   "VANTHEOR net: tcp retransmit segment=data attempt=2",
                   "VANTHEOR net: tcp fin peer=",
                   "VANTHEOR net: tcp closed state=closed"):
        check_serial(log_path, (marker,))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    pci = re.search(r"^VANTHEOR hw: pci devices=(\d+) storage=(\d+) usb=(\d+) network=(\d+) "
                    r"audio=(\d+) display=(\d+)$", actual, re.MULTILINE)
    if not pci or int(pci[4]) != 1:
        raise ValueError(f"{name}: PCI enumeration did not report the e1000 NIC; see {log_path}")
    controller = re.search(
        r"^VANTHEOR net: e1000 bar=(0x[0-9a-f]+) mac=([0-9a-f:]{17}) link=up speed=(\d+) duplex=(\w+)$",
        actual, re.MULTILINE)
    if not controller:
        raise ValueError(f"{name}: the e1000 identity line is missing; see {log_path}")
    reply = re.search(r"^VANTHEOR net: arp reply from=10\.0\.2\.2 mac=([0-9a-f:]{17}) status=ok$",
                      actual, re.MULTILINE)
    if not reply:
        raise ValueError(f"{name}: the gateway ARP reply is missing; see {log_path}")
    if reply[1] == controller[2]:
        raise ValueError(f"{name}: the reply came from the guest MAC, not the gateway; see {log_path}")
    lease = re.search(
        r"^VANTHEOR net: dhcp ack address=(\d+\.\d+\.\d+\.\d+) mask=(\d+\.\d+\.\d+\.\d+) "
        r"gateway=(\d+\.\d+\.\d+\.\d+) dns=(\d+\.\d+\.\d+\.\d+) server=(\d+\.\d+\.\d+\.\d+) "
        r"lease=(\d+) state=bound$", actual, re.MULTILINE)
    if not lease:
        raise ValueError(f"{name}: the DHCP lease was not acknowledged; see {log_path}")
    if lease[1] != "10.0.2.15" or lease[3] != "10.0.2.2" or int(lease[6]) <= 0:
        raise ValueError(f"{name}: the DHCP lease carried unexpected values: {lease.groups()}; "
                         f"see {log_path}")
    ping = re.search(
        r"^VANTHEOR net: icmp echo id=0x5641 seq=1 target=10\.0\.2\.2 reply=ok ttl=(\d+) bytes=(\d+)$",
        actual, re.MULTILINE)
    if not ping or int(ping[1]) == 0 or int(ping[2]) < 8:
        raise ValueError(f"{name}: the ICMP echo reply is missing or malformed; see {log_path}")
    route = re.search(
        r"^VANTHEOR net: irq route line=(\d+) pin=(\d+) gsi=(\d+) vector=45$", actual, re.MULTILINE)
    if not route or not 1 <= int(route[2]) <= 4:
        raise ValueError(f"{name}: the NIC interrupt route was not programmed; see {log_path}")
    interrupt = re.search(
        r"^VANTHEOR net: irq line=(\d+) pin=(\d+) gsi=(\d+) vector=45 rx_irqs=(\d+) frames=(\d+) "
        r"last=(\w+) icmp_type=(\d+) icmp_seq=(\d+) cause=(0x[0-9a-f]+) status=(\w+)$",
        actual, re.MULTILINE)
    if not interrupt:
        raise ValueError(f"{name}: the receive interrupt report is missing; see {log_path}")
    if interrupt[1] != route[1] or interrupt[3] != route[3]:
        raise ValueError(f"{name}: the interrupt report disagrees with the route; see {log_path}")
    if interrupt[10] != "ok" or int(interrupt[4]) < 1 or int(interrupt[5]) < 1:
        raise ValueError(f"{name}: no frame arrived through the NIC interrupt: "
                         f"{interrupt.groups()}; see {log_path}")
    if interrupt[6] != "icmp" or int(interrupt[7]) != 0 or int(interrupt[8]) != 2:
        raise ValueError(f"{name}: the interrupt did not deliver the echo reply: "
                         f"{interrupt.groups()}; see {log_path}")
    if int(interrupt[9], 16) == 0:
        raise ValueError(f"{name}: the interrupt cause register was empty; see {log_path}")
    syn = re.search(
        r"^VANTHEOR net: tcp syn peer=(\d+\.\d+\.\d+\.\d+):(\d+) irs=(\d+) iss=(\d+) "
        r"state=syn-received$", actual, re.MULTILINE)
    if not syn or syn[1] != "10.0.2.2":
        raise ValueError(f"{name}: the passive TCP open is missing; see {log_path}")
    established = re.search(
        r"^VANTHEOR net: tcp established peer=10\.0\.2\.2:(\d+) snd_wnd=(\d+) rcv_wnd=(\d+)$",
        actual, re.MULTILINE)
    if not established or int(established[2]) <= 0 or int(established[3]) <= 0:
        raise ValueError(f"{name}: the TCP handshake did not establish; see {log_path}")
    received = re.search(
        r'^VANTHEOR net: tcp received bytes=(\d+) total=\1 payload="([^"]*)"$', actual, re.MULTILINE)
    if not received or received[2] != payload.decode("ascii"):
        raise ValueError(f"{name}: the TCP payload was not received verbatim: "
                         f"{received.groups() if received else None}; see {log_path}")
    dropped = re.search(
        r"^VANTHEOR net: tcp retransmit segment=data attempt=1 reason=injected-drop bytes=(\d+)$",
        actual, re.MULTILINE)
    if not dropped or int(dropped[1]) != len(payload):
        raise ValueError(f"{name}: the controlled loss was not recorded; see {log_path}")
    resent = re.search(
        r"^VANTHEOR net: tcp retransmit segment=data attempt=2 sent=yes bytes=(\d+) seq=(\d+) "
        r"window=(\d+)$", actual, re.MULTILINE)
    if not resent or int(resent[1]) != len(payload) or int(resent[3]) <= 0:
        raise ValueError(f"{name}: the TCP retransmission was not sent; see {log_path}")
    echoed = re.search(r"^VANTHEOR net: tcp echo bytes=(\d+)$", actual, re.MULTILINE)
    if echoed and int(echoed[1]) != len(payload):
        raise ValueError(f"{name}: the TCP echo was not transmitted; see {log_path}")
    closed = re.search(
        r"^VANTHEOR net: tcp closed state=closed received=(\d+) echoed=(\d+) retransmits=(\d+)$",
        actual, re.MULTILINE)
    if not closed or int(closed[1]) != len(payload) or int(closed[2]) != len(payload):
        raise ValueError(f"{name}: the TCP connection did not close cleanly: "
                         f"{closed.groups() if closed else None}; see {log_path}")
    if int(closed[3]) != 1:
        raise ValueError(f"{name}: expected exactly one retransmission, saw {closed[3]}; "
                         f"see {log_path}")
    connect = re.search(
        r"^VANTHEOR net: tcp connect target=10\.0\.2\.2:(\d+) local_port=(\d+) iss=(\d+) "
        r"state=syn-sent$", actual, re.MULTILINE)
    if not connect or int(connect[1]) != active_port or int(connect[2]) in (2323, 0):
        raise ValueError(f"{name}: the outbound connection did not start: "
                         f"{connect.groups() if connect else None}; see {log_path}")
    connected = re.search(
        r"^VANTHEOR net: tcp connected peer=10\.0\.2\.2:2324 role=client snd_wnd=(\d+) "
        r"rcv_wnd=(\d+) irs=(\d+)$", actual, re.MULTILINE)
    if not connected or int(connected[1]) <= 0 or int(connected[2]) <= 0:
        raise ValueError(f"{name}: the outbound handshake did not complete: "
                         f"{connected.groups() if connected else None}; see {log_path}")
    client_request = re.search(r"^VANTHEOR net: tcp client request bytes=(\d+) sent=yes$",
                               actual, re.MULTILINE)
    if not client_request or int(client_request[1]) != len(request):
        raise ValueError(f"{name}: the client request was not transmitted: "
                         f"{client_request.groups() if client_request else None}; see {log_path}")
    client_response = re.search(
        r'^VANTHEOR net: tcp client response bytes=(\d+) total=(\d+) payload="([^"]*)"$',
        actual, re.MULTILINE)
    if (not client_response or client_response[3] != response.decode("ascii")
            or int(client_response[2]) != len(response)):
        raise ValueError(f"{name}: the client response was not received verbatim: "
                         f"{client_response.groups() if client_response else None}; see {log_path}")
    client_closed = re.search(
        r"^VANTHEOR net: tcp client closed state=closed responses=(\d+) bytes=(\d+) "
        r"retransmits=(\d+)$", actual, re.MULTILINE)
    if (not client_closed or int(client_closed[1]) != 1
            or int(client_closed[2]) != len(response)):
        raise ValueError(f"{name}: the outbound connection did not close after one exchange: "
                         f"{client_closed.groups() if client_closed else None}; see {log_path}")
    if int(syn[3]) == 0 or int(syn[4]) == 0:
        raise ValueError(f"{name}: the TCP initial sequence numbers were zero; see {log_path}")
    # IPv6: the kernel log reports what it decided, the capture proves the
    # frames really crossed the wire in both directions.
    summary = re.search(
        r"^VANTHEOR net: ipv6 summary link_local=1 global=1 solicitations_answered=(\d+) "
        r"ndp_entries=(\d+) tx_total=(\d+)$", actual, re.MULTILINE)
    if not summary:
        raise ValueError(f"{name}: the IPv6 summary line is missing; see {log_path}")
    guest_ns = guest_na = peer_frames = 0
    capture = BUILD / "boot-net.pcap"
    if not capture.is_file():
        raise ValueError(f"{name}: the packet capture is missing; see {capture}")
    data = capture.read_bytes()
    offset = 24
    guest_mac = controller[2].replace(":", "")
    while offset + 16 <= len(data):
        length = int.from_bytes(data[offset + 8:offset + 12], "little")
        frame = data[offset + 16:offset + 16 + length]
        offset += 16 + length
        if len(frame) < 55 or frame[12:14] != b"\x86\xdd":
            continue
        if frame[6:12].hex() == guest_mac:
            if frame[54] == 135:
                guest_ns += 1
            elif frame[54] == 136:
                guest_na += 1
        else:
            peer_frames += 1
    if guest_ns < 1 or guest_na < 1 or peer_frames < 1:
        raise ValueError(f"{name}: the IPv6 capture lacks the neighbour exchange "
                         f"(solicitations={guest_ns} advertisements={guest_na} "
                         f"peer_frames={peer_frames}); see {capture}")
    if int(summary[1]) < 1:
        raise ValueError(f"{name}: the guest answered no neighbour solicitation; "
                         f"see {log_path}")
    if "VANTHEOR net: icmpv6 echo source=" not in actual:
        raise ValueError(f"{name}: the ICMPv6 attempt was not logged; see {log_path}")
    # TLS: the log proves the guest finished the handshake, validated the
    # server's Ed25519 chain against its embedded root and decrypted the body;
    # the server's own log proves OpenSSL accepted the guest's keys.
    handshake = re.search(
        r"^VANTHEOR tls: handshake cipher=0x1303 group=x25519 key_share=32 server_finished=1 "
        r"client_finished=1 records=(\d+) handshake_bytes=(\d+) random=csprng "
        r"server_auth=chain peer_verified=1 chain_depth=2 cert_bytes=(\d+) anchors=1 "
        r"anchor=dev-ca clock=cmos now=(\d{9,}) status=ok$", actual, re.MULTILINE)
    if not handshake or int(handshake[1]) < 2 or int(handshake[2]) < 100:
        raise ValueError(f"{name}: the TLS handshake did not finish: "
                         f"{handshake.groups() if handshake else None}; see {log_path}")
    if int(handshake[3]) < 200:
        raise ValueError(f"{name}: the guest reported no certificate chain: "
                         f"{handshake[3]} bytes; see {log_path}")
    # 2020-01-01 .. 2100-01-01: a clock outside the certificate era would mean
    # the CMOS read is nonsense even though the chain still verified.
    if not 1577836800 <= int(handshake[4]) <= 4102444800:
        raise ValueError(f"{name}: the guest clock reads {handshake[4]}, which cannot be right; "
                         f"see {log_path}")
    # The handshake random is no longer the raw cycle counter: the pool reports
    # which sources it absorbed and how many hardware words it got.
    pool = re.search(r"^VANTHEOR entropy: sources=(\S+) rdrand=(\d+) "
                     r"absorbed=(\d+) fingerprint=([0-9a-f]{8}) output=32 health=ok$",
                     actual, re.MULTILINE)
    if not pool:
        raise ValueError(f"{name}: the entropy pool was not seeded; see {log_path}")
    if pool[1] != "rdrand,tsc,clock,stack" or int(pool[2]) != 4 or int(pool[3]) != 4:
        raise ValueError(f"{name}: the entropy pool absorbed {pool[2]} hardware words "
                         f"from {pool[1]} ({pool[3]} samples); see {log_path}")
    body = re.search(r'^VANTHEOR tls: response bytes=(\d+) text="([^"]*)" status=ok$',
                     actual, re.MULTILINE)
    if not body or not body[2].startswith("HTTP/1.0 200 OK"):
        raise ValueError(f"{name}: the decrypted response is missing: "
                         f"{body.groups() if body else None}; see {log_path}")
    if "VANTHEOR-TLS" not in body[2]:
        raise ValueError(f"{name}: the response body was truncated: {body[2]!r}; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def socket_test(firmware: Firmware, timeout: float) -> None:
    """Drives the socket API from the terminal against real host peers."""
    name = "boot-socket"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    guest_port = 2325
    active_port = 2324
    accepted_payload = b"SOCKET-PAYLOAD"
    accept_reply = b"SOCKET-REPLY"
    client_request = b"SOCKET-CLIENT-OK"
    server_reply = b"SOCKET-SERVER-OK"
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        monitor_port = probe.getsockname()[1]
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        host_port = probe.getsockname()[1]
    observed: dict[str, object] = {}
    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        listener.bind(("127.0.0.1", active_port))
        listener.listen(1)
    except OSError as error:
        raise ValueError(f"{name}: cannot listen on 127.0.0.1:{active_port} for the socket "
                         f"connect check: {error}") from error

    def serve_active_client() -> None:
        try:
            listener.settimeout(90)
            with listener.accept()[0] as connection:
                connection.settimeout(30)
                received = b""
                while len(received) < len(client_request):
                    chunk = connection.recv(64)
                    if not chunk:
                        break
                    received += chunk
                observed["request"] = received
                connection.sendall(server_reply)
        except OSError as error:
            observed["error"] = str(error)

    server = threading.Thread(target=serve_active_client, daemon=True)
    server.start()
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{monitor_port},server,nowait", network=True,
                               host_forward=host_port, host_forward_guest=guest_port)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", monitor_port), timeout=5) as monitor:
                    monitor.settimeout(20)
                    seen: dict[str, int] = {}

                    def run(line: str) -> None:
                        type_keys(monitor, line)
                        monitor.sendall(b"sendkey ret\n")
                        seen[line] = seen.get(line, 0) + 1
                        wait_for_count(log_path, f'VANTHEOR session: command="{line}"',
                                       seen[line], process, deadline, name)

                    run("socket open")
                    run(f"socket bind 0 {guest_port}")
                    run("socket listen 0")
                    # The forwarded host connection is accepted by SLIRP before
                    # the guest answers it, so the pending SYN is what `accept`
                    # completes once the command reaches the kernel.
                    with socket.create_connection(("127.0.0.1", host_port), timeout=20) as client:
                        client.settimeout(30)
                        run("socket accept 0")
                        client.sendall(accepted_payload)
                        run("socket recv 1")
                        run("socket send 1 SOCKET-REPLY")
                        echoed = b""
                        while len(echoed) < len(accept_reply):
                            chunk = client.recv(64)
                            if not chunk:
                                break
                            echoed += chunk
                        if echoed != accept_reply:
                            raise ValueError(f"{name}: the guest socket sent {echoed!r} instead "
                                             f"of {accept_reply!r}; logs: {log_path}, {qemu_log_path}")
                        run("socket close 1")
                    run("socket open")
                    opened = re.findall(
                        r'^VANTHEOR session: command="socket open" reply="SOCKET OPEN FD=(\d+)"',
                        log_path.read_text(encoding="ascii", errors="replace"), re.MULTILINE)
                    if not opened:
                        raise ValueError(f"{name}: the second socket was not allocated; "
                                         f"see {log_path}")
                    active_fd = opened[-1]
                    run(f"socket connect {active_fd} 10.0.2.2 {active_port}")
                    run(f"socket send {active_fd} SOCKET-CLIENT-OK")
                    run(f"socket recv {active_fd}")
                    run(f"socket close {active_fd}")
                    run("socket status")
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    server.join(timeout=5)
    listener.close()
    if observed.get("request") != client_request:
        raise ValueError(f"{name}: the guest socket did not send {client_request!r} to "
                         f"10.0.2.2:{active_port}: {observed}; logs: {log_path}, {qemu_log_path}")
    for marker in (
        f"VANTHEOR socket: op=bind fd=0 port={guest_port} status=ok",
        f"VANTHEOR socket: op=listen fd=0 port={guest_port} backlog=1 status=ok",
        "VANTHEOR socket: op=accept fd=1 listener=0 port=2325 peer=10.0.2.2:",
        f"VANTHEOR socket: op=recv fd=1 bytes={len(accepted_payload)} status=ok",
        f"VANTHEOR socket: op=send fd=1 bytes={len(accept_reply)} status=ok",
        f"VANTHEOR socket: op=close fd=1 sent={len(accept_reply)} "
        f"received={len(accepted_payload)} status=ok",
        f"VANTHEOR socket: op=connect fd={active_fd} local=",
        f"VANTHEOR socket: op=send fd={active_fd} bytes={len(client_request)} status=ok",
        f"VANTHEOR socket: op=recv fd={active_fd} bytes={len(server_reply)} status=ok",
        "VANTHEOR socket: op=status fds=",
    ):
        if marker not in log_path.read_text(encoding="ascii", errors="replace"):
            raise ValueError(f"{name}: missing {marker!r}; see {log_path}")
    actual = log_path.read_text(encoding="ascii", errors="replace")
    if (f'reply="SOCKET RECV FD=1 BYTES=14 TEXT={accepted_payload.decode()}"'
            not in actual):
        raise ValueError(f"{name}: the accepted socket did not read the host payload; "
                         f"see {log_path}")
    if (f'reply="SOCKET RECV FD={active_fd} BYTES=16 TEXT={server_reply.decode()}"'
            not in actual):
        raise ValueError(f"{name}: the connected socket did not read the host reply; "
                         f"see {log_path}")
    print(f"PASS {name} -> {log_path} accepted={len(accepted_payload)} "
          f"connected={len(server_reply)}", flush=True)


def power_test(firmware: Firmware, timeout: float) -> None:
    """Presses the emulated power button and waits for the ACPI S5 shutdown."""
    name = "boot-power"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    # The monitor's power button raises a real ACPI event: the
                    # guest must handle the SCI, not see a host-side reset.
                    monitor.sendall(b"system_powerdown\n")
                    time.sleep(0.2)
                    code = process.wait(timeout=timeout)
                if code != 0:
                    raise ValueError(f"QEMU did not power off cleanly, status {code}")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, (
        "VANTHEOR power: acpi pm1a event=0x",
        "pwrbtn=enabled",
        "VANTHEOR session: ready",
        "VANTHEOR power: acpi event pwrbtn",
        "VANTHEOR power: shutdown s5 control=0x",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    state = re.search(
        r"^VANTHEOR power: acpi pm1a event=(0x[0-9a-f]+) control=(0x[0-9a-f]+) "
        r"sci=(\d+) status=(0x[0-9a-f]+) pwrbtn=enabled s5=(\d) source=(\w+)$",
        actual, re.MULTILINE)
    if not state or int(state[3]) == 0:
        raise ValueError(f"{name}: the ACPI PM1 blocks were not armed; see {log_path}")
    if state[6] != "dsdt":
        raise ValueError(f"{name}: the S5 sleep type did not come from the DSDT; see {log_path}")
    sleep_type = int(state[5])
    shutdown = re.search(r"^VANTHEOR power: shutdown s5 control=(0x[0-9a-f]+) target=(0x[0-9a-f]+)$",
                         actual, re.MULTILINE)
    expected = sleep_type << 10 | 1 << 13
    if not shutdown or int(shutdown[2], 16) & 0x3c00 != expected:
        raise ValueError(f"{name}: SLP_TYP/SLP_EN were not written for S5; see {log_path}")
    print(f"PASS {name} -> {log_path}", flush=True)


def wait_for_count(log_path: Path, marker: str, count: int, process: subprocess.Popen,
                   deadline: float, name: str) -> None:
    """Waits until `marker` has appeared at least `count` times in the log."""
    while True:
        if process.poll() is not None:
            raise ValueError(f"{name}: QEMU quit before {marker!r} x{count}, status {process.returncode}")
        if log_path.exists() and log_path.read_text(errors="replace").count(marker) >= count:
            return
        if time.monotonic() >= deadline:
            raise ValueError(f"{name}: timed out waiting for {marker!r} x{count}")
        time.sleep(0.05)


def monitor_read(monitor: socket.socket, marker: str, timeout: float) -> str:
    """Reads HMP output until `marker` shows up."""
    buffer = b""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            chunk = monitor.recv(4096)
        except socket.timeout:
            continue
        if not chunk:
            break
        buffer += chunk
        if marker in buffer.decode(errors="replace"):
            return buffer.decode(errors="replace")
    raise ValueError(f"the monitor never reported {marker!r}")


def monitor_status(monitor: socket.socket, expected: str) -> None:
    monitor.sendall(b"info status\n")
    monitor_read(monitor, f"VM status: {expected}", 10)


def power_cycle_test(firmware: Firmware, timeout: float) -> None:
    """Reboots through the terminal, then suspends and wakes the machine."""
    name = "boot-power-cycle"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        # `reboot=True` leaves QEMU's reboot loop enabled: the guest really has to
        # reach the firmware again for the second boot line to appear.
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", reboot=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 3
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(2)
                    monitor_read(monitor, "(qemu)", 5)
                    type_keys(monitor, "reboot")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR power: reboot source=", process,
                                    deadline, name)
                    # The second loader line can only come from a real restart.
                    wait_for_count(log_path, LOADER_START, 2, process, deadline, name)
                    wait_for_count(log_path, "VANTHEOR session: ready", 2, process, deadline, name)
                    type_keys(monitor, "suspend")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR power: suspend s3", process, deadline, name)
                    # The hypervisor's own runstate is the proof that the S3 write
                    # was understood: the guest alone cannot fake "suspended".
                    monitor_status(monitor, "paused (suspended)")
                    monitor.sendall(b"system_wakeup\n")
                    monitor_status(monitor, "running")
                    # A wake restarts the CPU in real mode at the FACS vector. The
                    # guest must come back through its own trampoline and answer a
                    # command typed after the wake, or there is no resume.
                    wait_for_marker(log_path, "VANTHEOR power: resumed reason=s3", process,
                                    deadline, name)
                    time.sleep(1.0)
                    type_keys(monitor, "echo resumed", delay=0.5)
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'reply="resumed"', process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, (
        "VANTHEOR power: states s3=",
        "VANTHEOR power: reboot source=acpi",
        "VANTHEOR power: resume armed vector=0x0800:0x0000",
        "VANTHEOR power: suspend s3 control=0x",
        "VANTHEOR power: resumed reason=s3",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    boots = actual.count(LOADER_START)
    if boots != 2:
        raise ValueError(f"{name}: expected two boots, saw {boots}; see {log_path}")
    reboot = re.search(r"^VANTHEOR power: reboot source=(\w+) port=(0x[0-9a-f]+) "
                       r"value=(0x[0-9a-f]+)$", actual, re.MULTILINE)
    if not reboot:
        raise ValueError(f"{name}: the reboot line is malformed; see {log_path}")
    states = re.search(r"^VANTHEOR power: states s3=(\d) s3_source=(\w+) s5=(\d) "
                       r"reset=(0x[0-9a-f]+):(0x[0-9a-f]+)$", actual, re.MULTILINE)
    if not states:
        raise ValueError(f"{name}: the sleep-state line is missing; see {log_path}")
    if states[2] != "dsdt":
        raise ValueError(f"{name}: the S3 sleep type did not come from the DSDT; see {log_path}")
    if int(states[4], 16) != int(reboot[2], 16):
        raise ValueError(f"{name}: reboot did not use the FADT reset register; see {log_path}")
    suspend = re.search(r"^VANTHEOR power: suspend s3 control=(0x[0-9a-f]+) "
                        r"target=(0x[0-9a-f]+) source=(\w+)$", actual, re.MULTILINE)
    if not suspend:
        raise ValueError(f"{name}: the suspend line is malformed; see {log_path}")
    expected = int(states[1]) << 10 | 1 << 13
    if int(suspend[2], 16) & 0x3c00 != expected:
        raise ValueError(f"{name}: SLP_TYP/SLP_EN were not written for S3; see {log_path}")
    if suspend[3] != "dsdt":
        raise ValueError(f"{name}: S3 was not derived from the DSDT; see {log_path}")
    # The trampoline the guest armed must be the one the firmware entered, with
    # the same page tables the kernel was running on before the sleep.
    armed = re.search(r"^VANTHEOR power: resume armed vector=(0x[0-9a-f]+:0x[0-9a-f]+) "
                      r".*cr3=(0x[0-9a-f]+)", actual, re.MULTILINE)
    resumed = re.search(r"^VANTHEOR power: resumed reason=s3 "
                        r"vector=(0x[0-9a-f]+:0x[0-9a-f]+) .*cr3=(0x[0-9a-f]+)",
                        actual, re.MULTILINE)
    if not armed or not resumed:
        raise ValueError(f"{name}: the resume vector lines are malformed; see {log_path}")
    if armed[1] != resumed[1] or armed[2] != resumed[2]:
        raise ValueError(f"{name}: resumed at {resumed[1]} cr3={resumed[2]}, "
                         f"armed {armed[1]} cr3={armed[2]}; see {log_path}")
    command = re.search(r'^VANTHEOR session: command="echo resumed" reply="resumed"',
                        actual, re.MULTILINE)
    if not command:
        raise ValueError(f"{name}: the resumed session did not answer a command; see {log_path}")
    print(f"PASS {name} -> {log_path} boots={boots} reset=acpi:{reboot[2]}:{reboot[3]} "
          f"s3={states[1]} runstate=suspended->running guest_resumed=1", flush=True)


def read_ppm(data: bytes) -> tuple[int, int, bytes]:
    """Decodes a binary P6 PPM, the only screendump format QEMU writes."""
    fields: list[bytes] = []
    index = 0
    while len(fields) < 4:
        while index < len(data) and data[index:index + 1].isspace():
            index += 1
        if data[index:index + 1] == b"#":
            while index < len(data) and data[index:index + 1] != b"\n":
                index += 1
            continue
        start = index
        while index < len(data) and not data[index:index + 1].isspace():
            index += 1
        if start == index:
            raise ValueError("screendump header is truncated")
        fields.append(data[start:index])
    # Exactly one whitespace byte separates the header from the raster.
    index += 1
    width, height, maxval = int(fields[1]), int(fields[2]), int(fields[3])
    if fields[0] != b"P6" or maxval != 255:
        raise ValueError(f"screendump is not an 8-bit PPM: magic={fields[0]!r} max={maxval}")
    pixels = data[index:index + width * height * 3]
    if len(pixels) != width * height * 3:
        raise ValueError(f"screendump raster is truncated: {len(pixels)} bytes")
    return width, height, pixels


def gpu_test(firmware: Firmware, timeout: float) -> None:
    """Boots with a virtio-gpu card, drives its control queue, screenshots it."""
    name = "boot-gpu"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    screenshot = BUILD / f"{name}.ppm"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", gpu=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(15)
                    # The monitor captures the GPU's active scanout, so the pixels
                    # in the file are the ones the device is really displaying.
                    monitor.sendall(b"screendump screen.ppm\n")
                    captured = directory / "screen.ppm"
                    shot_deadline = time.monotonic() + 15
                    while not captured.is_file() and time.monotonic() < shot_deadline:
                        time.sleep(0.05)
                    time.sleep(0.2)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        if not (directory / "screen.ppm").is_file():
            raise ValueError(f"{name}: the monitor wrote no screendump; see {qemu_log_path}")
        shutil.copyfile(directory / "screen.ppm", screenshot)

    check_serial(log_path, (
        "VANTHEOR loader: GOP ",
        "VANTHEOR hw: pci devices=",
        "VANTHEOR gpu: virtio common=0x",
        "VANTHEOR gpu: scanout0=",
        "VANTHEOR gpu: scanout set=320x200 resource=1 accepted=1",
        "VANTHEOR gpu: msix vector=46",
        "VANTHEOR gpu: driver ready commands=7",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    loader = re.search(r"^VANTHEOR loader: GOP (\d+)x(\d+) ", actual, re.MULTILINE)
    framebuffer = re.search(r"^VANTHEOR kernel: framebuffer ready (\d+)x(\d+) ", actual,
                            re.MULTILINE)
    if not loader or not framebuffer:
        raise ValueError(f"{name}: the firmware framebuffer was not established; see {log_path}")
    if loader.groups() != framebuffer.groups():
        raise ValueError(f"{name}: the kernel framebuffer differs from the loader mode; see {log_path}")
    controller = re.search(
        r"^VANTHEOR gpu: virtio common=(0x[0-9a-f]+) notify=(0x[0-9a-f]+) queue=(\d+) "
        r"features=(0x[0-9a-f]+)/(0x[0-9a-f]+) scanouts=(\d+) status=(0x[0-9a-f]+)$",
        actual, re.MULTILINE)
    if not controller:
        raise ValueError(f"{name}: the virtio-gpu identity line is malformed; see {log_path}")
    if int(controller[6]) == 0:
        raise ValueError(f"{name}: virtio-gpu reports no scanout; see {log_path}")
    if int(controller[7], 16) & 0x0f != 0x0f:
        raise ValueError(f"{name}: virtio-gpu did not reach DRIVER_OK; see {log_path}")
    if int(controller[5], 16) & 1 == 0:
        raise ValueError(f"{name}: VIRTIO_F_VERSION_1 was not offered; see {log_path}")
    scanout = re.search(r"^VANTHEOR gpu: scanout0=(\d+)x(\d+) enabled=(\d) response=(0x[0-9a-f]+)$",
                        actual, re.MULTILINE)
    if not scanout or int(scanout[4], 16) != 0x1101:
        raise ValueError(f"{name}: the device display-info reply is missing; see {log_path}")
    msix = re.search(r"^VANTHEOR gpu: msix vector=(\d+) irqs=(\d+) status=(\w+)$",
                     actual, re.MULTILINE)
    if not msix or int(msix[1]) != 46 or msix[3] != "ok" or int(msix[2]) < 1:
        raise ValueError(f"{name}: the GPU MSI-X message never reached the IDT; see {log_path}")
    width, height, pixels = read_ppm(screenshot.read_bytes())
    if width < 320 or height < 200:
        raise ValueError(f"{name}: the screendump is smaller than the scanout: {width}x{height}")
    # The driver painted B=x, G=y, R=0x40 into the B8G8R8X8 backing store, so the
    # captured RGB triples prove the card is scanning out the kernel's resource.
    samples = ((0, 0), (1, 1), (63, 37), (160, 100), (255, 199), (319, 199))
    for x, y in samples:
        offset = (y * width + x) * 3
        expected = (0x40, y & 0xff, x & 0xff)
        found = tuple(pixels[offset:offset + 3])
        if found != expected:
            raise ValueError(
                f"{name}: scanout pixel {x},{y} is {found}, expected {expected}; see {screenshot}")
    print(f"PASS {name} -> {log_path} screenshot={screenshot} size={width}x{height} "
          f"msix_irqs={int(msix[2])}", flush=True)


def gpu_gl_test(firmware: Firmware, timeout: float) -> None:
    """Boots with a virgl-capable virtio-gpu and drives its 3D command path."""
    name = "boot-gpu-gl"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", gpu=True,
                               gpu_gl=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, (
        "VANTHEOR gpu: scanout2d status=rejected",
        "VANTHEOR gpu: virtio common=0x",
        "VANTHEOR gpu: virgl offered=1 capset=1",
        "VANTHEOR gpu: virgl context ctx=1 created=1",
        "VANTHEOR gpu: virgl resource id=2 format=b8g8r8a8 bind=render-target accepted=1",
        "VANTHEOR gpu: virgl submit3d bytes=4 accepted=1",
        "VANTHEOR gpu: virgl context ctx=1 destroyed=1",
        "VANTHEOR gpu: driver ready commands=7",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    features = re.search(r"^VANTHEOR gpu: virtio .* features=(0x[0-9a-f]+)/(0x[0-9a-f]+) ",
                         actual, re.MULTILINE)
    if not features or int(features[1], 16) & 1 == 0:
        raise ValueError(f"{name}: the device did not offer VIRTIO_GPU_F_VIRGL; see {log_path}")
    capset = re.search(
        r"^VANTHEOR gpu: virgl offered=1 capset=(\d+) version=(\d+) max_size=(\d+)$",
        actual, re.MULTILINE)
    if not capset or int(capset[1]) != 1 or int(capset[3]) <= 0:
        raise ValueError(f"{name}: the virgl capset query failed: "
                         f"{capset.groups() if capset else None}; see {log_path}")
    if re.search(r"^VANTHEOR gpu: virgl (?:resource|submit|context) .*accepted=0", actual,
                 re.MULTILINE):
        raise ValueError(f"{name}: the device rejected a 3D command; see {log_path}")
    qemu_text = qemu_log_path.read_text(errors="replace")
    if "virgl_renderer_submit_cmd failed" in qemu_text:
        raise ValueError(f"{name}: virglrenderer rejected the submitted stream; "
                         f"see {qemu_log_path}")
    print(f"PASS {name} -> {log_path} capset={capset[2]} max_size={capset[3]}", flush=True)


def _hda_boot(firmware: Firmware, timeout: float, name: str, backend: str) -> tuple[Path, Path, Path | None]:
    """Boots one HDA scenario and returns its serial, QEMU and wave logs."""
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    wave_path = BUILD / f"{name}.wav"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", hda=True,
                               hda_backend=backend)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        recorded = directory / "audio.wav"
        if backend != "wav":
            return log_path, qemu_log_path, None
        if not recorded.is_file():
            raise ValueError(f"{name}: the host captured no audio; see {qemu_log_path}")
        shutil.copyfile(recorded, wave_path)
    return log_path, qemu_log_path, wave_path


def hda_test(firmware: Firmware, timeout: float) -> None:
    """Boots with an Intel HDA codec, checks enumeration, playback and capture."""
    name = "boot-hda"
    log_path, qemu_log_path, wave_path = _hda_boot(firmware, timeout, name, "wav")

    check_serial(log_path, (
        "VANTHEOR hw: pci devices=",
        "VANTHEOR hda: controller gcap=0x",
        "VANTHEOR hda: codec addr=0 vendor=0x",
        "VANTHEOR hda: codec addr=0 function=0x",
        "VANTHEOR hda: stream dac=",
        "VANTHEOR hda: driver ready codecs=1",
        "VANTHEOR drivers: match device=pci:",
        "driver=hda version=1 priority=85 state=active cycles=",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    pci = re.search(r"^VANTHEOR hw: pci devices=(\d+) .* audio=(\d+) display=(\d+)$",
                    actual, re.MULTILINE)
    if not pci or int(pci[2]) != 1:
        raise ValueError(f"{name}: PCI enumeration did not report one audio function; "
                         f"see {log_path}")
    controller = re.search(
        r"^VANTHEOR hda: controller gcap=(0x[0-9a-f]+) out=(\d+) in=(\d+) "
        r"codecs=(0x[0-9a-f]+) bar0=(0x[0-9a-f]+)$", actual, re.MULTILINE)
    if not controller or int(controller[2]) < 1 or int(controller[4], 16) == 0:
        raise ValueError(f"{name}: the controller reported no output stream or codec: "
                         f"{controller.groups() if controller else None}; see {log_path}")
    codec = re.search(
        r"^VANTHEOR hda: codec addr=(\d+) vendor=(0x[0-9a-f]{4}):(0x[0-9a-f]{4}) "
        r"revision=(0x[0-9a-f]+) nodes=(\d+) start=(\d+)$",
        actual, re.MULTILINE)
    if not codec:
        raise ValueError(f"{name}: the codec identity line is malformed; see {log_path}")
    if int(codec[2], 16) in (0x0000, 0xffff):
        raise ValueError(f"{name}: the codec vendor id is invalid; see {log_path}")
    if int(codec[5]) < 1 or int(codec[6]) < 1:
        raise ValueError(f"{name}: the audio function group reported no subnodes; see {log_path}")
    function = re.search(
        r"^VANTHEOR hda: codec addr=0 function=(0x[0-9a-f]+) rates=(0x[0-9a-f]+) "
        r"formats=(0x[0-9a-f]+)$", actual, re.MULTILINE)
    if not function or int(function[1], 16) & 1 == 0:
        raise ValueError(f"{name}: the codec did not report an audio function group: "
                         f"{function.groups() if function else None}; see {log_path}")
    if int(function[2], 16) == 0 or int(function[3], 16) & 1 == 0:
        raise ValueError(f"{name}: the function group reported no PCM rate or format: "
                         f"{function.groups()}; see {log_path}")
    stream = re.search(
        r"^VANTHEOR hda: stream dac=(\d+) pin=(\d+) format=(0x[0-9a-f]+) tag=(\d+) "
        r"bytes=(\d+) lpib=(\d+) status=(0x[0-9a-f]+) status_text=played$",
        actual, re.MULTILINE)
    if not stream:
        raise ValueError(f"{name}: the PCM stream line is missing; see {log_path}")
    if int(stream[1]) < 1 or int(stream[5]) != 16000:
        raise ValueError(f"{name}: the stream did not name a converter and its byte count: "
                         f"{stream.groups()}; see {log_path}")
    if int(stream[3], 16) != 0x11 or int(stream[4]) != 1:
        raise ValueError(f"{name}: the stream is not 48 kHz/16-bit/stereo on tag 1: "
                         f"{stream.groups()}; see {log_path}")
    # The position register reaching the buffer length, or the completion status
    # bit, is the controller stating the descriptor list drained.
    if int(stream[6]) != 16000 and int(stream[7], 16) & 0x04 == 0:
        raise ValueError(f"{name}: the stream did not consume its buffer list: "
                         f"{stream.groups()}; see {log_path}")

    # The wave backend has no input capability, so the capture engine cannot be
    # fed; the driver must say that instead of inventing samples.
    capture_absent = re.search(
        r"^VANTHEOR hda: capture (status=unavailable reason=\S+|adc=\d+ pin=\d+ .*)$",
        actual, re.MULTILINE)
    if not capture_absent:
        raise ValueError(f"{name}: no capture evidence line; see {log_path}")
    if wave_path is None:
        raise ValueError(f"{name}: the wave backend produced no file; see {qemu_log_path}")
    data = wave_path.read_bytes()
    if len(data) <= 44 or data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError(f"{name}: the host WAV file is empty or not a RIFF wave; see {wave_path}")
    channels = int.from_bytes(data[22:24], "little")
    bits = int.from_bytes(data[34:36], "little")
    if channels != 2 or bits != 16:
        raise ValueError(f"{name}: the captured audio is not stereo 16-bit; see {wave_path}")
    # QEMU's wav backend leaves the RIFF and data sizes zeroed, so the payload is
    # everything the backend appended after the 44-byte header.
    payload = data[44:]
    samples = [int.from_bytes(payload[index:index + 2], "little", signed=True)
               for index in range(0, len(payload) - 1, 2)]
    peak = max((abs(sample) for sample in samples), default=0)
    if peak < 1000:
        raise ValueError(f"{name}: the host captured silence, so the converter never played; "
                         f"see {wave_path}")
    transitions = sum(1 for left, right in zip(samples, samples[1:])
                      if (left < 0) != (right < 0))
    if transitions < 8:
        raise ValueError(f"{name}: the captured audio is not a tone; see {wave_path}")

    # Second boot: the `none` backend advertises an input path, so the input
    # descriptor has to drain at 48 kHz. The backend feeds silence, so the
    # honest result is zero non-zero samples, not a claim of recorded sound.
    capture_name = "boot-hda-capture"
    capture_log, capture_qemu_log, _ = _hda_boot(firmware, timeout, capture_name, "none")
    capture_actual = capture_log.read_text(encoding="ascii", errors="replace")
    capture = re.search(
        r"^VANTHEOR hda: capture adc=(\d+) pin=(\d+) format=(0x[0-9a-f]+) tag=(\d+) "
        r"bytes=(\d+) lpib=(\d+) status=(0x[0-9a-f]+) nonzero=(\d+) host_input=(\w+)$",
        capture_actual, re.MULTILINE)
    if not capture:
        raise ValueError(f"{capture_name}: the capture stream line is missing; "
                         f"see {capture_log}, {capture_qemu_log}")
    if int(capture[1]) < 1 or int(capture[5]) != 16000:
        raise ValueError(f"{capture_name}: capture did not name an ADC and byte count: "
                         f"{capture.groups()}; see {capture_log}")
    if int(capture[3], 16) != 0x11 or int(capture[4]) != 2:
        raise ValueError(f"{capture_name}: capture is not 48 kHz/16-bit/stereo on tag 2: "
                         f"{capture.groups()}; see {capture_log}")
    if int(capture[6]) != 16000 and int(capture[7], 16) & 0x04 == 0:
        raise ValueError(f"{capture_name}: the input descriptor did not drain: "
                         f"{capture.groups()}; see {capture_log}")
    if capture[9] != "silence" or int(capture[8]) != 0:
        raise ValueError(f"{capture_name}: the silent backend produced samples, or the run "
                         f"was not reported as silence: {capture.groups()}; see {capture_log}")
    check_serial(capture_log, (
        "VANTHEOR hda: stream dac=",
        "VANTHEOR hda: capture adc=",
        "host_input=silence",
        "VANTHEOR hda: driver ready codecs=1",
    ))
    print(f"PASS {capture_name} -> {capture_log} adc={capture[1]} pin={capture[2]} "
          f"bytes={capture[5]} lpib={capture[6]} host_input={capture[9]}", flush=True)

    print(f"PASS {name} -> {log_path} wav={wave_path} vendor={codec[2]}:{codec[3]} "
          f"nodes={codec[5]} dac={stream[1]} pin={stream[2]} peak={peak} "
          f"samples={len(samples)} transitions={transitions}", flush=True)


def smp_test(firmware: Firmware, timeout: float) -> None:
    """Boots with four CPUs and checks the MADT-derived processor table."""
    name = "boot-smp"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               smp=4)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, (
        "VANTHEOR hw: pci devices=",
        "VANTHEOR hw: ioapic ",
        "VANTHEOR smp: cpus=4 bsp=",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    summary = re.search(r"^VANTHEOR smp: cpus=(\d+) bsp=(\d+) apic_ids=([\d,]+)$",
                       actual, re.MULTILINE)
    if not summary:
        raise ValueError(f"{name}: the SMP line is malformed; see {log_path}")
    cpus, bsp = int(summary.group(1)), int(summary.group(2))
    ids = [int(value) for value in summary.group(3).split(",")]
    if cpus != 4 or len(ids) != 4 or sorted(ids) != [0, 1, 2, 3]:
        raise ValueError(f"{name}: the processor table does not match -smp 4: "
                         f"{summary.group(0)}; see {log_path}")
    if bsp not in ids:
        raise ValueError(f"{name}: the bootstrap APIC id {bsp} is missing from the "
                         f"processor table {ids}; see {log_path}")
    bringup = re.search(
        r"^VANTHEOR smp: ap online=(\d+) cpus=(\d+) bsp=(\d+) vector=(\d+) gs=percpu$",
        actual, re.MULTILINE)
    if not bringup:
        raise ValueError(f"{name}: the application-processor line is malformed; see {log_path}")
    if int(bringup.group(1)) != 3 or int(bringup.group(2)) != 4:
        raise ValueError(f"{name}: only {bringup.group(1)} of {bringup.group(2)} "
                         f"application processors started; see {log_path}")
    ticks = re.search(
        r"^VANTHEOR smp: ap ticks=([\d:,]+) total=(\d+) stalled=(\d+)$",
        actual, re.MULTILINE)
    if not ticks:
        raise ValueError(f"{name}: the per-processor tick line is missing; see {log_path}")
    per_cpu = [entry.split(":") for entry in ticks.group(1).split(",")]
    if len(per_cpu) != 3 or any(int(value) <= 0 for _, value in per_cpu):
        raise ValueError(f"{name}: not every application processor took its timer: "
                         f"{ticks.group(0)}; see {log_path}")
    if int(ticks.group(3)) != 0:
        raise ValueError(f"{name}: a processor stalled: {ticks.group(0)}; see {log_path}")
    shoot = re.search(
        r"^VANTHEOR smp: tlb shootdown acks=(\d+) vector=(\d+) epoch=(\d+)$",
        actual, re.MULTILINE)
    if not shoot:
        raise ValueError(f"{name}: the translation shootdown line is missing; see {log_path}")
    if int(shoot.group(1)) != 3 or int(shoot.group(2)) != 0x23:
        raise ValueError(f"{name}: shootdown round trip did not reach every processor: "
                         f"{shoot.group(0)}; see {log_path}")
    shared = re.search(
        r"^VANTHEOR smp: shared=(\d+) per_cpu=(\d+) lag=(\d+) processors=(\d+)$",
        actual, re.MULTILINE)
    if not shared:
        raise ValueError(f"{name}: the shared-counter line is missing; see {log_path}")
    if int(shared.group(4)) != 3:
        raise ValueError(f"{name}: wrong processor count in {shared.group(0)}; see {log_path}")
    if int(shared.group(1)) < int(shared.group(2)) or int(shared.group(3)) > 3:
        raise ValueError(f"{name}: cross-processor atomic counter disagrees: "
                         f"{shared.group(0)}; see {log_path}")
    runs = re.search(
        r"^VANTHEOR sched: queues cpus=(\d+) dispatched=([\d:,]+) "
        r"migrated=(\d+) steals=(\d+) pinned=(\d+)$", actual, re.MULTILINE)
    if not runs:
        raise ValueError(f"{name}: the run-queue line is missing; see {log_path}")
    if int(runs.group(1)) != 4:
        raise ValueError(f"{name}: the run queues do not cover every processor: "
                         f"{runs.group(0)}; see {log_path}")
    queues = [entry.split(":") for entry in runs.group(2).split(",")]
    if len(queues) != 4 or any(int(value) <= 0 for _, value in queues):
        raise ValueError(f"{name}: a processor never dispatched a thread: "
                         f"{runs.group(0)}; see {log_path}")
    migrated, steals, pinned = (int(runs.group(index)) for index in (3, 4, 5))
    if migrated < 1 or steals != migrated:
        raise ValueError(f"{name}: no thread was stolen by an idle processor: "
                         f"{runs.group(0)}; see {log_path}")
    if pinned != 2:
        raise ValueError(f"{name}: unexpected pinned thread count: "
                         f"{runs.group(0)}; see {log_path}")
    wake = re.search(r"^VANTHEOR sched: wake ipi sent=(\d+) received=(\d+)$",
                     actual, re.MULTILINE)
    if not wake:
        raise ValueError(f"{name}: the wake IPI line is missing; see {log_path}")
    if int(wake.group(1)) < 1 or int(wake.group(2)) < 1:
        raise ValueError(f"{name}: a remote thread was never woken: "
                         f"{wake.group(0)}; see {log_path}")
    print(f"PASS {name} -> {log_path} cpus={cpus} bsp={bsp} apic_ids={ids} "
          f"ap_ticks={ticks.group(1)} shootdown_acks={shoot.group(1)} "
          f"shared={shared.group(1)} dispatched={runs.group(2)} "
          f"migrated={migrated} wake_sent={wake.group(1)}", flush=True)


def ahci_irq_test(firmware: Firmware, timeout: float) -> None:
    """Routes the SATA port interrupt and proves a completion reaches the handler."""
    name = "boot-ahci-irq"
    data_image = BUILD / "irq-data.img"
    # A data disk on ide.2 gives the controller one ATA port to interrupt on.
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "rescan")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_count(log_path, 'VANTHEOR session: command="rescan"',
                                   1, process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    actual = log_path.read_text(encoding="ascii", errors="replace")
    # The port line is routed and every implemented port has its causes unmasked.
    route = re.search(r"^VANTHEOR hw: ahci irq line=(\d+) pin=(\d+) gsi=(\d+) "
                      r"vector=(\d+) ports=(\d+) status=ready$", actual, re.MULTILINE)
    if not route or int(route[4]) != 47 or route[5] != "6":
        raise ValueError(f"{name}: the AHCI port interrupt was not routed; see {log_path}")
    # A read after routing is answered by the controller's own completion
    # interrupt, so the counter and the status bits are the handler's evidence.
    test = re.search(r"^VANTHEOR hw: ahci irq test vector=47 line=(\d+) gsi=(\d+) port=(\d+) "
                     r"irqs=(\d+) pxie=(0x[0-9a-f]+) is=(0x[0-9a-f]+) pxis=(0x[0-9a-f]+) "
                     r"events=(\d+) status=ok$", actual, re.MULTILINE)
    if not test:
        raise ValueError(f"{name}: no port interrupt was delivered; see {log_path}")
    if int(test[3]) != 2 or int(test[4]) < 1 or int(test[5], 16) == 0 or int(test[6], 16) == 0:
        raise ValueError(f"{name}: the interrupt evidence is inconsistent: "
                         f"{test.group(0)}; see {log_path}")
    scan = re.search(r"^VANTHEOR hw: ahci rescan ports=(\d+) attached=(\d+) irqs=(\d+) "
                     r"is=(0x[0-9a-f]+) pxis=(0x[0-9a-f]+) events=(\d+) changes=(\d+)$",
                     actual, re.MULTILINE)
    if not scan or (scan[1], scan[2], scan[7]) != ("6", "1", "0"):
        raise ValueError(f"{name}: the rescan did not describe the live ports; see {log_path}")
    if int(scan[3]) < 1:
        raise ValueError(f"{name}: the rescan lost the interrupt counter; see {log_path}")
    reply = re.search(r'^VANTHEOR session: command="rescan" reply="RESCAN PORTS=(\d+) '
                      r'ATTACHED=(\d+) CHANGES=(\d+)"', actual, re.MULTILINE)
    if not reply or (reply[1], reply[2], reply[3]) != ("6", "1", "0"):
        raise ValueError(f"{name}: the shell reported {reply.group(0) if reply else None}; "
                         f"see {log_path}")
    print(f"PASS {name} -> {log_path} line={route[1]} gsi={route[3]} "
          f"port={test[3]} irqs={test[4]} pxie={test[5]} pxis={test[7]}", flush=True)


def last_pointer(path: Path) -> tuple[int, int]:
    """Reads the pointer position from the last session summary line."""
    found = re.findall(r"pointer=(\d+),(\d+) theme=",
                       path.read_text(encoding="ascii", errors="replace"))
    if not found:
        return (0, 0)
    return (int(found[-1][0]), int(found[-1][1]))


def step_pointer(monitor: socket.socket, log_path: Path, process: subprocess.Popen,
                 deadline: float, name: str, target: tuple[int, int]) -> tuple[int, int]:
    """Moves the PS/2 pointer onto `target`, measuring it back from the shell.

    QEMU turns one HMP `mouse_move` into one PS/2 packet, so a large jump is
    truncated; the pointer is saturated into the top-left corner first, which
    makes the starting position known, and then moved in batches of at most 100
    pixels per packet. Each batch ends with an `uptime` so the shell summary
    prints the position the kernel actually holds.
    """
    for _ in range(6):
        monitor.sendall(b"mouse_move -400 -400\n")
        time.sleep(0.05)
    time.sleep(0.3)
    probes = 0
    pointer = last_pointer(log_path)
    for _ in range(10):
        pointer = last_pointer(log_path)
        delta_x = target[0] - pointer[0]
        delta_y = target[1] - pointer[1]
        if abs(delta_x) <= 6 and abs(delta_y) <= 6:
            return pointer
        steps = max(1, min(12, max(abs(delta_x), abs(delta_y)) // 60))
        move_x = int(round(delta_x / steps))
        move_y = int(round(delta_y / steps))
        for _ in range(steps):
            monitor.sendall(f"mouse_move {move_x} {move_y}\n".encode())
            time.sleep(0.04)
        time.sleep(0.3)
        probes += 1
        type_keys(monitor, "uptime")
        monitor.sendall(b"sendkey ret\n")
        wait_for_count(log_path, 'VANTHEOR session: command="uptime"', probes, process,
                       deadline, name)
    return last_pointer(log_path)


def focus_shell(monitor: socket.socket, log_path: Path, process: subprocess.Popen,
                deadline: float, name: str, attempts: int = 6) -> None:
    """Cycles the keyboard focus until the terminal answers.

    A click hands the focus to the window under the pointer, and how many `Tab`
    presses separate that window from the terminal depends on the stack, so the
    only reliable test is to type something harmless and see it answered.
    """
    for _ in range(attempts):
        monitor.sendall(b"sendkey tab\n")
        time.sleep(0.2)
        type_keys(monitor, "uptime")
        monitor.sendall(b"sendkey ret\n")
        until = time.monotonic() + 2.0
        while time.monotonic() < until:
            if 'command="uptime"' in log_path.read_text(encoding="ascii", errors="replace"):
                time.sleep(0.2)
                return
            time.sleep(0.1)
    raise ValueError(f"{name}: the terminal never took the keyboard back")


def pointer_sweep(monitor: socket.socket, target: tuple[int, int]) -> None:
    """Walks the PS/2 pointer onto `target` without touching the keyboard.

    `step_pointer` reads the position back by typing `uptime`, which needs the
    shell focused; a click has to land while the window under the pointer keeps
    the focus, so this variant saturates into the corner (a known origin) and
    then sends packets of at most 100 pixels, which QEMU does not truncate.
    """
    for _ in range(8):
        monitor.sendall(b"mouse_move -200 -200\n")
        time.sleep(0.05)
    time.sleep(0.4)
    remaining = [target[0], target[1]]
    for _ in range(40):
        if max(abs(remaining[0]), abs(remaining[1])) <= 4:
            break
        step_x = max(-100, min(100, remaining[0]))
        step_y = max(-100, min(100, remaining[1]))
        monitor.sendall(f"mouse_move {step_x} {step_y}\n".encode())
        remaining[0] -= step_x
        remaining[1] -= step_y
        time.sleep(0.05)
    time.sleep(0.4)


def browser_test(firmware: Firmware, timeout: float) -> None:
    """Opens the built-in pages and checks the HTML subset renderer end to end."""
    name = "boot-browser"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    # A host web server answers the browser's GET through the user-mode
    # network's host alias 10.0.2.2, so the fetch crosses a real TCP connection
    # and the response body is rendered by the same HTML subset as the built-in
    # pages.
    page_body = ("<html><head><title>Network page</title></head><body>"
                 "<h1>Fetched over HTTP</h1>"
                 "<p style=\"color:#7c4dff\">The browser sent a GET request and "
                 "rendered the body the host answered with.</p>"
                 "<hr style=\"height:4px;color:#a3e635\">"
                 "<p>Assets, scripts, stylesheets and forms are not fetched.</p>"
                 "</body></html>").encode("ascii")
    page_response = (b"HTTP/1.0 200 OK\r\nContent-Type: text/html\r\nContent-Length: "
                     + str(len(page_body)).encode("ascii")
                     + b"\r\nConnection: close\r\n\r\n" + page_body)
    web = socket.socket()
    web.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    web.bind(("127.0.0.1", 0))
    web.listen(1)
    web_port = web.getsockname()[1]
    web_request: list[bytes] = []

    def serve_page() -> None:
        """Accepts the guest's GET and answers with the HTML above."""
        try:
            # The network steps run at the end of a long scripted session, so the
            # accept window has to cover the whole scenario, not just the fetch.
            web.settimeout(300)
            with web.accept()[0] as connection:
                connection.settimeout(20)
                received = b""
                while b"\r\n\r\n" not in received and len(received) < 1024:
                    chunk = connection.recv(256)
                    if not chunk:
                        break
                    received += chunk
                web_request.append(received)
                connection.sendall(page_response)
        except OSError as error:
            web_request.append(f"error {error}".encode("ascii", "replace"))

    server = threading.Thread(target=serve_page, daemon=True)
    server.start()
    remote_url = f"http://10.0.2.2:{web_port}/"
    refused_url = "http://10.0.2.2:1/"
    # A browse command that opens or re-focuses the window takes keyboard focus
    # away from the terminal, so focus is cycled back with Tab between steps.
    # The first link sits below the fold once the images are at the top of the
    # page: PageDown scrolls the focused browser window by keyboard, then `click`
    # reads the reported rectangle, subtracts the logged scroll offset and
    # drives the same hit test the pointer uses.
    script = (("type", "browse", False),
              ("key", "pgdn", False),
              ("click", None, False),
              ("type", "browse back", False),
              ("click-command", None, False),
              ("type", "browse back", False),
              ("type", "browse forward", False),
              ("type", "browse about:nowhere", True),
              ("type", "browse home", False),
              # The unstyled page is captured before the style page replaces it,
              # so the two screenshots can be compared pixel by pixel. `browse
              # home` focuses the browser window, so Tab hands the keyboard back
              # to the shell for the next command.
              ("shot", "home", True),
              # `browse` re-focuses the browser window, so a Tab is needed
              # between two commands to hand the keyboard back to the shell.
              # The captures stay before each Tab: raising the terminal would
              # put it over the page the screenshot is meant to check.
              ("type", "browse about:style", False),
              ("shot", "style", False),
              ("tab", None, False),
              # The extras page carries a `<style>` element, a `<pre>` listing and
              # a table; its screenshot proves the three reached the framebuffer.
              ("type", "browse about:layout", False),
              ("shot", "layout", False),
              ("tab", None, False),
              # The network steps come last: the successful fetch proves a real
              # GET round trip, and the closed port proves a failure shows the
              # generated error page instead of keeping the old document.
              ("type", f"browse {remote_url}", False),
              ("shot", "net", False),
              ("tab", None, False),
              ("type", f"browse {refused_url}", False))

    def first_link_rect() -> list[int]:
        """First link rectangle of the home page, in page space, from the log."""
        match = re.search(r"^VANTHEOR browser: open page=about:home .* "
                          r"link0=(\d+),(\d+),(\d+),(\d+)$",
                          log_path.read_text(encoding="ascii", errors="replace"),
                          re.MULTILINE)
        if not match:
            raise ValueError(f"{name}: the home page reported no link rectangle")
        return [int(value) for value in match.groups()]

    def page_scroll() -> int:
        """Scroll offset the browser logged after the keyboard scroll."""
        found = re.findall(r"^VANTHEOR browser: scroll offset=(\d+)$",
                           log_path.read_text(encoding="ascii", errors="replace"),
                           re.MULTILINE)
        return int(found[-1]) if found else 0

    def page_crop(ppm: bytes) -> bytes:
        """Returns the page area of a P6 screendump, or nothing if it is short."""
        header, _, raster = ppm.partition(b"\n255\n")
        fields = header.split()
        if len(fields) < 3:
            return b""
        width = int(fields[1])
        left, top, width_px, height_px = 267, 309, 490, 240
        if len(raster) < (top + height_px) * width * 3:
            return b""
        rows = []
        for row in range(top, top + height_px):
            start = (row * width + left) * 3
            rows.append(raster[start:start + width_px * 3])
        return b"".join(rows)

    def page_has_content(crop: bytes) -> bool:
        """True when the page area carries more than its flat background colour.

        The check must not assume a text colour: the stylesheet page paints
        mostly `#f0a35e`/`#38bdf8`/`#f7b267`, so a fixed `#e6edf5` count would
        never accept a complete frame and the capture would keep whatever torn
        dump happened to be written last.
        """
        lit = 0
        for offset in range(0, len(crop) - 2, 3):
            if crop[offset:offset + 3] != b"\x07\x0b\x10":
                lit += 1
                if lit >= 300:
                    return True
        return False

    def capture(monitor: socket.socket, directory: Path, name: str) -> None:
        """Writes one screendump once the desktop has finished a frame.

        The guest repaints the whole desktop when input arrives, so a single
        dump can land on a half-drawn frame: an empty window body with the page
        missing. Two consecutive dumps whose page area is identical and carries
        painted pixels are accepted; without a stable pair the last dump is kept
        so the pixel checks report the real state.
        """
        target = directory / name
        previous = b""
        for _ in range(16):
            target.unlink(missing_ok=True)
            monitor.sendall(f"screendump {name}\n".encode())
            shot_deadline = time.monotonic() + 15
            while not target.is_file() and time.monotonic() < shot_deadline:
                time.sleep(0.05)
            time.sleep(0.2)
            if not target.is_file():
                raise ValueError(f"the monitor wrote no {name} screendump")
            # QEMU can still hold the freshly written PPM for a moment on
            # Windows; retry instead of failing the scenario with WinError 32.
            current = b""
            read_deadline = time.monotonic() + 5
            while True:
                try:
                    current = target.read_bytes()
                    break
                except PermissionError:
                    if time.monotonic() > read_deadline:
                        raise
                    time.sleep(0.05)
            if previous:
                crop = page_crop(current)
                if crop == page_crop(previous) and page_has_content(crop):
                    return
            previous = current

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", network=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 3
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    for action, payload, reclaim in script:
                        if action == "type":
                            type_keys(monitor, payload)
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_count(log_path,
                                           f'VANTHEOR session: command="{payload}"',
                                           1, process, deadline, name)
                        elif action == "click":
                            # The link sits below the fold once the images are at
                            # the top of the page, so the pointer step scrolls it
                            # into view first: its screen position is the page
                            # rectangle minus the scroll offset the reply named.
                            rect = first_link_rect()
                            scroll = page_scroll()
                            # Slot 6 puts the window at (252, 244); the page origin
                            # inside it is (15, 65).
                            target = (252 + 15 + rect[0] + rect[2] // 2,
                                      244 + 65 + rect[1] + rect[3] // 2 - scroll)
                            # A real PS/2 motion sweep keeps the browser focused
                            # and on top, then a real button packet navigates:
                            # the same hit test a user's click goes through.
                            pointer_sweep(monitor, target)
                            wait_for_count(log_path, "VANTHEOR browser: hover page=about:security",
                                           1, process, deadline, name)
                            monitor.sendall(b"mouse_button 1\n")
                            time.sleep(0.2)
                            monitor.sendall(b"mouse_button 0\n")
                            wait_for_count(log_path, "VANTHEOR browser: click page=about:security",
                                           1, process, deadline, name)
                            # The keyboard goes back to the shell for the steps
                            # that follow.
                            focus_shell(monitor, log_path, process, deadline, name)
                        elif action == "click-command":
                            # The command path takes page coordinates, so the
                            # rectangle centre is sent as it was reported.
                            rect = first_link_rect()
                            payload = (f"browse click {rect[0] + rect[2] // 2} "
                                       f"{rect[1] + rect[3] // 2}")
                            type_keys(monitor, payload)
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_count(log_path,
                                           f'VANTHEOR session: command="{payload}"',
                                           1, process, deadline, name)
                        elif action == "tab":
                            # Hands the keyboard from the focused browser window
                            # back to the terminal, which `browse` re-focused.
                            monitor.sendall(b"sendkey tab\n")
                            time.sleep(0.3)
                        elif action == "key":
                            monitor.sendall(f"sendkey {payload}\n".encode())
                            # The focused browser window consumes PageDown and
                            # logs the offset the pointer step has to subtract.
                            wait_for_count(log_path, "VANTHEOR browser: scroll offset=",
                                           1, process, deadline, name)
                        elif action == "shot":
                            capture(monitor, directory, f"{payload}.ppm")
                        if reclaim:
                            monitor.sendall(b"sendkey tab\n")
                            time.sleep(0.2)
                    # The compositor draws the page every frame; one capture is
                    # checkable evidence that the window really shows the text.
                    capture(monitor, directory, "browser.ppm")
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        if not (directory / "browser.ppm").is_file():
            raise ValueError(f"{name}: the monitor wrote no screendump; see {qemu_log_path}")
        for shot in ("browser", "home", "style", "layout", "net"):
            suffix = "" if shot == "browser" else f"-{shot}"
            shutil.copyfile(directory / f"{shot}.ppm", BUILD / f"{name}{suffix}.ppm")

    # The web server saw the request the kernel logged, which is the evidence
    # that the page came over TCP and not from a built-in constant.
    server.join(timeout=10)
    web.close()
    request_bytes = web_request[0] if web_request else b""
    expected_request = (f"GET / HTTP/1.0\r\nHost: 10.0.2.2:{web_port}\r\n"
                        .encode("ascii"))

    actual = log_path.read_text(encoding="ascii", errors="replace")
    if not request_bytes.startswith(expected_request):
        raise ValueError(f"{name}: the host web server received {request_bytes!r}, "
                         f"expected {expected_request!r}; see {log_path}")
    fetch = re.findall(r"^VANTHEOR http: get url=(\S+) scheme=(\w+) host=(\S+) status=(\d+) "
                       r"received=(\d+) body=(\d+)$", actual, re.MULTILINE)
    if [(entry[0], entry[1], entry[3]) for entry in fetch] != [(remote_url, "http", "200")]:
        raise ValueError(f"{name}: the successful fetch is missing: {fetch}; see {log_path}")
    if not 0 < int(fetch[0][5]) <= int(fetch[0][4]):
        raise ValueError(f"{name}: the response body was not delimited: {fetch}; "
                         f"see {log_path}")
    failed = re.search(r"^VANTHEOR http: get url=" + re.escape(refused_url)
                       + r" status=failed stage=connect reason=(\S+)$", actual, re.MULTILINE)
    if not failed:
        raise ValueError(f"{name}: the closed port did not produce an error page; "
                         f"see {log_path}")
    # Boot self-check: every page lays out inside the column, every anchor
    # resolves and every character has a glyph in the checked-in font.
    selftest = re.search(r"^VANTHEOR browser: pages=(\d+) nodes=(\d+) lines=(\d+) links=(\d+) "
                         r"anchors=(\d+) glyphs=(\d+) missing=(\d+) bold=(\d+) italic=(\d+) "
                         r"code=(\d+) images=(\d+) bitmap_px=(\d+) colours=(\d+) coloured=(\d+) "
                         r"centred=(\d+) rules=(\d+) width=(\d+) widest=(\d+) "
                         r"inputs=(\d+) pre=(\d+) table_rows=(\d+) table_cells=(\d+) "
                         r"sheets=(\d+) parsed=(\d+) layout=ok$",
                         actual, re.MULTILINE)
    if not selftest:
        raise ValueError(f"{name}: the browser self-check is missing; see {log_path}")
    pages, nodes, lines, links, anchors = (int(selftest[1]), int(selftest[2]),
                                           int(selftest[3]), int(selftest[4]),
                                           int(selftest[5]))
    missing, width, widest = int(selftest[7]), int(selftest[17]), int(selftest[18])
    bold, italic, code = int(selftest[8]), int(selftest[9]), int(selftest[10])
    images, bitmap_px = int(selftest[11]), int(selftest[12])
    colours, coloured = int(selftest[13]), int(selftest[14])
    centred, rules = int(selftest[15]), int(selftest[16])
    inputs = int(selftest[19])
    pre_bytes, table_rows, table_cells = int(selftest[20]), int(selftest[21]), int(selftest[22])
    sheets = int(selftest[23])
    if pages != 6 or nodes < 15 or lines < 20 or links != 3 or anchors != 3:
        raise ValueError(f"{name}: unexpected page totals: {selftest.group(0)}")
    if missing != 0 or widest > width:
        raise ValueError(f"{name}: glyph or overflow failure: {selftest.group(0)}")
    # The style subset must reach the layout: two interned colours, coloured runs,
    # a non-left alignment and at least one rule per page.
    if colours < 2 or coloured < 2 or centred < 1 or rules < 2:
        raise ValueError(f"{name}: the style subset did not reach the layout: "
                         f"{selftest.group(0)}")
    if inputs < 1:
        raise ValueError(f"{name}: the pages declared no form input: {selftest.group(0)}")
    # `<pre>` keeps its whitespace, `<table>` positions equal columns and the
    # `<style>` element contributes selectors the parser has to apply.
    if pre_bytes < 20 or table_rows < 3 or table_cells < 6 or sheets < 4:
        raise ValueError(f"{name}: pre/table/stylesheet did not reach the layout: "
                         f"{selftest.group(0)}")
    # Both bitmap encodings are decoded from generated assets at boot: one P6
    # PPM of 64x48 and one 48x32 RLE bitmap, so 4608 decoded pixels in total.
    if images != 2 or bitmap_px != 64 * 48 + 48 * 32:
        raise ValueError(f"{name}: unexpected image totals: {selftest.group(0)}")
    decoded = re.findall(r"^VANTHEOR browser: image src=(/\S+) format=(ppm|rle) "
                         r"width=(\d+) height=(\d+) pixels=(\d+) encoded=(\d+) checksum=0x[0-9a-f]{8}$",
                         actual, re.MULTILINE)
    if [(entry[0], entry[1]) for entry in decoded] != [("/media/logo.ppm", "ppm"),
                                                       ("/media/stripes.rle", "rle")]:
        raise ValueError(f"{name}: the bitmap assets were not decoded: {decoded}; see {log_path}")
    if any(int(entry[2]) * int(entry[3]) != int(entry[4]) for entry in decoded):
        raise ValueError(f"{name}: the decoded pixel counts disagree: {decoded}")
    # Inline emphasis has to reach the layout, not just the parser: the built-in
    # pages carry bold, italic and code runs and the self-check counts them.
    if bold < 4 or italic < 4 or code < 2:
        raise ValueError(f"{name}: inline emphasis did not reach the runs: "
                         f"bold={bold} italic={italic} code={code}")
    # Opening a page reports the parsed tree the compositor is about to draw.
    opened = re.findall(r"^VANTHEOR browser: open page=(about:\w+) nodes=(\d+) lines=(\d+) "
                        r"links=(\d+) images=(\d+)(?: link0=\S+)?$", actual, re.MULTILINE)
    if [entry[0] for entry in opened] != ["about:home", "about:home", "about:home",
                                          "about:security", "about:home", "about:style",
                                          "about:layout"]:
        raise ValueError(f"{name}: the pages opened were {opened}; see {log_path}")
    if [int(entry[3]) for entry in opened] != [2, 2, 2, 0, 2, 0, 0]:
        raise ValueError(f"{name}: unexpected link counts {opened}; see {log_path}")
    if [int(entry[4]) for entry in opened] != [2, 2, 2, 0, 2, 0, 0]:
        raise ValueError(f"{name}: unexpected image counts {opened}; see {log_path}")
    # Clicking a link goes through the same hit test and navigation as the
    # command path; the pointer has to reach the rectangle first, which is what
    # the hover line proves.
    if not re.search(r"^VANTHEOR browser: hover page=about:security link=0$", actual,
                     re.MULTILINE):
        raise ValueError(f"{name}: the pointer over the first link raised no hover; see {log_path}")
    if re.findall(r"^VANTHEOR browser: click page=(about:\w+)", actual, re.MULTILINE) \
            != ["about:security", "about:security"]:
        raise ValueError(f"{name}: clicking the first link did not navigate; see {log_path}")
    # The window title bar follows the document `<title>`: a command and a click
    # both rename the window, so the sequence has to show home, security home.
    titles = re.findall(r'^VANTHEOR wm: title kind=browser text="([^"]*)" bytes=(\d+)$',
                        actual, re.MULTILINE)
    if [entry[0] for entry in titles] != ["VANTHEOR Home", "Security model", "VANTHEOR Home",
                                          "Security model", "VANTHEOR Home", "Security model",
                                          "VANTHEOR Home", "Style subset", "Layout extras",
                                          "Network page", "Network error"]:
        raise ValueError(f"{name}: the browser window title did not follow the page: "
                         f"{titles}; see {log_path}")
    if any(int(entry[1]) != len(entry[0]) for entry in titles):
        raise ValueError(f"{name}: the recorded title length is wrong: {titles}")
    # The first navigation is a real PS/2 button packet: the driver logs the
    # press it decoded, and the click line must follow it, so the navigation is
    # attributed to the button and not to the command that comes later.
    pressed = [match.start() for match in
               re.finditer(r"^VANTHEOR input: button pressed=1 pointer=\d+,\d+ buttons=1$",
                           actual, re.MULTILINE)]
    clicked = [match.start() for match in
               re.finditer(r"^VANTHEOR browser: click page=about:security", actual,
                           re.MULTILINE)]
    if not pressed or not clicked or pressed[0] > clicked[0]:
        raise ValueError(f"{name}: no real button press preceded the first navigation; "
                         f"see {log_path}")
    # The shell replies with the same numbers it logged, and rejects unknown
    # addresses instead of rendering a blank page. Line counts depend on the
    # width the window manager gives the window, so only the stable fields are
    # pinned.
    replies = re.findall(r'^VANTHEOR session: command="(browse[^"]*)" reply="([^"]*)"',
                         actual, re.MULTILINE)
    # Every step's reply is checked in order: navigation, the click, back,
    # forward, the rejected address and the return to the home page.
    steps = [
        (r"browse", r"BROWSE PAGE=about:home NODES=9 LINES=\d+ LINKS=2"),
        (r"browse back", r"BROWSE PAGE=about:home NODES=9 LINES=\d+ LINKS=2"),
        (r"browse click \d+ \d+",
         r"BROWSE CLICK PAGE=about:security NODES=8 LINES=\d+ LINKS=0"),
        (r"browse back", r"BROWSE PAGE=about:home NODES=9 LINES=\d+ LINKS=2"),
        (r"browse forward", r"BROWSE PAGE=about:security NODES=8 LINES=\d+ LINKS=0"),
        (r"browse about:nowhere", r"BROWSE FAILED no such page"),
        (r"browse home", r"BROWSE PAGE=about:home NODES=9 LINES=\d+ LINKS=2"),
        (r"browse about:style", r"BROWSE PAGE=about:style NODES=6 LINES=\d+ LINKS=0"),
        (r"browse about:layout", r"BROWSE PAGE=about:layout NODES=5 LINES=\d+ LINKS=0"),
        (r"browse http://10\.0\.2\.2:\d+/",
         r"BROWSE PAGE=http://10\.0\.2\.2:\d+/ NODES=\d+ LINES=\d+ LINKS=0"),
        (r"browse http://10\.0\.2\.2:1/",
         r"BROWSE PAGE=http://10\.0\.2\.2:1/ NODES=\d+ LINES=\d+ LINKS=0"),
    ]
    if len(replies) != len(steps):
        raise ValueError(f"{name}: expected {len(steps)} replies, saw {replies}; see {log_path}")
    for (command, reply), (command_pattern, reply_pattern) in zip(replies, steps):
        if not re.fullmatch(command_pattern, command) or not re.fullmatch(reply_pattern, reply):
            raise ValueError(f"{name}: step {command!r} -> {reply!r} did not match "
                             f"{command_pattern!r} -> {reply_pattern!r}")
    # Pixel check: two screendumps, one per page. The home page proves text,
    # headings and both decoded bitmaps reach the framebuffer; the style page
    # proves the CSS subset changes what is painted: the same sentence appears
    # twice in one colour, left-aligned first and centred second, next to a rule
    # whose thickness and colour come from the document. The last two captures
    # are the network page the host served and the error page a refused
    # connection produced.
    ppm_width, ppm_height, pixels = read_ppm((BUILD / f"{name}-style.ppm").read_bytes())
    if (ppm_width, ppm_height) != (1920, 1200):
        raise ValueError(f"{name}: unexpected scanout {ppm_width}x{ppm_height}")
    home_width, home_height, home_pixels = read_ppm(
        (BUILD / f"{name}-home.ppm").read_bytes())
    if (home_width, home_height) != (ppm_width, ppm_height):
        raise ValueError(f"{name}: the two screendumps disagree: "
                         f"{home_width}x{home_height} vs {ppm_width}x{ppm_height}")
    net_width, net_height, net_pixels = read_ppm((BUILD / f"{name}-net.ppm").read_bytes())
    error_width, error_height, error_pixels = read_ppm((BUILD / f"{name}.ppm").read_bytes())
    if (net_width, net_height) != (ppm_width, ppm_height) \
            or (error_width, error_height) != (ppm_width, ppm_height):
        raise ValueError(f"{name}: the network screendumps disagree: "
                         f"{net_width}x{net_height} and {error_width}x{error_height}")
    x0, y0, page_w, page_h = 267, 309, 490, 240
    background = (0x07, 0x0b, 0x10)
    # Each asset is two flat colour blocks, so the count per colour is known:
    # the PPM is 64x48 split down the middle, the RLE bitmap is 48x32 with
    # alternating rows.
    expected = {
        (0x1f, 0x6f, 0xeb): 32 * 48,
        (0xf2, 0xa3, 0x3c): 32 * 48,
        (0xd2, 0x5a, 0x8f): 48 * 16,
        (0x2f, 0xd0, 0xa8): 48 * 16,
    }
    seen = {color: 0 for color in expected}
    same = 0
    lit = 0
    heading = 0
    total = page_w * page_h
    for row in range(y0, y0 + page_h):
        offset = (row * home_width + x0) * 3
        for _ in range(page_w):
            pixel = tuple(home_pixels[offset:offset + 3])
            offset += 3
            if pixel == background:
                same += 1
            else:
                lit += 1
                if pixel == (0x7e, 0xe7, 0x87):
                    heading += 1
                elif pixel in seen:
                    seen[pixel] += 1
    if same < total * 5 // 10 or lit < 500 or heading < 100:
        raise ValueError(f"{name}: the page area is not painted: same={same} lit={lit} "
                         f"heading={heading} of {total}; see {BUILD / f'{name}-home.ppm'}")
    # A decoded bitmap that never reached the framebuffer would leave these
    # counts at zero even though the serial log claims it decoded.
    image_px = 0
    for color, want in expected.items():
        got = seen[color]
        image_px += got
        if got < want * 9 // 10:
            raise ValueError(f"{name}: image colour {color} painted {got} of {want} pixels; "
                             f"see {BUILD / f'{name}-home.ppm'}")
    # Style page: the two pink paragraphs carry identical text, so the only
    # difference between their bands is `text-align`. The first is left aligned
    # at its padding, the second is centred, and the rule under them is 3 px of
    # the colour the document asked for.
    pink = (0xff, 0x5a, 0xc8)
    rule = (0x38, 0xbd, 0xf8)
    pink_px = 0
    rule_px = 0
    bands = []  # [first row, last row, leftmost pink pixel of the band]
    for row in range(y0, y0 + page_h):
        offset = (row * ppm_width + x0) * 3
        row_min = None
        row_count = 0
        for column in range(page_w):
            pixel = tuple(pixels[offset:offset + 3])
            offset += 3
            if pixel == pink:
                row_count += 1
                if row_min is None:
                    row_min = column
            elif pixel == rule:
                rule_px += 1
        pink_px += row_count
        if row_count:
            if bands and row - bands[-1][1] <= 1:
                bands[-1][1] = row
                bands[-1][2] = min(bands[-1][2], row_min)
            else:
                bands.append([row, row, row_min])
    if pink_px < 200 or rule_px < 600:
        raise ValueError(f"{name}: the style page did not paint its colours: "
                         f"pink={pink_px} rule={rule_px}; see {BUILD / f'{name}.ppm'}")
    if len(bands) != 2 or bands[1][2] < bands[0][2] + 20:
        raise ValueError(f"{name}: text-align:center did not shift the identical paragraph "
                         f"right: bands={bands}; see {BUILD / f'{name}.ppm'}")
    # Layout page: the heading colour, the header-cell colour and the body-cell
    # colour come from the `<style>` element, so counting them proves the
    # stylesheet, the `<pre>` listing and the table all reached the framebuffer.
    layout_width, layout_height, layout_pixels = read_ppm(
        (BUILD / f"{name}-layout.ppm").read_bytes())
    if (layout_width, layout_height) != (ppm_width, ppm_height):
        raise ValueError(f"{name}: the layout screendump disagrees: "
                         f"{layout_width}x{layout_height}")
    layout_heading = 0
    layout_header = 0
    layout_cell = 0
    layout_pre = 0
    for row in range(y0, y0 + page_h):
        offset = (row * layout_width + x0) * 3
        for _ in range(page_w):
            pixel = tuple(layout_pixels[offset:offset + 3])
            offset += 3
            if pixel == (0xf0, 0xa3, 0x5e):
                layout_heading += 1
            elif pixel == (0x38, 0xbd, 0xf8):
                layout_header += 1
            elif pixel == (0xe6, 0xed, 0xf3):
                layout_cell += 1
            elif pixel == (0xf7, 0xb2, 0x67):
                layout_pre += 1
    if layout_heading < 50 or layout_header < 20 or layout_cell < 40 or layout_pre < 20:
        raise ValueError(f"{name}: the stylesheet/pre/table page did not paint: "
                         f"heading={layout_heading} header={layout_header} "
                         f"cell={layout_cell} pre={layout_pre}; "
                         f"see {BUILD / f'{name}-layout.ppm'}")
    # Network page: the colour the response body declared has to be painted and
    # the rule under it has to span the column at the thickness the document
    # asked for, which proves the fetched bytes reached the renderer.
    net_text = 0
    net_line = 0
    net_heading = 0
    for row in range(y0, y0 + page_h):
        offset = (row * net_width + x0) * 3
        for _ in range(page_w):
            pixel = tuple(net_pixels[offset:offset + 3])
            offset += 3
            if pixel == (0x7c, 0x4d, 0xff):
                net_text += 1
            elif pixel == (0xa3, 0xe6, 0x35):
                net_line += 1
            elif pixel == (0x7e, 0xe7, 0x87):
                net_heading += 1
    if net_text < 150 or net_line < 1500 or net_heading < 80:
        raise ValueError(f"{name}: the fetched page did not paint: text={net_text} "
                         f"rule={net_line} heading={net_heading}; "
                         f"see {BUILD / f'{name}-net.ppm'}")
    # Error page: its heading proves the generated document replaced the page.
    error_heading = 0
    error_lit = 0
    for row in range(y0, y0 + page_h):
        offset = (row * error_width + x0) * 3
        for _ in range(page_w):
            pixel = tuple(error_pixels[offset:offset + 3])
            offset += 3
            if pixel == (0x7e, 0xe7, 0x87):
                error_heading += 1
            elif pixel != background:
                error_lit += 1
    if error_heading < 80 or error_lit < 200:
        raise ValueError(f"{name}: the error page was not painted: heading={error_heading} "
                         f"lit={error_lit}; see {BUILD / f'{name}.ppm'}")
    print(f"PASS {name} -> {log_path} pages={pages} nodes={nodes} lines={lines} "
          f"links={links} missing={missing} images={images} colours={colours} "
          f"rules={rules} page_lit={lit} heading_px={heading} image_px={image_px} "
          f"style_px={pink_px} rule_px={rule_px} layout_px={layout_heading + layout_header + layout_cell + layout_pre} "
          f"net_px={net_text} net_rule_px={net_line} "
          f"net_body={fetch[0][4]} refusal={failed.group(1)}", flush=True)


def login_test(firmware: Firmware, timeout: float) -> None:
    """Locks the desktop, proves lockout after three failures, then unlocks.

    Boot 1 types a wrong password three times and asserts the account is locked.
    Boot 2 locks again, types the right password, reads the one-time code the
    development build prints, answers it, and asserts the desktop accepts a
    command again; finally the idle timeout locks the screen on its own.
    """
    name = "boot-login"
    logs: dict[int, Path] = {}
    for boot in (1, 2):
        log_path = BUILD / f"{name}-{boot}.serial.log"
        qemu_log_path = BUILD / f"{name}-{boot}.qemu.log"
        log_path.unlink(missing_ok=True)
        logs[boot] = log_path
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait")
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        type_keys(monitor, "lock")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path, "VANTHEOR session: locked reason=command",
                                        process, deadline, name)
                        if boot == 1:
                            for attempt in (1, 2):
                                type_keys(monitor, "Wrong-Pass1")
                                monitor.sendall(b"sendkey ret\n")
                                wait_for_marker(log_path,
                                                f"VANTHEOR login: deny user=admin "
                                                f"failures={attempt} locked=1",
                                                process, deadline, name)
                            # The third wrong password is refused by the locked
                            # account, so the state machine reports the lockout.
                            type_keys(monitor, "Wrong-Pass1")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            "VANTHEOR login: lockout user=admin",
                                            process, deadline, name)
                        else:
                            type_keys(monitor, "Adm1n-Pass")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path, "VANTHEOR login: challenge user=admin",
                                            process, deadline, name)
                            actual = log_path.read_text(encoding="ascii", errors="replace")
                            challenge = re.search(
                                r"^VANTHEOR login: challenge user=admin step=\d+ code=(\d{6})$",
                                actual, re.MULTILINE)
                            if not challenge:
                                raise ValueError(f"{name}: the one-time code was not printed; "
                                                 f"see {log_path}")
                            code = challenge.group(1)
                            # A mistyped or expired code must not strand the screen
                            # on the code stage: the refusal prints the code for the
                            # step the retry is checked against, and that code has to
                            # unlock on its own.
                            type_keys(monitor, "000000")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path, "VANTHEOR login: code-retry user=admin",
                                            process, deadline, name)
                            retry = re.search(
                                r"^VANTHEOR login: code-retry user=admin step=\d+ code=(\d{6})$",
                                log_path.read_text(encoding="ascii", errors="replace"),
                                re.MULTILINE)
                            if not retry:
                                raise ValueError(f"{name}: the refusal did not reprint a code; "
                                                 f"see {log_path}")
                            code = retry.group(1)
                            type_keys(monitor, code)
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            "VANTHEOR session: login ok user=admin mfa=1",
                                            process, deadline, name)
                            # The desktop must accept a command again.
                            type_keys(monitor, "uptime")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="uptime"',
                                            process, deadline, name)
                            # A short idle limit proves the screen locks itself.
                            type_keys(monitor, "login timeout 2")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="login timeout 2"',
                                            process, deadline, name)
                            wait_for_marker(log_path, "VANTHEOR session: locked reason=idle",
                                            process, time.monotonic() + 30, name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, "
                                     f"{qemu_log_path}") from error
                finally:
                    stop(process)
    first = logs[1].read_text(encoding="ascii", errors="replace")
    second = logs[2].read_text(encoding="ascii", errors="replace")
    if not re.search(r"^VANTHEOR login: lockout user=admin failures=\d+ locked=1$", first,
                     re.MULTILINE):
        raise ValueError(f"{name}: three failures did not lock the account; see {logs[1]}")
    if "VANTHEOR session: login ok user=admin mfa=1" not in second:
        raise ValueError(f"{name}: the password and code did not unlock the desktop; "
                         f"see {logs[2]}")
    print(f"PASS {name} -> {logs[2]} lockout=3 mfa=1 code-retry=1 idle-lock=1", flush=True)


def persistence_test(firmware: Firmware, timeout: float) -> None:
    """Writes settings, a user file and a bookmark, then reboots and reads back.

    The data image survives the reboot. Boot 2 asserts the values the kernel
    reports at startup and the file contents the shell reads, which is the
    acceptance for writable persistence.
    """
    name = "boot-persistence"
    data_image = BUILD / "persistence.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    logs: dict[int, Path] = {}
    for boot in (1, 2):
        log_path = BUILD / f"{name}-{boot}.serial.log"
        qemu_log_path = BUILD / f"{name}-{boot}.qemu.log"
        log_path.unlink(missing_ok=True)
        logs[boot] = log_path
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        if boot == 1:
                            for command_text in ("theme", "accent", "save note persistent-value",
                                                 "bookmark add about:memory"):
                                type_keys(monitor, command_text)
                                monitor.sendall(b"sendkey ret\n")
                                wait_for_marker(log_path,
                                                f'VANTHEOR session: command="{command_text}"',
                                                process, deadline, name)
                            wait_for_marker(log_path,
                                            "VANTHEOR settings: saved theme=light accent=1 "
                                            "bytes=21 reason=accent status=ok",
                                            process, deadline, name)
                            wait_for_marker(log_path,
                                            'reply="SAVED /home/note BYTES=16 DISK=YES"',
                                            process, deadline, name)
                            wait_for_marker(log_path, "VANTHEOR bookmark: saved count=1",
                                            process, deadline, name)
                        else:
                            wait_for_marker(log_path,
                                            "VANTHEOR settings: loaded theme=light accent=1",
                                            process, deadline, name)
                            wait_for_marker(log_path, "VANTHEOR browser: bookmarks loaded=1",
                                            process, deadline, name)
                            type_keys(monitor, "bookmark list")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="bookmark list"',
                                            process, deadline, name)
                            type_keys(monitor, "cat note")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'reply="persistent-value"',
                                            process, deadline, name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, "
                                     f"{qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)

    first = logs[1].read_text(encoding="ascii", errors="replace")
    second = logs[2].read_text(encoding="ascii", errors="replace")
    saved = re.findall(r"^VANTHEOR settings: saved theme=light accent=1 bytes=21 .* status=ok$",
                       first, re.MULTILINE)
    if not saved:
        raise ValueError(f"{name}: the settings were not written; see {logs[1]}")
    loaded = re.search(r"^VANTHEOR settings: loaded theme=light accent=1 bytes=21 path=",
                       second, re.MULTILINE)
    if not loaded:
        raise ValueError(f"{name}: the settings did not survive the reboot; see {logs[2]}")
    if not re.search(r'^VANTHEOR session: command="cat note" reply="persistent-value" '
                     r'.* theme=LIGHT', second, re.MULTILINE):
        raise ValueError(f"{name}: the user file or the light theme was not restored; "
                         f"see {logs[2]}")
    listed = re.search(r"^VANTHEOR bookmark: index=1 url=about:memory$", second,
                       re.MULTILINE)
    if not listed:
        raise ValueError(f"{name}: the bookmark did not survive the reboot; see {logs[2]}")
    print(f"PASS {name} -> {logs[2]} settings=theme:light,accent:1 file=/home/note "
          f"bookmark=about:memory", flush=True)


def nvme_test(firmware: Firmware, timeout: float) -> None:
    """Writes a file to an NVMe namespace, reboots, and reads it back.

    The data disk is a namespace of a real NVMe controller instead of a SATA
    port, so the volume can only mount if bring-up (controller reset, admin
    queue, IDENTIFY, SET FEATURES, CREATE I/O QUEUE) and the read/write/flush
    commands all work. Boot 2 proves the value reached the medium.
    """
    name = "boot-nvme"
    data_image = BUILD / "nvme.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    logs: dict[int, Path] = {}
    for boot in (1, 2):
        log_path = BUILD / f"{name}-{boot}.serial.log"
        qemu_log_path = BUILD / f"{name}-{boot}.qemu.log"
        log_path.unlink(missing_ok=True)
        logs[boot] = log_path
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image, nvme=True)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        if boot == 1:
                            type_keys(monitor, "save nvme nvme-value")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'reply="SAVED /home/nvme BYTES=10 DISK=YES"',
                                            process, deadline, name)
                        else:
                            type_keys(monitor, "cat nvme")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path, 'reply="nvme-value"',
                                            process, deadline, name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, "
                                     f"{qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)

    first = logs[1].read_text(encoding="ascii", errors="replace")
    second = logs[2].read_text(encoding="ascii", errors="replace")
    for expected in (
        "VANTHEOR drivers: manifest declared=12 signed=11 rejected=1 hybrid=ok",
        "VANTHEOR hw: nvme bar=",
        "VANTHEOR hw: nvme namespace id=1 sectors=16384 lba=512 status=ok",
        "VANTHEOR hw: nvme queues admin=16 io=16 iopairs=",
        "VANTHEOR hw: nvme io nsid=1 lba=0 bytes=512",
        "VANTHEOR hw: nvme irq mode=polled",
        "VANTHEOR persist: formatted seq=2 sectors=16384 source=nvme",
        "VANTHEOR persist: state boots=1 slot=A pending=B result=staged saved=yes source=nvme",
    ):
        if expected not in first:
            raise ValueError(f"{name}: boot 1 did not report {expected!r}; see {logs[1]}")
    if not re.search(
        r"^VANTHEOR drivers: match device=pci:\S+ driver=nvme version=1 priority=95 "
        r"state=active cycles=\d+ caps=mmio,dma bus_master=1$", first, re.MULTILINE):
        raise ValueError(f"{name}: the nvme driver was not activated on its device; "
                         f"see {logs[1]}")
    if "VANTHEOR persist: formatted" in second:
        raise ValueError(f"{name}: the NVMe namespace was reformatted on the second boot; "
                         f"see {logs[2]}")
    if "VANTHEOR persist: state boots=2" not in second or "source=nvme" not in second:
        raise ValueError(f"{name}: the second boot did not mount through NVMe; see {logs[2]}")
    print(f"PASS {name} -> {logs[2]} namespace=1 sectors=16384 lba=512 source=nvme", flush=True)


def browser_input_test(firmware: Firmware, timeout: float) -> None:
    """Types an address and a form value with real keys, then reboots.

    Boot 1 focuses the search field through the same hit test a pointer uses,
    types a query, submits it with Enter, saves a bookmark and then types a new
    address into the address bar with Ctrl+L. Boot 2 proves the bookmark list
    was reloaded from the data volume instead of living in memory only.
    """
    name = "boot-browser-input"
    data_image = BUILD / "browser-bookmarks.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    logs: dict[int, Path] = {}
    for boot in (1, 2):
        log_path = BUILD / f"{name}-{boot}.serial.log"
        qemu_log_path = BUILD / f"{name}-{boot}.qemu.log"
        log_path.unlink(missing_ok=True)
        logs[boot] = log_path
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        if boot == 1:
                            type_keys(monitor, "browse about:search")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="browse about:search"',
                                            process, deadline, name)
                            wait_for_marker(log_path, "VANTHEOR browser: input index=0", process,
                                            deadline, name)
                            actual = log_path.read_text(encoding="ascii", errors="replace")
                            field = re.search(r"^VANTHEOR browser: input index=0 "
                                              r"rect=(\d+),(\d+),(\d+),(\d+) name=q "
                                              r"action=about:search$", actual, re.MULTILINE)
                            if not field:
                                raise ValueError(f"{name}: the search field was not reported; "
                                                 f"see {log_path}")
                            x, y, width, height = (int(value) for value in field.groups())
                            # The command path runs in the shell, so the keyboard
                            # has to come back to it before the click command.
                            focus_shell(monitor, log_path, process, deadline, name)
                            type_keys(monitor, f"browse click {x + width // 2} "
                                               f"{y + height // 2}")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="browse click',
                                            process, deadline, name)
                            wait_for_marker(log_path,
                                            "VANTHEOR browser: focus field=input index=0",
                                            process, deadline, name)
                            # Real keys, no command: the focused field takes them.
                            type_keys(monitor, "vantheor")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            "VANTHEOR browser: submit kind=input "
                                            "url=about:search?q=vantheor",
                                            process, deadline, name)
                            wait_for_marker(log_path,
                                            "VANTHEOR browser: open page=about:search?q=vantheor",
                                            process, deadline, name)
                            focus_shell(monitor, log_path, process, deadline, name)
                            type_keys(monitor, "bookmark add about:security")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="bookmark add about:security"',
                                            process, deadline, name)
                            wait_for_marker(log_path, "VANTHEOR bookmark: saved count=1",
                                            process, deadline, name)
                            # The address-bar path: `browse` focuses the window,
                            # Ctrl+L clears the bar, the host types an address and
                            # Enter navigates.
                            type_keys(monitor, "browse about:home")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="browse about:home"',
                                            process, deadline, name)
                            monitor.sendall(b"sendkey ctrl-l\n")
                            wait_for_marker(log_path, "VANTHEOR browser: focus field=address",
                                            process, deadline, name)
                            type_keys(monitor, "about:security")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            "VANTHEOR browser: submit kind=address "
                                            "url=about:security", process, deadline, name)
                        else:
                            wait_for_marker(log_path,
                                            "VANTHEOR browser: bookmarks loaded=1 bytes=",
                                            process, deadline, name)
                            type_keys(monitor, "bookmark list")
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            'VANTHEOR session: command="bookmark list"',
                                            process, deadline, name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, "
                                     f"{qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)

    first = logs[1].read_text(encoding="ascii", errors="replace")
    second = logs[2].read_text(encoding="ascii", errors="replace")
    if not re.search(r"^VANTHEOR browser: open page=about:security ", first, re.MULTILINE):
        raise ValueError(f"{name}: the address bar did not navigate; see {logs[1]}")
    loaded = re.search(r"^VANTHEOR browser: bookmarks loaded=(\d+) bytes=(\d+)$",
                       second, re.MULTILINE)
    if not loaded or int(loaded[1]) != 1 or int(loaded[2]) <= 0:
        raise ValueError(f"{name}: the bookmark list was not reloaded after the reboot; "
                         f"see {logs[2]}")
    listed = re.search(r"^VANTHEOR bookmark: index=1 url=about:security$", second,
                       re.MULTILINE)
    if not listed:
        raise ValueError(f"{name}: the reloaded bookmark is not about:security; "
                         f"see {logs[2]}")
    reply = re.search(r'^VANTHEOR session: command="bookmark list" reply="BOOKMARKS (\d+)"',
                      second, re.MULTILINE)
    if not reply or int(reply[1]) != 1:
        raise ValueError(f"{name}: the shell did not list one bookmark; see {logs[2]}")
    saved = re.search(r"^VANTHEOR bookmark: saved count=1 url=about:security$", first,
                      re.MULTILINE)
    if not saved:
        raise ValueError(f"{name}: the bookmark was not written; see {logs[1]}")
    print(f"PASS {name} -> {logs[1]} field=input query=vantheor address=about:security "
          f"bookmarks=1 bytes={loaded[2]}", flush=True)


def drivers_test(firmware: Firmware, timeout: float) -> None:
    """Boots a full device load and checks every registry decision."""
    name = "boot-drivers"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        # One boot with every driver the kernel ships: an AHCI controller, an
        # e1000 NIC, an xHCI controller with a real USB keyboard, a virtio-gpu
        # card, and an AC'97 codec. The ICH9 SMBus function has no driver, which
        # is what exercises the denial and rollback paths.
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               network=True, gpu=True, audio=True, usb=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)

    check_serial(log_path, (
        "VANTHEOR hw: pci devices=",
        "VANTHEOR drivers: signature driver=nvme-unsigned version=1 verify=rejected "
        "reason=not-in-signed-manifest",
        "VANTHEOR drivers: manifest declared=12 signed=11 rejected=1 hybrid=ok",
        "VANTHEOR drivers: conflict winner=ahci priority=90 loser=pci-ata-legacy "
        "priority=40 device=pci:00:1f.2",
        "VANTHEOR drivers: capability driver=smbus version=2 field=mmio-bar result=denied "
        "device=pci:00:1f.3",
        "VANTHEOR drivers: rollback driver=smbus from=2 to=1 reason=capability "
        "device=pci:00:1f.3",
        "VANTHEOR drivers: match device=pci:00:01.0 driver=xhci version=1 priority=80 "
        "state=active cycles=",
        "VANTHEOR drivers: match device=pci:00:02.0 driver=e1000 version=1 priority=80 "
        "state=active cycles=",
        "VANTHEOR drivers: match device=pci:00:03.0 driver=virtio-gpu version=1 priority=80 "
        "state=active cycles=",
        "VANTHEOR drivers: match device=pci:00:04.0 driver=ac97 version=1 priority=85 "
        "state=active cycles=",
        "VANTHEOR drivers: match device=pci:00:1f.2 driver=ahci version=1 priority=90 "
        "state=active cycles=",
        "VANTHEOR drivers: fail device=pci:00:1f.3 driver=smbus version=1 state=failed "
        "reason=smbus: controller programming unsupported",
        "VANTHEOR drivers: match device=usb:1 driver=usb-hid version=1 priority=70 "
        "state=active cycles=",
        "VANTHEOR drivers: summary registered=11 signed=11 rejected=1 devices=10 matched=7 "
        "active=6 failed=1 denied=1 conflicts=1 rollbacks=1",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    summary = re.search(
        r"^VANTHEOR drivers: summary registered=(\d+) signed=(\d+) rejected=(\d+) "
        r"devices=(\d+) matched=(\d+) active=(\d+) failed=(\d+) denied=(\d+) "
        r"conflicts=(\d+) rollbacks=(\d+)$", actual, re.MULTILINE)
    if not summary:
        raise ValueError(f"{name}: the driver summary line is malformed; see {log_path}")
    registered, signed, rejected, devices, matched, active, failed, denied, conflicts, rollbacks = (
        int(value) for value in summary.groups())
    if registered + rejected != 12 or signed != registered:
        raise ValueError(f"{name}: the registry did not account for every declared driver: "
                         f"{summary.group(0)}; see {log_path}")
    if active + failed != matched:
        raise ValueError(f"{name}: not every bound device has an outcome: "
                         f"{summary.group(0)}; see {log_path}")
    if rejected != 1 or denied != 1 or conflicts != 1 or rollbacks != 1:
        raise ValueError(f"{name}: the rejection, denial, conflict and rollback paths did not "
                         f"all run: {summary.group(0)}; see {log_path}")
    if devices <= matched:
        raise ValueError(f"{name}: every discovered device was claimed, so the framework never "
                         f"left one unbound: {summary.group(0)}; see {log_path}")
    matches = re.findall(
        r"^VANTHEOR drivers: match device=(\S+) driver=(\S+) version=(\d+) priority=(\d+) "
        r"state=(\w+) cycles=(\d+) caps=(\S+?)(?: bus_master=(\d))?$", actual, re.MULTILINE)
    drivers = {entry[1] for entry in matches if entry[4] == "active"}
    for expected in ("ahci", "e1000", "xhci", "virtio-gpu", "ac97", "usb-hid"):
        if expected not in drivers:
            raise ValueError(f"{name}: {expected} is not active; drivers={sorted(drivers)}; "
                             f"see {log_path}")
    print(f"PASS {name} -> {log_path} registered={registered} active={active} "
          f"failed={failed} conflicts={conflicts} rollbacks={rollbacks}", flush=True)


def audio_test(firmware: Firmware, timeout: float) -> None:
    """Boots with an AC'97 codec and inspects the WAV the guest played."""
    name = "boot-audio"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    wave_path = BUILD / f"{name}.wav"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait", audio=True)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                # The codec is driven during hardware init, but the power button
                # only becomes an ACPI event once the session is up.
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    # A clean ACPI power off lets the host audio backend flush
                    # everything the codec played into the WAV file.
                    monitor.sendall(b"system_powerdown\n")
                    time.sleep(0.2)
                    code = process.wait(timeout=timeout)
                if code != 0:
                    raise ValueError(f"QEMU did not power off cleanly, status {code}")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        recorded = directory / "audio.wav"
        if not recorded.is_file():
            raise ValueError(f"{name}: the host captured no audio; see {qemu_log_path}")
        shutil.copyfile(recorded, wave_path)

    check_serial(log_path, (
        "VANTHEOR hw: pci devices=",
        "VANTHEOR audio: playback rate=",
        "VANTHEOR audio: ac97 mixer=0x",
        "VANTHEOR audio: stream bdl=0x",
        "VANTHEOR audio: capture bdl=0x",
        "VANTHEOR audio: driver ready played=19200",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    pci = re.search(r"^VANTHEOR hw: pci devices=(\d+) storage=(\d+) usb=(\d+) network=(\d+) "
                    r"audio=(\d+) display=(\d+)$", actual, re.MULTILINE)
    if not pci or int(pci[5]) != 1:
        raise ValueError(f"{name}: PCI enumeration did not report the AC'97 codec; see {log_path}")
    codec = re.search(
        r"^VANTHEOR audio: ac97 mixer=(0x[0-9a-f]+) bus=(0x[0-9a-f]+) "
        r"vendor=(0x[0-9a-f]{4}):(0x[0-9a-f]{4}) rate=(\d+)$", actual, re.MULTILINE)
    if not codec:
        raise ValueError(f"{name}: the AC'97 identity line is malformed; see {log_path}")
    if int(codec[1], 16) == 0 or int(codec[2], 16) == 0:
        raise ValueError(f"{name}: the codec did not expose a mixer/bus-master BAR pair; see {log_path}")
    if int(codec[4], 16) in (0x0000, 0xffff):
        raise ValueError(f"{name}: the codec vendor id is invalid; see {log_path}")
    if int(codec[5]) != 48000:
        raise ValueError(f"{name}: the DAC rate was not programmed; see {log_path}")
    stream = re.search(
        r"^VANTHEOR audio: stream bdl=(0x[0-9a-f]+) bytes=(\d+) civ=(\d+) picb=(\d+) "
        r"status=(0x[0-9a-f]+)$", actual, re.MULTILINE)
    if not stream:
        raise ValueError(f"{name}: the PCM-out stream line is missing; see {log_path}")
    # The last valid descriptor was fetched (civ 1) with nothing left in it, and
    # the controller halted after the buffer completed with its IOC flag set.
    if int(stream[2]) != 19200 or int(stream[3]) != 1 or int(stream[4]) != 0:
        raise ValueError(f"{name}: the descriptor list was not consumed; see {log_path}")
    status = int(stream[5], 16)
    if status & 0x01 == 0 or status & 0x08 == 0:
        raise ValueError(f"{name}: the buffer did not complete with an interrupt; see {log_path}")

    # The same frames played twice: the codec rate register must be honoured, so
    # the 16 kHz run has to take clearly longer than the 48 kHz one.
    playbacks = re.findall(
        r"^VANTHEOR audio: playback rate=(\d+) readback=(\d+) frames=(\d+) cycles=(\d+) "
        r"civ=(\d+) picb=(\d+) status=(0x[0-9a-f]+)$", actual, re.MULTILINE)
    if len(playbacks) != 2:
        raise ValueError(f"{name}: expected two playback runs, found {len(playbacks)}; see {log_path}")
    runs = {int(entry[0]): entry for entry in playbacks}
    for rate_value in (48000, 16000):
        entry = runs.get(rate_value)
        if entry is None or int(entry[1]) != rate_value:
            raise ValueError(f"{name}: the codec did not accept the {rate_value} Hz rate; see {log_path}")
        if int(entry[4]) != 1 or int(entry[5]) != 0:
            raise ValueError(f"{name}: the {rate_value} Hz run did not finish its list; see {log_path}")
    fast_cycles = int(runs[48000][3])
    slow_cycles = int(runs[16000][3])
    if fast_cycles == 0 or slow_cycles < fast_cycles * 2:
        raise ValueError(f"{name}: the 16 kHz run was not slower "
                         f"({slow_cycles} vs {fast_cycles} cycles); see {log_path}")

    capture = re.search(
        r"^VANTHEOR audio: capture bdl=(0x[0-9a-f]+) bytes=(\d+) civ=(\d+) picb=(\d+) "
        r"status=(0x[0-9a-f]+) peak=(\d+) nonzero=(\d+) completed=(\d)$",
        actual, re.MULTILINE)
    if not capture:
        raise ValueError(f"{name}: the PCM-in capture line is missing; see {log_path}")
    if int(capture[2]) != 19200:
        raise ValueError(f"{name}: the capture list is the wrong size; see {log_path}")
    if capture[8] == "1":
        # A host capture source existed: the list must have been consumed whole.
        if int(capture[3]) != 1 or int(capture[4]) != 0 or int(capture[5], 16) & 0x04 == 0:
            raise ValueError(f"{name}: the capture engine did not complete; see {log_path}")
    elif "VANTHEOR audio: capture host_input=none" not in actual:
        raise ValueError(f"{name}: the capture stalled without naming a host limit; see {log_path}")

    data = wave_path.read_bytes()
    if len(data) <= 44 or data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError(f"{name}: the host WAV file is empty or not a RIFF wave; see {wave_path}")
    channels = int.from_bytes(data[22:24], "little")
    rate = int.from_bytes(data[24:28], "little")
    bits = int.from_bytes(data[34:36], "little")
    if channels != 2 or bits != 16:
        raise ValueError(f"{name}: the captured audio is not stereo 16-bit; see {wave_path}")
    # QEMU's wav backend leaves the RIFF and data sizes zeroed, so the payload is
    # everything the backend appended after the 44-byte header.
    payload = data[44:]
    samples = [int.from_bytes(payload[index:index + 2], "little", signed=True)
               for index in range(0, len(payload) - 1, 2)]
    peak = max((abs(sample) for sample in samples), default=0)
    if peak < 1000:
        raise ValueError(f"{name}: the captured audio is silent; see {wave_path}")
    transitions = sum(1 for left, right in zip(samples, samples[1:])
                      if (left < 0) != (right < 0))
    if transitions < 8:
        raise ValueError(f"{name}: the captured audio is not a tone; see {wave_path}")
    print(f"PASS {name} -> {log_path} wav={wave_path} rate={rate} peak={peak} "
          f"samples={len(samples)} transitions={transitions} cycles={fast_cycles}/{slow_cycles} "
          f"capture_completed={capture[8]} capture_peak={int(capture[6])}", flush=True)


def volume_entry(image: Path, volume_path: str) -> tuple[int, bytes]:
    """Returns the slot index and payload of one file in a VANTHEOR FS image."""
    data = image.read_bytes()
    block_bytes = FS_BLOCK_SECTORS * FS_SECTOR
    chosen = None
    for slot in (0, 1):
        start = slot * block_bytes
        block = data[start:start + block_bytes]
        if block[:8] != b"VTHRFS01":
            continue
        seq = int.from_bytes(block[12:20], "little")
        for index in range(FS_MAX_FILES):
            offset = 32 + index * FS_ENTRY_BYTES
            if block[offset + FS_FLAGS] & 1 == 0:
                continue
            length = block[offset + FS_PATH_BYTES]
            if block[offset:offset + length] != volume_path.encode():
                continue
            if chosen is None or seq > chosen[0]:
                chosen = (seq, slot, index)
    if chosen is None:
        raise ValueError(f"volume image has no entry for {volume_path}")
    _, slot, index = chosen
    start = slot * block_bytes
    entry = start + 32 + index * FS_ENTRY_BYTES
    length = int.from_bytes(data[entry + FS_LEN:entry + FS_LEN + 4], "little")
    payload = (FS_DATA_START + index * FS_FILE_SECTORS) * FS_SECTOR
    return index, data[payload:payload + length]


def volume_file_bytes(image: Path, volume_path: str) -> bytes:
    """Reads one file out of a VANTHEOR FS image without mounting it."""
    return volume_entry(image, volume_path)[1]


def install_test(firmware: Firmware, timeout: float) -> None:
    """Installs the signed payload onto a disk and verifies the recorded stamp."""
    name = "boot-install"
    data_image = BUILD / "install-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))

    def boot(label: str, commands: tuple[str, ...]) -> str:
        log_path = BUILD / f"{label}.serial.log"
        qemu_log_path = BUILD / f"{label}.qemu.log"
        log_path.unlink(missing_ok=True)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 2
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, label)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        for line_command in commands:
                            type_keys(monitor, line_command)
                            monitor.sendall(b"sendkey ret\n")
                            wait_for_marker(log_path,
                                            f'VANTHEOR session: command="{line_command}"',
                                            process, deadline, label)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{label}: {error}; logs: {log_path}, {qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)
        return log_path.read_text(encoding="ascii", errors="replace")

    first = boot("boot-install-1", ("install", "install repair"))
    runs = re.findall(r"^VANTHEOR install: files=(\d+) installed=(\d+) verified=(\d+) "
                      r"bytes=(\d+) digest=([0-9a-f]{64})$", first, re.MULTILINE)
    if len(runs) != 2:
        raise ValueError(f"{name}: expected two installation runs; see {BUILD / 'boot-install-1.serial.log'}")
    if int(runs[0][0]) != 12 or int(runs[0][2]) != 12:
        raise ValueError(f"{name}: the installation did not cover twelve files: {runs[0]}")
    if int(runs[0][1]) != 0:
        raise ValueError(f"{name}: a complete disk was reinstalled: {runs[0]}")
    if int(runs[1][1]) != 12:
        raise ValueError(f"{name}: the repair did not rewrite the payload: {runs[1]}")
    if runs[0][4] != runs[1][4]:
        raise ValueError(f"{name}: the manifest digest changed across runs: {runs[0]} vs {runs[1]}")
    digest = runs[0][4]
    stamps = re.findall(r'^VANTHEOR install: stamp path="/boot/installed" bytes=(\d+) '
                        r'digest=([0-9a-f]{64}) match=yes$', first, re.MULTILINE)
    if len(stamps) != 2 or any(stamp[1] != digest for stamp in stamps):
        raise ValueError(f"{name}: the install stamp did not record the manifest digest: {stamps}")

    stamp = volume_file_bytes(data_image, "/boot/installed")
    if not stamp.startswith(b"vantheor-install-1 files=12 bytes="):
        raise ValueError(f"{name}: the stamp on disk is malformed: {stamp!r}")
    if digest.encode() not in stamp:
        raise ValueError(f"{name}: the stamp on disk does not hold the reported digest: {stamp!r}")

    second = boot("boot-install-2", ("install",))
    verified = re.search(r"^VANTHEOR install: verified digest=([0-9a-f]{64}) files=(\d+) match=yes$",
                         second, re.MULTILINE)
    if not verified or verified[1] != digest or int(verified[2]) != 12:
        raise ValueError(f"{name}: the second boot did not validate the stamp; see {BUILD / 'boot-install-2.serial.log'}")
    # The stamp is a writable record, so it only counts because a hybrid
    # signature covers it; the second boot must verify both halves.
    stamp_signature = re.search(
        r"^VANTHEOR install: stamp signature hybrid ed25519\+lms-sha256-m32-h5 verify=ok$",
        second, re.MULTILINE)
    if not stamp_signature:
        raise ValueError(f"{name}: the install stamp signature was not verified; see {BUILD / 'boot-install-2.serial.log'}")
    signature_bytes = volume_file_bytes(data_image, "/boot/installed.sig")
    if len(signature_bytes) != 64 + 1292:
        raise ValueError(f"{name}: /boot/installed.sig is {len(signature_bytes)} bytes, expected 1356")
    if "VANTHEOR persist: formatted" in second:
        raise ValueError(f"{name}: the installed disk was reformatted on the second boot")
    volume = re.search(r"^VANTHEOR volume: mounted=(\d+) loaded=(\d+) seeded=(\d+) ", second,
                       re.MULTILINE)
    if not volume or int(volume[1]) != 1 or int(volume[3]) != 0:
        raise ValueError(f"{name}: the installed disk was not mounted intact: {volume and volume.groups()}")
    if int(volume[2]) < 4:
        # The four text samples fit the ramfs mirror; the five programs stay on
        # the volume because they are larger than a ramfs file.
        raise ValueError(f"{name}: the installed payload was not loaded back: {volume.groups()}")
    print(f"PASS {name} -> {BUILD / 'boot-install-2.serial.log'} digest={digest}", flush=True)


def install_medium_test(firmware: Firmware, timeout: float) -> None:
    """Boots the standalone install medium and checks it installs by itself."""
    name = "boot-install-medium"
    medium = BUILD / "vantheor-install.img"
    write_image(medium, (BUILD / "BOOTX64.EFI").read_bytes(),
                (BUILD / "KERNEL.ELF").read_bytes(), installer=True)
    data_image = BUILD / "install-medium-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, medium, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 2
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        shutil.copyfile(directory / "data.img", data_image)

    check_serial(log_path, (
        "VANTHEOR loader: medium=installer marker=yes",
        "VANTHEOR install: medium=installer auto=yes",
        "VANTHEOR install: files=12 installed=",
        "VANTHEOR install: stamp path=\"/boot/installed\"",
        "VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok",
    ))
    actual = log_path.read_text(encoding="ascii", errors="replace")
    run = re.search(r"^VANTHEOR install: files=(\d+) installed=(\d+) verified=(\d+) "
                    r"bytes=(\d+) digest=([0-9a-f]{64})$", actual, re.MULTILINE)
    if not run or int(run[1]) != 12 or int(run[3]) != 12:
        raise ValueError(f"{name}: the medium did not install twelve payloads; see {log_path}")
    stamp = volume_file_bytes(data_image, "/boot/installed")
    if run[5].encode() not in stamp:
        raise ValueError(f"{name}: the installed disk has no matching stamp: {stamp!r}")
    # The ordinary boot image must not install behind the user's back.
    release_log = (BUILD / "boot-release.serial.log").read_text(encoding="ascii", errors="replace")
    if "VANTHEOR install: medium=installer" in release_log:
        raise ValueError("the release image wrongly reports an installer medium")
    print(f"PASS {name} -> {log_path} medium={medium.name} files={int(run[1])} "
          f"installed={int(run[2])} verified={int(run[3])} digest={run[5][:16]}", flush=True)


def daily_test(firmware: Firmware, timeout: float) -> None:
    """Exercises the daily-use paths: copy, delete, pipes, redirection, clock.

    One boot with a fresh data volume types the commands a user would: a file
    copy and delete through the VFS, a redirect that first replaces then appends,
    two pipelines, and the clock/battery queries. The file-manager copy/delete
    and the panel clock come from the boot self-check, so this asserts both the
    interactively typed path and the drawn panel.
    """
    name = "boot-daily"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    data_image = BUILD / "daily.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    script = (
        ("save daily base-value", 'reply="SAVED /home/daily BYTES=10 DISK=YES"'),
        ("cp daily daily-copy",
         'reply="COPIED /home/daily /home/daily-copy BYTES=10 DISK=YES"'),
        ("cat daily-copy", 'reply="base-value"'),
        ("rm daily-copy", 'reply="REMOVED /home/daily-copy DISK=YES"'),
        ("cat daily-copy", 'reply="vfs: no such file"'),
        ("echo alpha > /home/notes",
         'reply="REDIRECT /home/notes BYTES=6 DISK=YES"'),
        ("echo beta >> /home/notes",
         'reply="REDIRECT /home/notes BYTES=11 DISK=YES"'),
        ("cat /home/notes | grep beta", 'reply="beta"'),
        ("cat /home/notes | wc", 'reply="LINES=2 WORDS=2 BYTES=11"'),
        ("battery", 'reply="BATTERY ABSENT SOURCE=ac PERCENT=UNKNOWN"'),
    )
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 3
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    for typed, reply in script:
                        type_keys(monitor, typed)
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path, f'VANTHEOR session: command="{typed}" {reply}',
                                        process, deadline, name)
                    # The clock line proves the panel string, so only the
                    # command's shape is matched here.
                    type_keys(monitor, "clock")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, 'VANTHEOR session: command="clock" reply="CLOCK UTC=',
                                    process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, "
                                 f"{qemu_log_path}") from error
            finally:
                stop(process)
    log = log_path.read_text(encoding="ascii", errors="replace")
    checks = (
        (r"^VANTHEOR power: battery present=0 source=ac percent=unknown$",
         "the battery probe did not report the absent pack"),
        (r"^VANTHEOR desktop: panel clock=\d\d:\d\d source=AC battery=0 percent=unknown$",
         "the panel did not paint the wall clock and power source"),
        (r"^VANTHEOR apps: files copy_bytes=7 delete=1 readback=1$",
         "the file manager did not copy/delete its probe file"),
        (r"^VANTHEOR files: copy from=/home/daily to=/home/daily-copy bytes=10$",
         "the shell copy did not report its bytes"),
        (r"^VANTHEOR files: delete path=/home/daily-copy disk=\d$",
         "the shell delete did not run"),
        (r"^VANTHEOR shell: pipeline stages=1 bytes=6 redirect=/home/notes append=0 status=ok$",
         "the first redirect did not run"),
        (r"^VANTHEOR shell: pipeline stages=1 bytes=11 redirect=/home/notes append=1 status=ok$",
         "the append redirect did not run"),
        (r"^VANTHEOR shell: pipeline stages=2 bytes=\d+ redirect=- append=0 status=ok$",
         "a two-stage pipeline did not run"),
    )
    for pattern, problem in checks:
        if not re.search(pattern, log, re.MULTILINE):
            raise ValueError(f"{name}: {problem}; see {log_path}")
    print(f"PASS {name} -> {log_path} copy=1 delete=1 redirect=2 pipe=2 clock=1 battery=1",
          flush=True)


def network_update_test(firmware: Firmware, timeout: float) -> None:
    """Downloads signed and forged update bundles over a real HTTP connection."""
    from cryptography.hazmat.primitives.asymmetric import ed25519

    name = "boot-ota-network"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    production = production_key_directory()
    seed_path = (production / "release_ed25519.seed" if production is not None
                 else ROOT / "tools" / "keys" / "dev_ed25519.seed")
    seed_line = next(line.strip() for line in seed_path.read_text(encoding="ascii").splitlines()
                     if line.strip() and not line.startswith("#"))
    seed = bytes.fromhex(seed_line)

    def build_bundle(generation: int, entries: list[tuple[str, bytes]]) -> bytes:
        payload = b"VANTHEOR-OTA1\n" + generation.to_bytes(4, "little") + len(entries).to_bytes(4, "little")
        for path, content in entries:
            encoded = path.encode("ascii")
            payload += bytes([len(encoded)]) + encoded + len(content).to_bytes(4, "little") + content
        signature = ed25519.Ed25519PrivateKey.from_private_bytes(seed).sign(payload)
        return payload + signature

    entries = (("/home/ota/version.txt", b"VANTHEOR OTA generation 2\n"),
               ("/home/ota/note.txt", b"applied from a signed bundle\n"),
               ("/home/ota/network.txt", b"delivered over http"))
    good = build_bundle(2, list(entries))
    forged = good[:-1] + bytes([good[-1] ^ 0x01])
    total_bytes = sum(len(content) for _, content in entries)
    routes = {"/update.bin": good, "/forged.bin": forged}
    requests: list[bytes] = []
    web = socket.socket()
    web.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    web.bind(("127.0.0.1", 0))
    web.listen(4)
    web.settimeout(0.5)
    web_port = web.getsockname()[1]
    stop_server = threading.Event()

    def serve() -> None:
        while not stop_server.is_set():
            try:
                connection, _ = web.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with connection:
                connection.settimeout(20)
                received = b""
                while b"\r\n\r\n" not in received and len(received) < 2048:
                    chunk = connection.recv(512)
                    if not chunk:
                        break
                    received += chunk
                requests.append(received)
                parts = received.split(b" ", 2)
                path = parts[1].decode("ascii", "replace") if len(parts) > 1 else ""
                body = routes.get(path, b"")
                head = (b"HTTP/1.0 200 OK\r\nContent-Type: application/octet-stream\r\n"
                        b"Content-Length: " + str(len(body)).encode("ascii")
                        + b"\r\nConnection: close\r\n\r\n")
                connection.sendall(head + body)

    threading.Thread(target=serve, daemon=True).start()
    data_image = BUILD / "ota-network-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    try:
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image, network=True)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        forged_url = f"http://10.0.2.2:{web_port}/forged.bin"
                        type_keys(monitor, f"update {forged_url}")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path, "status=rejected reason=bad-signature",
                                        process, deadline, name)
                        good_url = f"http://10.0.2.2:{web_port}/update.bin"
                        type_keys(monitor, f"update {good_url}")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path,
                                        f"status=ok generation=2 files=3 bytes={total_bytes}",
                                        process, deadline, name)
                        wait_for_marker(log_path,
                                        f'UPDATE OK GENERATION=2 FILES=3 BYTES={total_bytes}',
                                        process, deadline, name)
                        type_keys(monitor, "cat /home/ota/network.txt")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(log_path, 'reply="delivered over http"', process, deadline, name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)
            # Second boot: the A/B journal sees the network-written generation 2
            # payload, verifies it and confirms the generation on disk.
            confirm_name = "boot-ota-network-confirm"
            confirm_log = BUILD / f"{confirm_name}.serial.log"
            confirm_qemu = BUILD / f"{confirm_name}.qemu.log"
            confirm_log.unlink(missing_ok=True)
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                confirm_port = probe.getsockname()[1]
            confirm_command = qemu_command(
                firmware, directory, IMAGE, f"file:../{confirm_log.name}",
                monitor=f"tcp:127.0.0.1:{confirm_port},server,nowait",
                data_image=data_image, network=True)
            with confirm_qemu.open("wb") as qemu_log, subprocess.Popen(
                confirm_command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(confirm_log, "VANTHEOR session: ready", process, deadline,
                                    confirm_name)
                    wait_for_marker(confirm_log, "VANTHEOR ota: confirmed generation=2 floor=2",
                                    process, deadline, confirm_name)
                    with socket.create_connection(("127.0.0.1", confirm_port), timeout=5) as monitor:
                        monitor.settimeout(10)
                        type_keys(monitor, "cat /home/ota/network.txt")
                        monitor.sendall(b"sendkey ret\n")
                        wait_for_marker(confirm_log, 'reply="delivered over http"', process,
                                        deadline, confirm_name)
                        monitor.sendall(b"quit\n")
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{confirm_name}: {error}; logs: {confirm_log}, {confirm_qemu}") from error
                finally:
                    stop(process)
    finally:
        stop_server.set()
        web.close()
    actual = log_path.read_text(encoding="ascii", errors="replace")
    if not re.search(r"^VANTHEOR ota: network url=http://10\.0\.2\.2:\d+/update\.bin status=ok "
                     r"generation=2 files=3 bytes=\d+ signature=release-ed25519 verified=1 floor=1$",
                     actual, re.MULTILINE):
        raise ValueError(f"{name}: network update did not verify; see {log_path}")
    if len([request for request in requests if b"GET /update.bin" in request]) != 1:
        raise ValueError(f"{name}: host did not receive the signed bundle GET; saw {requests!r}")
    if len([request for request in requests if b"GET /forged.bin" in request]) != 1:
        raise ValueError(f"{name}: host did not receive the forged bundle GET; saw {requests!r}")
    print(f"PASS {name} -> {log_path} forged=rejected signed=verified files=3 bytes={total_bytes}",
          flush=True)


def hardware_probe_test(firmware: Firmware, timeout: float) -> None:
    """Dumps the hardware inventory and records the QEMU baseline matrix row."""
    name = "boot-hw-probe"
    log_path = BUILD / f"{name}.serial.log"
    qemu_log_path = BUILD / f"{name}.qemu.log"
    log_path.unlink(missing_ok=True)
    data_image = BUILD / "hw-probe-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
        directory = Path(temporary)
        command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                               monitor=f"tcp:127.0.0.1:{port},server,nowait",
                               data_image=data_image)
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 3
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                    monitor.settimeout(10)
                    type_keys(monitor, "hw dump")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "VANTHEOR hw: dump path=/home/hw/inventory.json",
                                    process, deadline, name)
                    type_keys(monitor, "tpm")
                    monitor.sendall(b"sendkey ret\n")
                    wait_for_marker(log_path, "TPM PCR=8 EXTENDED=7 SEALED=1 QUOTE=1",
                                    process, deadline, name)
                    monitor.sendall(b"quit\n")
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
    actual = log_path.read_text(encoding="ascii", errors="replace")
    match = re.search(r"^VANTHEOR hw: inventory (\{.*\})$", actual, re.MULTILINE)
    if not match:
        raise ValueError(f"{name}: no inventory JSON line; see {log_path}")
    inventory = json.loads(match.group(1))
    if inventory.get("schema") != "vantheor-hw/1" or not inventory.get("pci"):
        raise ValueError(f"{name}: inventory JSON is incomplete; see {log_path}")
    if inventory.get("tpm") != "software" or inventory.get("cpus", 0) < 1:
        raise ValueError(f"{name}: inventory lacks TPM or CPU data; see {log_path}")
    if not re.search(r"^VANTHEOR tpm: seal policy=0,1,2,3,4,5 bytes=32 unseal=ok match=1$",
                     actual, re.MULTILINE):
        raise ValueError(f"{name}: TPM sealing proof missing; see {log_path}")
    matrix = ROOT / "hardware"
    matrix.mkdir(exist_ok=True)
    (matrix / "qemu-q35-ovmf.json").write_text(
        json.dumps(inventory, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"PASS {name} -> {log_path} pci={len(inventory['pci'])} schema=vantheor-hw/1 "
          f"matrix=hardware/qemu-q35-ovmf.json", flush=True)


def secureboot_test(firmware: Firmware, timeout: float) -> None:
    """Enrolls PK/KEK/db in OVMF, then proves unsigned loaders are refused."""
    from secureboot import prepare

    artifacts = prepare(BUILD / "secureboot", (BUILD / "BOOTX64.EFI").read_bytes(),
                        (BUILD / "KERNEL.ELF").read_bytes())
    qemu = firmware.qemu
    candidates = [qemu.parent, qemu.parent / "share", qemu.parent / "share/qemu",
                  qemu.parent.parent / "share/qemu"]
    secure_code = secure_vars = None
    for directory in candidates:
        code = directory / "edk2-x86_64-secure-code.fd"
        variables = directory / "edk2-i386-vars.fd"
        if code.is_file() and variables.is_file():
            secure_code, secure_vars = code, variables
            break
    if secure_code is None or secure_vars is None:
        raise ValueError("OVMF secure firmware pair (edk2-x86_64-secure-code.fd + "
                         "edk2-i386-vars.fd) not found; set VANTHEOR_OVMF_CODE/VARS to it")
    secure_firmware = Firmware(qemu, secure_code, secure_vars)
    saved_vars = BUILD / "secureboot" / "OVMF_VARS.enrolled.fd"

    def monitor_port() -> int:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            return probe.getsockname()[1]

    def quit_guest(log_path: Path, process: subprocess.Popen, port: int, deadline: float,
                   name: str) -> None:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                monitor.sendall(b"quit\n")
        except OSError:
            pass
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            stop(process)

    with TemporaryDirectory(dir=BUILD, prefix="vm-sb-") as temporary:
        directory = Path(temporary)
        # Boot 1: Setup Mode enrollment. The loader writes KEK/db/PK into the
        # pflash variable store, then continues to the desktop so OVMF can
        # flush the store before we quit cleanly.
        name = "boot-sb-enroll"
        log_path = BUILD / f"{name}.serial.log"
        qemu_log_path = BUILD / f"{name}.qemu.log"
        log_path.unlink(missing_ok=True)
        port = monitor_port()
        command = qemu_command(secure_firmware, directory, artifacts["enroll_image"],
                               f"file:../{log_path.name}", monitor=f"tcp:127.0.0.1:{port},server,nowait")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 3
                wait_for_marker(log_path, "VANTHEOR loader: enrolled kek=1 db=1 pk=1",
                                process, deadline, name)
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                quit_guest(log_path, process, port, deadline, name)
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        shutil.copyfile(directory / "VARS.fd", saved_vars)
        enroll_log = log_path.read_text(encoding="ascii", errors="replace")
        for pattern, problem in (
            (r"^VANTHEOR loader: secureboot enabled=0 setup=1$", "firmware was not in Setup Mode"),
            (r"^VANTHEOR loader: enroll name=KEK bytes=\d+ status=0x0$", "KEK enrollment failed"),
            (r"^VANTHEOR loader: enroll name=db bytes=\d+ status=0x0$", "db enrollment failed"),
            (r"^VANTHEOR loader: enroll name=PK bytes=\d+ status=0x0$", "PK enrollment failed"),
        ):
            if not re.search(pattern, enroll_log, re.MULTILINE):
                raise ValueError(f"{name}: {problem}; see {log_path}")

        # Boot 2: the signed loader boots with Secure Boot enforced.
        name = "boot-sb-signed"
        log_path = BUILD / f"{name}.serial.log"
        qemu_log_path = BUILD / f"{name}.qemu.log"
        log_path.unlink(missing_ok=True)
        port = monitor_port()
        command = qemu_command(secure_firmware, directory, artifacts["signed_image"],
                               f"file:../{log_path.name}", monitor=f"tcp:127.0.0.1:{port},server,nowait")
        shutil.copyfile(saved_vars, directory / "VARS.fd")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout * 3
                wait_for_marker(log_path, "VANTHEOR loader: secureboot enabled=1 setup=0",
                                process, deadline, name)
                wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                quit_guest(log_path, process, port, deadline, name)
            except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
            finally:
                stop(process)
        signed_log = log_path.read_text(encoding="ascii", errors="replace")
        if not re.search(r"^VANTHEOR tpm: secureboot enabled=1 measured=pcr7$", signed_log, re.MULTILINE):
            raise ValueError(f"{name}: kernel did not measure Secure Boot into PCR 7; see {log_path}")

        # Boot 3: the same firmware and enrolled keys must refuse the unsigned loader.
        name = "boot-sb-unsigned"
        log_path = BUILD / f"{name}.serial.log"
        qemu_log_path = BUILD / f"{name}.qemu.log"
        log_path.unlink(missing_ok=True)
        port = monitor_port()
        command = qemu_command(secure_firmware, directory, artifacts["unsigned_image"],
                               f"file:../{log_path.name}", monitor=f"tcp:127.0.0.1:{port},server,nowait")
        shutil.copyfile(saved_vars, directory / "VARS.fd")
        with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
            command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
        ) as process:
            try:
                deadline = time.monotonic() + timeout
                refused = False
                while time.monotonic() < deadline and process.poll() is None:
                    qemu_text = qemu_log_path.read_text(encoding="ascii", errors="replace")
                    serial_text = log_path.read_text(encoding="ascii", errors="replace") \
                        if log_path.exists() else ""
                    if re.search(r"(?i)security violation|access denied|failed to load.*BOOTX64|"
                                 r"image.*failed.*security", qemu_text + "\n" + serial_text):
                        refused = True
                        break
                    time.sleep(0.5)
                if not refused:
                    raise ValueError(f"{name}: firmware did not report a security refusal; "
                                     f"see {log_path}, {qemu_log_path}")
            finally:
                stop(process)
        unsigned_log = log_path.read_text(encoding="ascii", errors="replace")
        if "VANTHEOR loader:" in unsigned_log:
            raise ValueError(f"{name}: unsigned loader ran despite Secure Boot; see {log_path}")
    print(f"PASS boot-sb -> {BUILD / 'boot-sb-enroll.serial.log'} enroll=ok signed=enabled "
          f"unsigned=refused", flush=True)


def tpm_resume_test(firmware: Firmware, timeout: float) -> None:
    """Seals a secret to the PCR bank, stores it on disk, and unseals after reboot."""
    data_image = BUILD / "tpm-resume-data.img"
    data_image.write_bytes(bytes(8 * 1024 * 1024))

    def boot(name: str) -> str:
        log_path = BUILD / f"{name}.serial.log"
        qemu_log_path = BUILD / f"{name}.qemu.log"
        log_path.unlink(missing_ok=True)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
            directory = Path(temporary)
            command = qemu_command(firmware, directory, IMAGE, f"file:../{log_path.name}",
                                   monitor=f"tcp:127.0.0.1:{port},server,nowait",
                                   data_image=data_image)
            with qemu_log_path.open("wb") as qemu_log, subprocess.Popen(
                command, cwd=directory, stdout=qemu_log, stderr=subprocess.STDOUT,
            ) as process:
                try:
                    deadline = time.monotonic() + timeout * 3
                    wait_for_marker(log_path, "VANTHEOR session: ready", process, deadline, name)
                    try:
                        with socket.create_connection(("127.0.0.1", port), timeout=5) as monitor:
                            monitor.sendall(b"quit\n")
                    except OSError:
                        pass
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        stop(process)
                except (ValueError, OSError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{name}: {error}; logs: {log_path}, {qemu_log_path}") from error
                finally:
                    stop(process)
            shutil.copyfile(directory / "data.img", data_image)
        return log_path.read_text(encoding="ascii", errors="replace")

    first = boot("boot-tpm-resume-1")
    for pattern, problem in (
        (r"^VANTHEOR tpm: nv seed=created$", "first boot did not create the primary seed"),
        (r"^VANTHEOR tpm: nv sealed store=ok bytes=338 digest=[0-9a-f]{64}$",
         "first boot did not persist the sealed blob"),
    ):
        if not re.search(pattern, first, re.MULTILINE):
            raise ValueError(f"boot-tpm-resume-1: {problem}; see {BUILD / 'boot-tpm-resume-1.serial.log'}")
    if "resume=ok" in first:
        raise ValueError("boot-tpm-resume-1: resumed a seal on a freshly formatted volume")
    second = boot("boot-tpm-resume-2")
    for pattern, problem in (
        (r"^VANTHEOR tpm: nv seed=loaded$", "second boot did not load the primary seed"),
        (r"^VANTHEOR tpm: nv sealed resume=ok$", "second boot did not unseal the stored blob"),
        (r"^VANTHEOR tpm: seal policy=0,1,2,3,4,5 bytes=32 unseal=ok match=1$",
         "second boot lost the fresh-seal check"),
    ):
        if not re.search(pattern, second, re.MULTILINE):
            raise ValueError(f"boot-tpm-resume-2: {problem}; see {BUILD / 'boot-tpm-resume-2.serial.log'}")
    print(f"PASS boot-tpm-resume -> {BUILD / 'boot-tpm-resume-2.serial.log'} "
          f"store=ok resume=ok bytes=338", flush=True)


def run_tests(firmware: Firmware, timeout: float) -> None:
    host_tests()
    selfhost_test()
    loader, kernel = build()
    build("qemu-test-exit")
    test_vm(firmware, IMAGE, "boot-release", timeout, BOOT_MESSAGES)
    test_vm(firmware, TEST_IMAGE, "boot-debug-exit", timeout, BOOT_MESSAGES, test_exit=True)
    with TemporaryDirectory(dir=BUILD, prefix="images-") as temporary:
        missing = Path(temporary) / "missing.img"
        malformed = Path(temporary) / "malformed.img"
        write_image(missing, loader, None)
        write_image(malformed, loader, b"BAD!" + kernel[4:])
        test_vm(firmware, missing, "boot-missing-kernel", timeout,
                (LOADER_START, "VANTHEOR loader: error open kernel: EFI status 0x800000000000000e"), rejected=True)
        test_vm(firmware, malformed, "boot-invalid-elf", timeout,
                (LOADER_START, "VANTHEOR loader: error invalid ELF: InvalidHeader"), rejected=True)
    native_test(firmware, loader, timeout)
    interactive_test(firmware, timeout)
    pointer_frames_test(firmware, timeout)
    shell_test(firmware, timeout)
    ime_test(firmware, timeout)
    toolchain_test(firmware, timeout)
    volume_test(firmware, timeout)
    storage_test(firmware, timeout)
    signature_test(firmware, timeout)
    proc_test(firmware, timeout)
    fork_test(firmware, timeout)
    wide_test(firmware, timeout)
    pipe_test(firmware, timeout)
    select_test(firmware, timeout)
    shm_test(firmware, timeout)
    usb_test(firmware, timeout)
    net_test(firmware, timeout)
    socket_test(firmware, timeout)
    power_test(firmware, timeout)
    power_cycle_test(firmware, timeout)
    gpu_test(firmware, timeout)
    gpu_gl_test(firmware, timeout)
    audio_test(firmware, timeout)
    hda_test(firmware, timeout)
    ahci_irq_test(firmware, timeout)
    browser_test(firmware, timeout)
    browser_input_test(firmware, timeout)
    persistence_test(firmware, timeout)
    nvme_test(firmware, timeout)
    login_test(firmware, timeout)
    daily_test(firmware, timeout)
    drivers_test(firmware, timeout)
    smp_test(firmware, timeout)
    install_test(firmware, timeout)
    install_medium_test(firmware, timeout)
    ota_test(firmware, timeout)
    audit_test(firmware, timeout)
    release_test(firmware, timeout)
    network_update_test(firmware, timeout)
    hardware_probe_test(firmware, timeout)
    secureboot_test(firmware, timeout)
    tpm_resume_test(firmware, timeout)


def run_vmware_tests(timeout: float) -> None:
    from vmware import VMwareRunner

    runner = VMwareRunner()
    host_tests()
    build()
    build("exception-probe")
    for name, image, expected in (("release", IMAGE, BOOT_MESSAGES), ("exceptions", PROBE_IMAGE, PROBE_MESSAGES)):
        if name == "release":
            first = runner.boot(image, name, expected[-1], timeout)
            check_serial(first, expected)
            first_actual = first.read_text(encoding="ascii", errors="replace")
            check_persistence(first_actual, first, PERSIST_BOOT1, formatted=True)
            verify_attestation(first_actual, "vmware-release-boot1")
            first.rename(first.with_name("boot1.serial.log"))
            log_path = runner.boot(image, name, expected[-1], timeout, reuse=True)
        else:
            log_path = runner.boot(image, name, expected[-1], timeout)
        check_serial(log_path, expected)
        actual = log_path.read_text(encoding="ascii", errors="replace")
        if actual.count(LOADER_START) != 1:
            raise ValueError(f"expected one VMware boot per test VM; see {log_path}")
        cr3 = re.search(r"^VANTHEOR kernel: own CR3=(0x[0-9a-f]{16}) tables=([1-9]\d*)$", actual, re.MULTILINE)
        frames = re.search(r"^VANTHEOR kernel: frames verified usable=([1-9]\d*) free=([1-9]\d*)$", actual, re.MULTILINE)
        guard = re.search(r"^VANTHEOR kernel: page permissions verified guards=4 ist2_guard=(0x[0-9a-f]{16})$", actual, re.MULTILINE)
        heap = re.search(r"^VANTHEOR kernel: heap ready arenas=([1-9]\d*) bytes=([1-9]\d*)$", actual, re.MULTILINE)
        apic = re.search(r"^VANTHEOR kernel: APIC base=(0x[0-9a-f]{16}) timer hz=(\d+)$", actual, re.MULTILINE)
        preempt = re.search(r"^VANTHEOR kernel: preemption verified switches=(\d+) a=(\d+) b=(\d+)$", actual, re.MULTILINE)
        vfs = re.search(r"^VANTHEOR kernel: vfs ready nodes=(\d+)$", actual, re.MULTILINE)
        ipc = re.search(r"^VANTHEOR kernel: ipc ready channel=(\d+)$", actual, re.MULTILINE)
        shell = re.search(r"^VANTHEOR shell: done commands=(\d+)$", actual, re.MULTILINE)
        user = re.search(r"^VANTHEOR kernel: user exit status=(\d+)$", actual, re.MULTILINE)
        linux_elf = re.search(r"^VANTHEOR linux: ELF loaded entry=(0x[0-9a-f]+) segments=(\d+) pages=(\d+)$", actual, re.MULTILINE)
        linux_done = re.search(r"^VANTHEOR linux: compat verified syscalls=(\d+) exit=(\d+) mmap=(0x[0-9a-f]+) brk=(0x[0-9a-f]+) tid_cleared=(\d+) random=(\d+)$", actual, re.MULTILINE)
        linux_services = re.search(
            r"^VANTHEOR linux: compat services proc_opens=(\d+) proc_bytes=(\d+) proc_files=(\d+) "
            r"unix_bytes=(\d+) unix_binds=(\d+) unix_connects=(\d+) unix_accepts=(\d+) "
            r"epoll_events=(\d+) epoll_instances=(\d+) signals delivered=(\d+) returns=(\d+) "
            r"handler=(0x[0-9a-f]+)$",
            actual, re.MULTILINE)
        linux_threads = re.search(
            r"^VANTHEOR linux: threads clones=(\d+) exits=(\d+) switches=(\d+) tid_words=(\d+) "
            r"futex_waits=(\d+) futex_wakes=(\d+) futex_deadlocks=(\d+) live=(\d+) waiting=(\d+) "
            r"limit=(\d+)$",
            actual, re.MULTILINE)
        linux_workers = re.search(
            r"^VANTHEOR linux: threads counter=(\d+) workers=(\d+) futex=ok tls=ok tid=ok$",
            actual, re.MULTILINE)
        linux_dyn = re.search(
            r"^VANTHEOR linux: dyn loaded entry=(0x[0-9a-f]+) modules=(\d+) pages=(\d+) "
            r"relocations=(\d+) relative=(\d+) glob_dat=(\d+) jump_slot=(\d+) absolute=(\d+) "
            r"tpoff=(\d+) tls=(\d+) tls_offset=(-?\d+)$",
            actual, re.MULTILINE)
        linux_dyn_done = re.search(
            r"^VANTHEOR linux: dyn modules=(\d+) relocations=(\d+) relative=(\d+) glob_dat=(\d+) "
            r"jump_slot=(\d+) tpoff=(\d+) tls=(\d+) value=(0x[0-9a-f]+) syscalls=(\d+) exit=(\d+)$",
            actual, re.MULTILINE)
        windows_pe = re.search(r"^VANTHEOR windows: PE loaded base=(0x[0-9a-f]+) entry=(0x[0-9a-f]+) sections=(\d+) pages=(\d+) imports=(\d+)$", actual, re.MULTILINE)
        windows_done = re.search(r"^VANTHEOR windows: compat verified imports=(\d+) calls=(\d+) exit=(\d+)$", actual, re.MULTILINE)
        windows_services = re.search(
            r"^VANTHEOR windows: compat services registry opens=(\d+) set=(\d+) queried=(\d+) "
            r"surface=(0x[0-9a-f]+)$",
            actual, re.MULTILINE)
        windows_gdi = re.findall(
            r"^VANTHEOR windows: gdi window=(0x[0-9a-f]+) surface=(\d+)x(\d+) pixels=(\d+) "
            r"checksum=(0x[0-9a-f]+) status=painted$",
            actual, re.MULTILINE)
        windows_messages = re.search(
            r"^VANTHEOR windows: messages windows=(\d+) posted=(\d+) dispatched=(\d+) "
            r"paints=(\d+) defproc=(\d+) status=ok$",
            actual, re.MULTILINE)
        windows_library = re.search(
            r"^VANTHEOR windows: library name=user32\.dll handle=0x1000 status=ok$",
            actual, re.MULTILINE)
        windows_registry = re.search(
            r"^VANTHEOR windows: registry key=Software\\\\Vantheor handle=0x2000 status=ok$",
            actual, re.MULTILINE)
        hw_pci = re.search(r"^VANTHEOR hw: pci devices=(\d+) storage=(\d+) usb=(\d+) network=(\d+) audio=(\d+) display=(\d+)$", actual, re.MULTILINE)
        hw_ahci = re.search(r"^VANTHEOR hw: ahci abar=(0x[0-9a-f]+) version=(0x[0-9a-f]+) ports=(\d+) disks=(\d+)$", actual, re.MULTILINE)
        hw_disks = re.findall(r'^VANTHEOR hw: ahci disk port=(\d+) sectors=(\d+) model="([^"]*)" flush=(\w+)$', actual, re.MULTILINE)
        hw_acpi = re.search(r"^VANTHEOR hw: acpi rsdp=(0x[0-9a-f]+) revision=(\d+) oem=(\S*) entries=(\d+) fadt=yes sci=(\d+) pm1a=(0x[0-9a-f]+)$", actual, re.MULTILINE)
        frame = re.search(r"^VANTHEOR kernel: framebuffer ready (\d+)x(\d+) stride=(\d+) format=(\d)$", actual, re.MULTILINE)
        wm_ready = re.search(r"^VANTHEOR wm: windows=(\d+) focus=(\w+)$", actual, re.MULTILINE)
        desktop = re.search(r"^VANTHEOR desktop: frame ready checksum=(0x[0-9a-f]{16}) colors=(\d+) lit=(\d+)$", actual, re.MULTILINE)
        gfx_repaint = re.search(r"^VANTHEOR gfx: repaint pixels=(\d+) partial_cycles=(\d+) full_cycles=(\d+) frames=(\d+) partial_frames=(\d+) checksums=(0x[0-9a-f]{16})/(0x[0-9a-f]{16}) ok=1$", actual, re.MULTILINE)
        apps = re.search(r"^VANTHEOR apps: session windows=(\d+) commands=(\d+) files=(\w+) installed=(\d+) accent=(0x[0-9a-f]{6})$", actual, re.MULTILINE)
        apps_keyboard = re.search(r"^VANTHEOR apps: keyboard focus cycles=(\d+) windows=(\d+)$", actual, re.MULTILINE)
        apps_reverse = re.search(r"^VANTHEOR apps: keyboard reverse cycles=(\d+) windows=(\d+)$", actual, re.MULTILINE)
        apps_history = re.search(r"^VANTHEOR apps: shell history recalls=(\d+) clears=(\d+)$", actual, re.MULTILINE)
        apps_drag = re.search(r"^VANTHEOR apps: window drag moves=(\d+) delta=(-?\d+),(-?\d+) from=(-?\d+),(-?\d+) to=(-?\d+),(-?\d+)$", actual, re.MULTILINE)
        apps_edit = re.search(r'^VANTHEOR apps: shell edit cursor_moves=(\d+) deletes=(\d+) reply="([^"]*)"$', actual, re.MULTILINE)
        wm_controls = re.search(r"^VANTHEOR wm: controls maximize=(\d+) minimize=(\d+) close=(\d+) restore=(\d+) geometry=(\d+) hidden=(\d+) redisplays=(\d+)$", actual, re.MULTILINE)
        wm_snap = re.search(r"^VANTHEOR wm: snap window=(\d+) kind=(left|right|max) x=(\d+) y=(\d+) width=(\d+) height=(\d+)$", actual, re.MULTILINE)
        editor = re.search(r'^VANTHEOR editor: open=(\d+) lines=(\d+) runs=(\d+) checks=(\d+) errors=(\d+) diagnostic_line=(\d+) saves=(\d+) bytes=(\d+) readback=(\d+) output="([^"]*)"$', actual, re.MULTILINE)
        font = re.search(r"^VANTHEOR font: cjk glyphs=(\d+) missing=(\d+) table=(\d+)$", actual, re.MULTILINE)
        release_ledger = re.search(r"^VANTHEOR release: ledger schema=(\S+) sha256=([0-9a-f]{64})$", actual, re.MULTILINE)
        apps_frame = re.search(r"^VANTHEOR apps: frame ready checksum=(0x[0-9a-f]{16}) colors=(\d+) lit=(\d+)$", actual, re.MULTILINE)
        apps_accent = re.search(r"^VANTHEOR apps: accent updated accent=(0x[0-9a-f]{6}) checksum=(0x[0-9a-f]{16})$", actual, re.MULTILINE)
        release_linux = re.search(r"^VANTHEOR release: verify linux sha256=([0-9a-f]{64}) bytes=(\d+)$", actual, re.MULTILINE)
        release_windows = re.search(r"^VANTHEOR release: verify windows sha256=([0-9a-f]{64}) bytes=(\d+)$", actual, re.MULTILINE)
        release_package = re.search(r"^VANTHEOR release: verify package sha256=([0-9a-f]{64}) bytes=(\d+)$", actual, re.MULTILINE)
        release_install = re.search(r"^VANTHEOR release: install package sha256=([0-9a-f]{64}) verified bytes=(\d+)$", actual, re.MULTILINE)
        release_signature = re.search(r"^VANTHEOR release: signature hybrid ed25519\+lms-sha256-m32-h5 verify=ok signer=([0-9a-f]{16}) root=([0-9a-f]{16}) manifest=(\d+) bytes volume_digests=(\d+)$", actual, re.MULTILINE)
        release_root = re.search(r"^VANTHEOR release: certificate root serial=(\d+) name=(\S+) pq=lms-sha256-m32-h5 verify=ok root=([0-9a-f]{16})$", actual, re.MULTILINE)
        release_leaf = re.search(r"^VANTHEOR release: certificate leaf serial=(\d+) name=(\S+) issuer=([0-9a-f]{16}) ed25519=([0-9a-f]{16}) pq=([0-9a-f]{16}) verify=ok$", actual, re.MULTILINE)
        volume_pq = re.search(r"^VANTHEOR volume: pq anchors=(\d+) source=release-certificate$", actual, re.MULTILINE)
        wx_audit = re.search(r"^VANTHEOR security: wx audit pages=(\d+) executable=(\d+) writable=(\d+) violations=(\d+)$", actual, re.MULTILINE)
        audit_log = re.search(r"^VANTHEOR audit: events=(\d+) failures=(\d+) slots=(\d+)$", actual, re.MULTILINE)
        stability = re.search(
            r"^VANTHEOR stability: soak ticks=(\d+) switches=(\d+) samples=(\d+) overwrites=(\d+) "
            r"heap_used=(\d+) heap_delta=(-?\d+) arenas=(\d+) frame_cycles=(\d+) frame_delta=(-?\d+) "
            r"ahci_attempts=(\d+) ahci_retries=(\d+) ahci_failures=(\d+)$",
            actual, re.MULTILINE)
        if not cr3 or not frames or not guard or not heap or not apic or not preempt:
            raise ValueError(f"missing memory, heap, timer, or scheduler evidence; see {log_path}")
        if not vfs or not ipc or not shell or not user:
            raise ValueError(f"missing VFS, IPC, shell, or user-mode evidence; see {log_path}")
        if not linux_elf or not linux_done:
            raise ValueError(f"missing Linux compatibility evidence; see {log_path}")
        if not linux_services:
            raise ValueError(f"missing Linux /proc, socket, epoll or signal evidence; see {log_path}")
        if not linux_threads or not linux_workers:
            raise ValueError(f"missing Linux user-thread or futex evidence; see {log_path}")
        if (int(linux_threads[1]) < 3 or int(linux_threads[4]) < int(linux_threads[1])
                or int(linux_threads[5]) < 1 or int(linux_threads[6]) < 1
                or int(linux_threads[7]) != 0 or int(linux_threads[8]) != 0
                or int(linux_threads[9]) != 0 or int(linux_threads[10]) < 2):
            raise ValueError(f"Linux clone/futex accounting is inconsistent; see {log_path}")
        if int(linux_workers[1]) != 4000 or int(linux_workers[2]) != 4:
            raise ValueError(f"Linux worker threads did not complete their increments; see {log_path}")
        if not linux_dyn or not linux_dyn_done:
            raise ValueError(f"missing Linux dynamic-linker evidence; see {log_path}")
        if not windows_pe or not windows_done:
            raise ValueError(f"missing Windows compatibility evidence; see {log_path}")
        if not hw_pci or not hw_ahci or not hw_disks or not hw_acpi:
            raise ValueError(f"missing PCI, AHCI, or ACPI discovery evidence; see {log_path}")
        if not frame or not wm_ready or not desktop or not gfx_repaint:
            raise ValueError(f"missing framebuffer, WM, or compositor evidence; see {log_path}")
        if (not apps or not apps_keyboard or not apps_reverse or not apps_history
                or not apps_drag or not apps_edit or not wm_controls or not wm_snap
                or not apps_frame or not apps_accent or not editor or not font):
            raise ValueError(f"missing native application evidence; see {log_path}")
        if not release_linux or not release_windows or not release_package or not release_install or not release_ledger:
            raise ValueError(f"missing release integrity evidence; see {log_path}")
        if release_ledger[1] != "vantheor-audit/1" or release_ledger[2] != hashlib.sha256(release_ledger[1].encode("ascii")).hexdigest():
            raise ValueError(f"ledger schema digest is not bound to the signed manifest; see {log_path}")
        if any(int(match[2]) == 0 for match in (release_linux, release_windows, release_package, release_install)):
            raise ValueError(f"release integrity checked an empty payload; see {log_path}")
        if release_package[1] != release_install[1] or int(release_package[2]) != int(release_install[2]):
            raise ValueError(f"installed package digest does not match the verified package; see {log_path}")
        if len({release_linux[1], release_windows[1], release_package[1]}) != 3:
            raise ValueError(f"release digests must be distinct per artifact; see {log_path}")
        if not release_signature or int(release_signature[1], 16) == 0 or int(release_signature[3]) == 0:
            raise ValueError(f"missing or empty post-quantum release signature evidence; see {log_path}")
        if not release_root or int(release_root[1]) == 0 or release_root[3] != release_signature[2]:
            raise ValueError(f"root certificate does not anchor the release signature; see {log_path}")
        if not release_leaf or int(release_leaf[1]) <= int(release_root[1]) or release_leaf[3] != release_root[3]:
            raise ValueError(f"signer certificate is not issued by the pinned root; see {log_path}")
        if int(release_leaf[4], 16) != int(release_signature[1], 16):
            raise ValueError(f"release signature does not use the certified Ed25519 key; see {log_path}")
        if int(release_signature[4]) < 9 or not volume_pq or int(volume_pq[1]) > int(release_signature[4]):
            raise ValueError(f"volume payload digests are not anchored by the signed manifest; see {log_path}")
        if (not wx_audit or int(wx_audit[1]) == 0 or int(wx_audit[2]) == 0
                or int(wx_audit[3]) == 0 or int(wx_audit[4]) != 0):
            raise ValueError(f"W^X audit is incomplete or reports violations; see {log_path}")
        if not audit_log or int(audit_log[1]) == 0 or int(audit_log[2]) != 0:
            raise ValueError(f"audit log summary is missing or records failures; see {log_path}")
        if int(audit_log[3]) < int(audit_log[1]):
            raise ValueError(f"audit log reports more events than slots; see {log_path}")
        if not stability:
            raise ValueError(f"missing long-run stability soak evidence; see {log_path}")
        if (int(stability[1]) < 250 or int(stability[2]) == 0 or int(stability[3]) == 0
                or int(stability[4]) == 0 or int(stability[8]) == 0):
            raise ValueError(f"stability soak did not exercise timers, ring wrap, or frames; see {log_path}")
        if int(stability[6]) != 0 or int(stability[9]) != 0 or int(stability[12]) != 0:
            raise ValueError(f"stability soak reports heap/frame drift or AHCI failures; see {log_path}")
        if int(vfs[1]) != 4 or int(shell[1]) != 10 or int(user[1]) != 0:
            raise ValueError(f"Phase 2 service counters are inconsistent; see {log_path}")
        if int(linux_elf[1], 16) == 0 or int(linux_elf[2]) < 2 or int(linux_elf[3]) < 2:
            raise ValueError(f"Linux ELF image layout is incomplete; see {log_path}")
        if (int(linux_done[1]) < 16 or int(linux_done[2]) != 0
                or int(linux_done[3], 16) != 0x0000008000040000
                or int(linux_done[4], 16) <= 0x0000008000100000
                or int(linux_done[5]) != 1 or int(linux_done[6]) < 16):
            raise ValueError(f"Linux syscall ABI results are inconsistent; see {log_path}")
        if (int(linux_dyn[1], 16) == 0 or int(linux_dyn[2]) != 2 or int(linux_dyn[3]) < 8
                or int(linux_dyn[4]) < 8 or int(linux_dyn[5]) == 0 or int(linux_dyn[6]) == 0
                or int(linux_dyn[7]) == 0 or int(linux_dyn[9]) == 0
                or int(linux_dyn[10]) < 8 or int(linux_dyn[11]) >= 0):
            raise ValueError(f"dynamic linker did not place two modules with a TLS block; see {log_path}")
        if (int(linux_dyn_done[1]) != 2 or int(linux_dyn_done[2]) < 8
                or int(linux_dyn_done[3]) == 0 or int(linux_dyn_done[4]) == 0
                or int(linux_dyn_done[5]) == 0 or int(linux_dyn_done[6]) == 0
                or int(linux_dyn_done[7]) < 8
                or int(linux_dyn_done[8], 16) != 0x1122334455667788
                or int(linux_dyn_done[9]) < 2 or int(linux_dyn_done[10]) != 0):
            raise ValueError(f"dynamic linker relocation results are inconsistent; see {log_path}")
        if (int(windows_pe[1], 16) != 0x0000008000000000 or int(windows_pe[2], 16) == 0
                or int(windows_pe[3]) < 2 or int(windows_pe[4]) < 2 or int(windows_pe[5]) < 4):
            raise ValueError(f"Windows PE image layout is incomplete; see {log_path}")
        if (int(windows_done[1]) < 3 or int(windows_done[2]) < int(windows_done[1])
                or int(windows_done[3]) != 0):
            raise ValueError(f"Windows syscall ABI results are inconsistent; see {log_path}")
        if not windows_services or not windows_gdi or not windows_library or not windows_registry:
            raise ValueError(f"missing Windows shim, registry or GDI evidence; see {log_path}")
        if not windows_messages:
            raise ValueError(f"missing Windows message loop evidence; see {log_path}")
        painted = sum(int(pixels) for _, _, _, pixels, _ in windows_gdi)
        if len(windows_gdi) < 2 or painted < 10:
            raise ValueError(f"Windows window painting did not cover two windows; see {log_path}")
        if any(int(width) < 32 or int(height) < 24 for _, width, height, _, _ in windows_gdi):
            raise ValueError(f"Windows GDI reported an empty client area; see {log_path}")
        if (int(windows_messages[1]) < 2 or int(windows_messages[2]) < 10
                or int(windows_messages[3]) < 10 or int(windows_messages[4]) < 2
                or int(windows_messages[5]) < 4):
            raise ValueError(f"Windows message queue was not pumped through DispatchMessageA; see {log_path}")
        if (int(windows_services[1]) < 1 or int(windows_services[2]) < 1
                or int(windows_services[3]) < 6):
            raise ValueError(f"Windows registry or GDI path did not run; see {log_path}")
        if (int(hw_pci[1]) < 3 or int(hw_pci[2]) < 1 or int(hw_pci[6]) < 1):
            raise ValueError(f"PCI enumeration is incomplete; see {log_path}")
        if int(hw_ahci[3]) < 1 or int(hw_ahci[4]) < 2 or len(hw_disks) < 2:
            raise ValueError(f"AHCI controller or disk identities are incomplete; see {log_path}")
        if any(int(disk[1]) == 0 for disk in hw_disks):
            raise ValueError(f"AHCI disk identity reports zero sectors; see {log_path}")
        if (int(hw_acpi[1], 16) == 0 or int(hw_acpi[2]) < 2 or int(hw_acpi[4]) < 2
                or int(hw_acpi[5]) == 0 or int(hw_acpi[6], 16) == 0):
            raise ValueError(f"ACPI root table or FADT discovery is incomplete; see {log_path}")
        if int(wm_ready[1]) != 2 or wm_ready[2] != "terminal":
            raise ValueError(f"window manager state is inconsistent; see {log_path}")
        if int(desktop[1], 16) == 0 or int(desktop[2]) < 8 or int(desktop[3]) < 40:
            raise ValueError(f"compositor frame is blank or lacks colors; see {log_path}")
        if (int(gfx_repaint[1]) < 1000 or int(gfx_repaint[1]) >= 1000000
                or int(gfx_repaint[4]) < 3 or int(gfx_repaint[5]) != 1):
            raise ValueError(f"incremental repaint did not cover a local damage region; see {log_path}")
        if gfx_repaint[6] != gfx_repaint[7]:
            raise ValueError(f"incremental repaint diverged from a full render; see {log_path}")
        if int(apps[1]) != 6 or int(apps[2]) != 13 or apps[3] != "open" or int(apps[4]) == 0:
            raise ValueError(f"native application session is incomplete; see {log_path}")
        if int(apps_keyboard[2]) != 6 or int(apps_keyboard[1]) != int(apps_keyboard[2]):
            raise ValueError(f"keyboard focus did not reach every window; see {log_path}")
        if int(apps_reverse[2]) != 6 or int(apps_reverse[1]) != int(apps_reverse[2]):
            raise ValueError(f"reverse keyboard focus did not reach every window; see {log_path}")
        if int(apps_history[1]) != 4 or int(apps_history[2]) != 1:
            raise ValueError(f"terminal history or Esc handling is inconsistent; see {log_path}")
        if (int(apps_drag[1]) != 3 or int(apps_drag[2]) != 24 or int(apps_drag[3]) != 18
                or int(apps_drag[6]) - int(apps_drag[4]) != int(apps_drag[2])
                or int(apps_drag[7]) - int(apps_drag[5]) != int(apps_drag[3])):
            raise ValueError(f"title-bar dragging did not move the window as requested; see {log_path}")
        if (int(apps_edit[1]) != 5 or int(apps_edit[2]) != 1 or apps_edit[3] != "abcz"):
            raise ValueError(f"mid-line terminal editing produced the wrong command; see {log_path}")
        if (int(wm_controls[1]) != 1 or int(wm_controls[2]) != 1 or int(wm_controls[3]) != 1
                or int(wm_controls[4]) != 2 or int(wm_controls[5]) != 1
                or int(wm_controls[6]) != 1 or int(wm_controls[7]) != 2):
            raise ValueError(f"window controls did not maximise, minimise, close, or restore correctly; see {log_path}")
        # Edge snapping: the scripted drag ended on the left border, so the
        # window must occupy that half of the work area, below the panel and
        # above the dock, without leaving the screen.
        screen_width, screen_height = int(frame[1]), int(frame[2])
        snap_x, snap_y = int(wm_snap[3]), int(wm_snap[4])
        snap_width, snap_height = int(wm_snap[5]), int(wm_snap[6])
        if wm_snap[2] != "left":
            raise ValueError(f"edge snapping reported {wm_snap[2]} instead of the left tile; see {log_path}")
        if abs(snap_width - (screen_width - 2 * snap_x) // 2) > 2:
            raise ValueError(f"left tile is not half the work area ({snap_width} of {screen_width}); see {log_path}")
        if snap_y < 32 or snap_y + snap_height > screen_height:
            raise ValueError(f"tiled window left the work area (y={snap_y} h={snap_height}); see {log_path}")
        if int(apps_frame[1], 16) == 0 or int(apps_frame[2]) < 8 or int(apps_frame[3]) < 40:
            raise ValueError(f"application frame is blank or lacks colors; see {log_path}")
        # The editor opened the shipped sample, ran it, marked the line it was
        # told to fail on, undid the edit and saved the buffer back.
        if (int(editor[1]) != 1 or int(editor[2]) < 8 or int(editor[3]) != 1
                or int(editor[4]) != 1 or int(editor[5]) != 1 or int(editor[6]) < 9
                or int(editor[7]) != 1 or int(editor[8]) == 0 or int(editor[9]) != 1
                or not editor[10]):
            raise ValueError(f"Yaoyan editor did not run, diagnose, undo, or save the sample; see {log_path}")
        if int(font[1]) == 0 or int(font[2]) != 0 or int(font[3]) < 40:
            raise ValueError(f"CJK glyph table does not cover the shipped samples; see {log_path}")
        if int(apps_accent[1], 16) == int(apps[5], 16):
            raise ValueError(f"settings accent did not change after cycling; see {log_path}")
        if int(apps_accent[2], 16) == int(apps_frame[1], 16):
            raise ValueError(f"accent change did not alter the composed frame; see {log_path}")
        if "VANTHEOR kernel: error:" in actual:
            raise ValueError(f"kernel reported a runtime error; see {log_path}")
        if int(apic[2]) != 100 or int(preempt[1]) < 6 or int(preempt[2]) < 2 or int(preempt[3]) < 2:
            raise ValueError(f"timer or preemption counters are inconsistent; see {log_path}")
        ticks_a = len(re.findall(r"^VANTHEOR thread A tick=\d+$", actual, re.MULTILINE))
        ticks_b = len(re.findall(r"^VANTHEOR thread B tick=\d+$", actual, re.MULTILINE))
        if ticks_a < 2 or ticks_b < 2:
            raise ValueError(f"both kernel threads must reach the console; see {log_path}")
        root = int(cr3[1], 16)
        if root == 0 or root % 4096 or int(frames[1]) - int(frames[2]) != int(cr3[2]):
            raise ValueError(f"page table root or physical frame accounting is inconsistent; see {log_path}")
        if name == "exceptions":
            breakpoint = r"^VANTHEOR kernel: #BP vector=3 rip=0x[0-9a-f]{16} error=0x0 stack=boot$"
            page_fault = r"^VANTHEOR kernel: #PF vector=14 rip=0x[0-9a-f]{16} error=0x0 cr2=0x0000400000000000 ist=2 verified$"
            guard_fault = rf"^VANTHEOR kernel: stack guard #PF vector=14 rip=0x[0-9a-f]{{16}} error=0x0 cr2={guard[1]} ist=2 verified$"
            for pattern in (breakpoint, page_fault, guard_fault):
                if not re.search(pattern, actual, re.MULTILINE):
                    raise ValueError(f"VMware exception frame does not match the probe contract; see {log_path}")
        if name == "release":
            check_persistence(actual, log_path, PERSIST_BOOT2, formatted=False)
            verify_attestation(actual, "vmware-release-boot2")
        if name == "release" and any(marker in actual for marker in EXCEPTION_MESSAGES):
            raise ValueError(f"release unexpectedly ran exception probes; see {log_path}")
        print(f"PASS vmware-{name} -> {log_path}", flush=True)


def configure_environment() -> None:
    temp_dir = BUILD / "tmp"
    temp_dir.mkdir(parents=True, exist_ok=True)
    os.environ.update({key: str(temp_dir) for key in ("TMP", "TEMP", "TMPDIR")})

    # The optional Windows development bundle lives entirely under build/.
    target = "x86_64-pc-windows-gnu"
    rustup_home = TOOLS / "rustup"
    cargo_home = TOOLS / "cargo"
    bin_directory = cargo_home / "bin"
    lld = rustup_home / f"toolchains/stable-{target}/lib/rustlib/{target}/bin/rust-lld.exe"
    if (os.name == "nt" and (bin_directory / "cargo.exe").is_file() and lld.is_file()
            and not (os.environ.get("CARGO_HOME") or os.environ.get("RUSTUP_HOME"))):
        os.environ["CARGO_HOME"] = str(cargo_home)
        os.environ["RUSTUP_HOME"] = str(rustup_home)
        os.environ["PATH"] = str(bin_directory) + os.pathsep + os.environ.get("PATH", "")
        os.environ.setdefault("VANTHEOR_HOST_TARGET", target)
        os.environ.setdefault("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER", str(lld))
        os.environ.setdefault("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS", "-C linker-flavor=ld.lld")
    os.environ.setdefault("CARGO_HOME", str(BUILD / "cargo-home"))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("build", help="compile both guest binaries and write build/vantheor.img")
    commands.add_parser("run", help="boot the release image with serial output on the console")
    release_parser = commands.add_parser("release", help="build a versioned image and a SHA-256 release manifest")
    release_parser.add_argument("--version", default="0.8.0", help="dotted numeric release version (default: 0.8.0)")
    test = commands.add_parser("test", help="run host unit tests and QEMU boot checks")
    test.add_argument("--timeout", type=float, default=30, help="timeout per VM in seconds (default: 30)")
    vmware = commands.add_parser("vmware-test", help="run host tests and boot release/probe images in VMware Workstation")
    vmware.add_argument("--timeout", type=float, default=45, help="timeout per VM in seconds (default: 45)")
    args = parser.parse_args()

    try:
        configure_environment()
        if args.action == "build":
            build()
        elif args.action == "release":
            release(args.version)
        elif args.action == "run":
            if not IMAGE.is_file():
                raise ValueError("build/vantheor.img is missing. Run python tools/vantheor.py build first.")
            firmware = discover_firmware()
            with TemporaryDirectory(dir=BUILD, prefix="vm-") as temporary:
                directory = Path(temporary)
                subprocess.run(qemu_command(firmware, directory, IMAGE, "stdio"), cwd=directory, check=True)
        else:
            if not isfinite(args.timeout) or args.timeout <= 0:
                raise ValueError("--timeout must be a positive finite number")
            if args.action == "test":
                run_tests(discover_firmware(), args.timeout)
            else:
                run_vmware_tests(args.timeout)
    except KeyboardInterrupt:
        return 130
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"VANTHEOR tooling: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
