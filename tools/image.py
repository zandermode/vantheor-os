"""Build the fixed-size VANTHEOR development disk with a GPT and one FAT32 ESP."""

from pathlib import Path
import struct
from tempfile import NamedTemporaryFile
from typing import BinaryIO
from uuid import UUID
from zlib import crc32


SECTOR = 512
SECTORS = 64 * 1024 * 1024 // SECTOR
GPT_ENTRIES = 128
GPT_ENTRY_SIZE = 128
GPT_TABLE_SECTORS = GPT_ENTRIES * GPT_ENTRY_SIZE // SECTOR
FIRST_USABLE = 2 + GPT_TABLE_SECTORS
LAST_USABLE = SECTORS - GPT_TABLE_SECTORS - 2
ESP_START = 2048
ESP_SECTORS = LAST_USABLE - ESP_START + 1
FAT_COUNT = 2
FAT_SECTORS = (ESP_SECTORS + (SECTOR // 4) - 1) // (SECTOR // 4)
RESERVED = 32 + (-(ESP_START + 32 + FAT_COUNT * FAT_SECTORS) % 8)
DATA_START = ESP_START + RESERVED + FAT_COUNT * FAT_SECTORS
DATA_CLUSTERS = LAST_USABLE - DATA_START + 1
FAT_END = 0x0FFFFFFF

ESP_TYPE = UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b")
DISK_ID = UUID("8249bddf-8119-4d81-a1fc-aa11eceebdf8")
PARTITION_ID = UUID("d51d8444-55f8-4e57-b2c0-edd6098cb6bf")


def write_at(file: BinaryIO, lba: int, data: bytes | bytearray) -> None:
    file.seek(lba * SECTOR)
    file.write(data)


def gpt_header(current: int, alternate: int, table_lba: int, table_crc: int) -> bytearray:
    header = bytearray(SECTOR)
    struct.pack_into(
        "<8sIIIIQQQQ16sQIII", header, 0,
        b"EFI PART", 0x00010000, 92, 0, 0, current, alternate, FIRST_USABLE, LAST_USABLE,
        DISK_ID.bytes_le, table_lba, GPT_ENTRIES, GPT_ENTRY_SIZE, table_crc,
    )
    struct.pack_into("<I", header, 16, crc32(header[:92]))
    return header


def write_gpt(file: BinaryIO) -> None:
    mbr = bytearray(SECTOR)
    struct.pack_into("<B3sB3sII", mbr, 446, 0, b"\0\x02\0", 0xEE, b"\xff" * 3, 1, SECTORS - 1)
    mbr[510:] = b"\x55\xaa"
    write_at(file, 0, mbr)

    table = bytearray(GPT_ENTRIES * GPT_ENTRY_SIZE)
    struct.pack_into("<16s16sQQQ72s", table, 0, ESP_TYPE.bytes_le, PARTITION_ID.bytes_le,
                     ESP_START, LAST_USABLE, 0, "VANTHEOR EFI".encode("utf-16-le"))
    checksum = crc32(table)
    backup_header = SECTORS - 1
    backup_table = backup_header - GPT_TABLE_SECTORS
    write_at(file, 1, gpt_header(1, backup_header, 2, checksum))
    write_at(file, 2, table)
    write_at(file, backup_table, table)
    write_at(file, backup_header, gpt_header(backup_header, 1, backup_table, checksum))


def boot_sector() -> bytearray:
    boot = bytearray(SECTOR)
    # One 512-byte sector per cluster, root at cluster 2, backup BPB at sector 6.
    struct.pack_into("<3s8sHBHBHHBHHHII", boot, 0, b"\xeb\x58\x90", b"VANTHEOR",
                     SECTOR, 1, RESERVED, FAT_COUNT, 0, 0, 0xF8, 0, 63, 255, ESP_START, ESP_SECTORS)
    struct.pack_into("<IHHIHH", boot, 36, FAT_SECTORS, 0, 0, 2, 1, 6)
    struct.pack_into("<BBBI11s8s", boot, 64, 0x80, 0, 0x29, 0x4E4F5641,
                     b"VANTHEOR OS", b"FAT32   ")
    boot[510:] = b"\x55\xaa"
    return boot


def directory_entry(name: bytes, attributes: int, cluster: int, size: int = 0) -> bytes:
    # Fixed 1980-01-01 timestamps make repeated packaging deterministic.
    date = 0x0021
    return struct.pack("<11sBBBHHHHHHHI", name, attributes, 0, 0, 0, date, date,
                       cluster >> 16, 0, date, cluster & 0xffff, size)


def fat_name(name: str) -> bytes:
    stem, _, extension = name.upper().partition(".")
    return (stem.ljust(8)[:8] + extension.ljust(3)[:3]).encode("ascii")


def write_esp(file: BinaryIO, loader: bytes, kernel: bytes | None,
              installer: bool = False,
              extra_files: dict[str, bytes] | None = None) -> None:
    fat = bytearray(FAT_SECTORS * SECTOR)
    struct.pack_into("<II", fat, 0, 0x0FFFFFF8, FAT_END)
    for cluster in (2, 3, 4, 5):
        struct.pack_into("<I", fat, cluster * 4, FAT_END)

    next_cluster = 6

    def add_file(data: bytes) -> int:
        nonlocal next_cluster
        count = (len(data) + SECTOR - 1) // SECTOR
        first = next_cluster
        if count == 0 or first + count > DATA_CLUSTERS + 2:
            raise ValueError("ESP payload is empty or does not fit")
        next_cluster += count
        for cluster in range(first, next_cluster):
            successor = cluster + 1 if cluster + 1 < next_cluster else FAT_END
            struct.pack_into("<I", fat, cluster * 4, successor)
        write_at(file, DATA_START + first - 2, data)
        return first

    loader_cluster = add_file(loader)
    root = b"".join((directory_entry(b"VANTHEOR OS", 0x08, 0),
                     directory_entry(b"EFI        ", 0x10, 3),
                     directory_entry(b"VANTHEOR   ", 0x10, 5)))
    write_at(file, DATA_START, root)

    def write_directory(cluster: int, parent: int, contents: bytes) -> None:
        dot = directory_entry(b".          ", 0x10, cluster)
        dotdot = directory_entry(b"..         ", 0x10, parent)
        write_at(file, DATA_START + cluster - 2, dot + dotdot + contents)

    write_directory(3, 0, directory_entry(b"BOOT       ", 0x10, 4))
    write_directory(4, 3, directory_entry(b"BOOTX64 EFI", 0x20, loader_cluster, len(loader)))
    vantheor_contents = b""
    if kernel is not None:
        kernel_cluster = add_file(kernel)
        vantheor_contents = directory_entry(b"KERNEL  ELF", 0x20, kernel_cluster, len(kernel))
    if installer:
        # The loader reports this marker; the kernel then installs on boot, which
        # is what distinguishes an install medium from the ordinary boot disk.
        marker = b"vantheor-installer-1\n"
        vantheor_contents += directory_entry(b"SETUP       ", 0x20, add_file(marker), len(marker))
    for name, data in sorted((extra_files or {}).items()):
        vantheor_contents += directory_entry(fat_name(name), 0x20, add_file(data), len(data))
    write_directory(5, 0, vantheor_contents)

    boot = boot_sector()
    fsinfo = bytearray(SECTOR)
    struct.pack_into("<I", fsinfo, 0, 0x41615252)
    free_clusters = DATA_CLUSTERS - (next_cluster - 2)
    struct.pack_into("<IIII", fsinfo, 484, 0x61417272, free_clusters,
                     next_cluster if free_clusters else 0xFFFFFFFF, 0xAA550000)
    for sector in (0, 6):
        write_at(file, ESP_START + sector, boot)
        write_at(file, ESP_START + sector + 1, fsinfo)
    for copy in range(FAT_COUNT):
        write_at(file, ESP_START + RESERVED + copy * FAT_SECTORS, fat)


def write_image(destination: Path, loader: bytes, kernel: bytes | None,
                installer: bool = False,
                extra_files: dict[str, bytes] | None = None) -> None:
    """Publish an image atomically after both the partition table and ESP are written."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    file = NamedTemporaryFile(dir=destination.parent, prefix="vantheor-", suffix=".tmp", delete=False)
    temporary = Path(file.name)
    try:
        with file:
            file.truncate(SECTORS * SECTOR)
            write_gpt(file)
            write_esp(file, loader, kernel, installer, extra_files)
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)
