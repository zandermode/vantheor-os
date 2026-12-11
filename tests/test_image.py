import struct
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from uuid import UUID
from zlib import crc32

from tools.image import write_image


ROOT = Path(__file__).resolve().parents[1]
SECTOR = 512


class ImageTest(unittest.TestCase):
    def setUp(self):
        build = ROOT / "build"
        build.mkdir(exist_ok=True)
        temporary = TemporaryDirectory(dir=build, prefix="image-test-")
        self.addCleanup(temporary.cleanup)
        self.image = Path(temporary.name) / "test.img"

    def test_gpt_and_fat32_contain_both_guest_artifacts(self):
        loader = b"MZ" + bytes(range(256)) * 7
        kernel = b"\x7fELF" + bytes(range(255, -1, -1)) * 4
        write_image(self.image, loader, kernel)
        with self.image.open("rb") as disk:
            mbr = disk.read(SECTOR)
            self.assertEqual(mbr[450], 0xEE)
            self.assertEqual(mbr[510:], b"\x55\xaa")

            def read_at(lba, length=SECTOR):
                disk.seek(lba * SECTOR)
                return disk.read(length)

            headers = []
            tables = []
            last_lba = self.image.stat().st_size // SECTOR - 1
            for current, other in ((1, last_lba), (last_lba, 1)):
                header = read_at(current)
                self.assertEqual(header[:8], b"EFI PART")
                self.assertEqual(struct.unpack_from("<QQ", header, 24), (current, other))
                size, checksum = struct.unpack_from("<II", header, 12)
                self.assertEqual(checksum, crc32(header[:16] + bytes(4) + header[20:size]))
                table_lba, count, entry_size, table_crc = struct.unpack_from("<QIII", header, 72)
                table = read_at(table_lba, count * entry_size)
                self.assertEqual(table_crc, crc32(table))
                tables.append(table)
                headers.append(header)
            self.assertEqual(tables[0], tables[1])
            self.assertEqual(headers[0][56:72], headers[1][56:72])
            self.assertEqual(UUID(bytes_le=tables[0][:16]), UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b"))
            start, end = struct.unpack_from("<QQ", tables[0], 32)

            boot = read_at(start)
            self.assertEqual(boot, read_at(start + 6))
            self.assertEqual(boot[510:], b"\x55\xaa")
            sector_size, cluster_sectors, reserved, copies = struct.unpack_from("<HBHB", boot, 11)
            volume_sectors, fat_sectors = struct.unpack_from("<II", boot, 32)
            self.assertEqual(sector_size, SECTOR)
            self.assertEqual(volume_sectors, end - start + 1)
            self.assertGreaterEqual((volume_sectors - reserved - copies * fat_sectors) // cluster_sectors, 65525)
            fat = read_at(start + reserved, fat_sectors * SECTOR)
            self.assertEqual(copies, 2)
            self.assertEqual(fat, read_at(start + reserved + fat_sectors, fat_sectors * SECTOR))
            data_start = start + reserved + copies * fat_sectors

            def read_chain(cluster):
                chunks = []
                visited = set()
                while cluster < 0x0FFFFFF8:
                    self.assertGreaterEqual(cluster, 2)
                    self.assertNotIn(cluster, visited)
                    visited.add(cluster)
                    chunks.append(read_at(data_start + (cluster - 2) * cluster_sectors, cluster_sectors * SECTOR))
                    cluster, = struct.unpack_from("<I", fat, cluster * 4)
                return b"".join(chunks)

            def lookup(directory, name):
                contents = read_chain(directory)
                for offset in range(0, len(contents), 32):
                    if contents[offset:offset + 11] == name:
                        high, = struct.unpack_from("<H", contents, offset + 20)
                        low, size = struct.unpack_from("<HI", contents, offset + 26)
                        return (high << 16) | low, size
                self.fail(f"Missing FAT entry {name!r}")

            root, = struct.unpack_from("<I", boot, 44)
            efi, _ = lookup(root, b"EFI        ")
            boot_dir, _ = lookup(efi, b"BOOT       ")
            vantheor_dir, _ = lookup(root, b"VANTHEOR   ")
            for directory, name, original in ((boot_dir, b"BOOTX64 EFI", loader),
                                               (vantheor_dir, b"KERNEL  ELF", kernel)):
                cluster, size = lookup(directory, name)
                self.assertEqual(size, len(original))
                self.assertEqual(read_chain(cluster)[:size], original)

    def test_rejected_payload_leaves_existing_image_intact(self):
        self.image.write_bytes(b"existing image")
        with self.assertRaisesRegex(ValueError, "empty or does not fit"):
            write_image(self.image, b"", None)
        self.assertEqual(self.image.read_bytes(), b"existing image")
        self.assertEqual(list(self.image.parent.iterdir()), [self.image])


if __name__ == "__main__":
    unittest.main()
