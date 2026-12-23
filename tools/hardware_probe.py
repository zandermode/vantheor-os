#!/usr/bin/env python3
"""Collects hardware matrix rows from QEMU or a real machine's serial log.

Every boot prints one `VANTHEOR hw: inventory {json}` line when `hw dump` runs.
`--qemu` boots the built image with a blank data disk, types the command through
the QEMU monitor and writes `hardware/qemu-q35-ovmf.json`. `--serial-log` turns a
serial capture from a physical machine into `hardware/<name>.json` after the same
command was typed into its terminal, so evidence from real hardware uses the
same schema and validation as the QEMU baseline.
"""

import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MATRIX = ROOT / "hardware"
INVENTORY = re.compile(r"^VANTHEOR hw: inventory (\{.*\})$", re.MULTILINE)
REQUIRED = ("schema", "hypervisor", "cpu_vendor", "cpus", "display", "acpi_rsdp", "pci",
            "ahci", "nvme", "network", "gpu", "tpm")


def validate(inventory: dict) -> None:
    missing = [key for key in REQUIRED if key not in inventory]
    if missing:
        raise ValueError(f"inventory is missing fields: {missing}")
    if inventory["schema"] != "vantheor-hw/1":
        raise ValueError(f"unexpected schema {inventory['schema']!r}")
    if not isinstance(inventory["pci"], list) or not inventory["pci"]:
        raise ValueError("inventory has no PCI devices")
    if inventory["cpus"] < 1:
        raise ValueError("inventory reports no CPUs")


def parse_serial(path: Path) -> dict:
    text = path.read_text(encoding="utf-8", errors="replace")
    matches = INVENTORY.findall(text)
    if not matches:
        raise ValueError(f"{path}: no 'VANTHEOR hw: inventory' line; run `hw dump` first")
    inventory = json.loads(matches[-1])
    validate(inventory)
    return inventory


def write_row(name: str, inventory: dict, directory: Path) -> Path:
    if not re.fullmatch(r"[a-z0-9][a-z0-9._-]*", name):
        raise ValueError(f"row name {name!r} must be lowercase ASCII")
    directory.mkdir(exist_ok=True)
    target = directory / f"{name}.json"
    target.write_text(json.dumps(inventory, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return target


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qemu", action="store_true",
                        help="boot QEMU, run `hw dump` and write hardware/qemu-q35-ovmf.json")
    parser.add_argument("--serial-log", type=Path,
                        help="serial log captured from a machine after `hw dump`")
    parser.add_argument("--name", help="matrix row name for --serial-log")
    parser.add_argument("--out-dir", type=Path, default=MATRIX)
    args = parser.parse_args()
    if args.qemu:
        sys.path.insert(0, str(ROOT / "tools"))
        import vantheor
        firmware = vantheor.discover_firmware()
        vantheor.hardware_probe_test(firmware, 120)
        return 0
    if not args.serial_log or not args.name:
        parser.error("use --qemu, or both --serial-log and --name")
    inventory = parse_serial(args.serial_log)
    target = write_row(args.name, inventory, args.out_dir)
    print(f"wrote {target} pci={len(inventory['pci'])} hypervisor={inventory['hypervisor']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
