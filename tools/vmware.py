"""Boot a copy of a VANTHEOR disk in the workspace's VMware Workstation installation."""

import os
from pathlib import Path
import shutil
import subprocess
from tempfile import mkdtemp
import time
from uuid import uuid4


SECTOR_SIZE = 512
DATA_DISK_BYTES = 8 * 1024 * 1024


def write_descriptor(directory: Path, name: str, sectors: int) -> None:
    heads, sectors_per_track = 16, 63
    cylinders = max(1, sectors // (heads * sectors_per_track))
    (directory / f"{name}.vmdk").write_text(
        f'''# Disk DescriptorFile
version=1
encoding="UTF-8"
CID={uuid4().hex[:8]}
parentCID=ffffffff
createType="monolithicFlat"

# Extent description
RW {sectors} FLAT "{name}-flat.vmdk" 0

# Disk Data Base
ddb.adapterType = "ide"
ddb.geometry.cylinders = "{cylinders}"
ddb.geometry.heads = "{heads}"
ddb.geometry.sectors = "{sectors_per_track}"
ddb.virtualHWVersion = "20"
''', encoding="ascii",
    )


def write_disk(directory: Path, image: Path) -> None:
    size = image.stat().st_size
    if size == 0 or size % SECTOR_SIZE:
        raise ValueError("VMware requires a nonempty, sector-aligned VANTHEOR disk image")
    sectors = size // SECTOR_SIZE
    shutil.copyfile(image, directory / "vantheor-flat.vmdk")
    write_descriptor(directory, "vantheor", sectors)


def write_data_disk(directory: Path) -> None:
    """Creates a blank data disk so VANTHEOR can format and persist state."""
    sectors = DATA_DISK_BYTES // SECTOR_SIZE
    with (directory / "data-flat.vmdk").open("wb") as disk:
        disk.truncate(DATA_DISK_BYTES)
    write_descriptor(directory, "data", sectors)


def write_vmx(directory: Path, name: str) -> Path:
    work = directory / "work"
    work.mkdir(exist_ok=True)
    vmx = directory / "vantheor.vmx"
    vmx.write_text(
        f'''.encoding = "UTF-8"
config.version = "8"
virtualHW.version = "20"
displayName = "VANTHEOR OS {name}"
guestOS = "other-64"
firmware = "efi"
efi.secureBoot.enabled = "FALSE"
uefi.allowAuthBypass = "FALSE"
bios.bootOrder = "hdd"
numvcpus = "1"
memsize = "256"
svga.present = "TRUE"
mks.enable3d = "FALSE"
vhv.enable = "FALSE"
usb.present = "FALSE"
vmci0.present = "FALSE"
ethernet0.present = "FALSE"
sound.present = "FALSE"
floppy0.present = "FALSE"
sata0.present = "TRUE"
sata0:0.present = "TRUE"
sata0:0.deviceType = "disk"
sata0:0.fileName = "vantheor.vmdk"
sata0:1.present = "TRUE"
sata0:1.deviceType = "disk"
sata0:1.fileName = "data.vmdk"
serial0.present = "TRUE"
serial0.startConnected = "TRUE"
serial0.fileType = "file"
serial0.fileName = "vantheor.serial.log"
msg.autoAnswer = "TRUE"
workingDir = "{work.as_posix()}"
log.fileName = "{(directory / 'vmware.log').as_posix()}"
nvram = "{(directory / 'vantheor.nvram').as_posix()}"
''', encoding="utf-8",
    )
    return vmx


def isolated_environment(directory: Path) -> dict[str, str]:
    environment = os.environ.copy()
    for key, subdirectory in (("USERPROFILE", "profile"), ("APPDATA", "roaming"),
                              ("LOCALAPPDATA", "local"), ("PROGRAMDATA", "common"),
                              ("ALLUSERSPROFILE", "common"), ("TEMP", "tmp"),
                              ("TMP", "tmp"), ("TMPDIR", "tmp")):
        path = directory / subdirectory
        path.mkdir(exist_ok=True)
        environment[key] = str(path)
    return environment


class VMwareRunner:
    def __init__(self) -> None:
        installed = Path(os.environ.get("ProgramFiles(x86)", "C:/Program Files (x86)"))
        default = installed / "VMware" / "VMware Workstation" / "vmware.exe"
        configured = os.environ.get("VANTHEOR_VMWARE") or shutil.which("vmware.exe")
        self.workstation = Path(configured).resolve() if configured else default
        if os.name != "nt" or not self.workstation.is_file():
            raise ValueError("Set VANTHEOR_VMWARE to the path to VMware Workstation's vmware.exe.")
        self.vmrun = self.workstation.with_name("vmrun.exe")
        if not self.vmrun.is_file():
            raise ValueError(f"VMware shutdown utility not found: {self.vmrun}")
        output = Path(os.environ.get("VANTHEOR_VMWARE_OUTPUT", "build/VANTHEOR-OS-tests")).resolve()
        output.mkdir(parents=True, exist_ok=True)
        self.directory = Path(mkdtemp(dir=output, prefix="run-"))

    def boot(self, image: Path, name: str, final_marker: str, timeout: float,
             reuse: bool = False) -> Path:
        directory = self.directory / name
        serial_log = directory / "vantheor.serial.log"
        if reuse:
            if not directory.is_dir():
                raise ValueError(f"cannot reuse VM directory {directory}; it does not exist")
            if serial_log.exists():
                raise ValueError(f"rotate {serial_log.name} before booting the same VM again")
            write_disk(directory, image)
        else:
            directory.mkdir()
            write_disk(directory, image)
            write_data_disk(directory)
        vmx = write_vmx(directory, name)
        environment = isolated_environment(directory)
        vm_log = directory / "vmware.log"
        startup = subprocess.STARTUPINFO()
        startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        startup.wShowWindow = subprocess.SW_HIDE

        with (directory / "launch.log").open("wb") as launcher_log, subprocess.Popen(
            [str(self.workstation), "-n", "-x", "-q", str(vmx)], cwd=directory, env=environment,
            stdout=launcher_log, stderr=subprocess.STDOUT, startupinfo=startup,
        ) as launcher:
            try:
                deadline = time.monotonic() + timeout
                while time.monotonic() < deadline:
                    if serial_log.is_file():
                        serial = serial_log.read_text(encoding="ascii", errors="replace")
                        if final_marker in serial:
                            return serial_log
                        if any(marker in serial for marker in (
                            "VANTHEOR loader: error", "VANTHEOR kernel: error", "VANTHEOR kernel: panic",
                            "VANTHEOR kernel: fatal",
                        )):
                            raise ValueError(f"guest stopped before completing startup; see {serial_log}")
                    if launcher.poll() not in (None, 0) and not vm_log.exists():
                        raise ValueError(f"Workstation exited with status {launcher.returncode}; see {launcher_log.name}")
                    time.sleep(0.1)
                raise ValueError(f"VMware guest startup timed out; see {serial_log} and {vm_log}")
            finally:
                try:
                    self.power_off(vmx, environment)
                finally:
                    if launcher.poll() is None:
                        try:
                            # Workstation's -q closes the VM tab after power-off and releases its lock.
                            launcher.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            launcher.terminate()
                            launcher.wait(timeout=5)

    def power_off(self, vmx: Path, environment: dict[str, str]) -> None:
        # The VM-specific lock exists only while this generated VM is powered on.
        if not vmx.with_suffix(".vmx.lck").exists():
            return
        stop_log = vmx.with_name("stop.log")
        with stop_log.open("wb") as log:
            try:
                result = subprocess.run([str(self.vmrun), "-T", "ws", "stop", str(vmx), "hard"],
                                        cwd=vmx.parent, env=environment, stdout=log,
                                        stderr=subprocess.STDOUT, timeout=15, creationflags=subprocess.CREATE_NO_WINDOW)
            except subprocess.TimeoutExpired as error:
                raise ValueError(f"VMware shutdown timed out; see {stop_log}") from error
        if result.returncode != 0 and vmx.with_suffix(".vmx.lck").exists():
            raise ValueError(f"VMware shutdown returned {result.returncode}; see {stop_log}")
