from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from tools.vmware import write_disk, write_vmx


ROOT = Path(__file__).resolve().parents[1]


class VMwareArtifactsTest(unittest.TestCase):
    def setUp(self):
        build = ROOT / "build"
        build.mkdir(exist_ok=True)
        temporary = TemporaryDirectory(dir=build, prefix="vmware-test-")
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.image = self.directory / "vantheor.img"

    def test_disk_contains_the_original_image_and_a_correct_extent(self):
        payload = b"\x91" * 512 + b"\x27" * 512
        self.image.write_bytes(payload)
        write_disk(self.directory, self.image)
        self.assertEqual((self.directory / "vantheor-flat.vmdk").read_bytes(), payload)
        self.assertEqual(self.image.read_bytes(), payload)
        descriptor = (self.directory / "vantheor.vmdk").read_text(encoding="ascii")
        self.assertIn('createType="monolithicFlat"', descriptor)
        self.assertIn('RW 2 FLAT "vantheor-flat.vmdk" 0', descriptor)

    def test_misaligned_disk_does_not_create_either_vmdk_file(self):
        self.image.write_bytes(b"partial sector")
        with self.assertRaisesRegex(ValueError, "sector-aligned"):
            write_disk(self.directory, self.image)
        self.assertEqual(list(self.directory.glob("*.vmdk")), [])

    def test_configuration_boots_efi_with_file_backed_serial(self):
        vmx = write_vmx(self.directory, "test")
        config = vmx.read_text(encoding="utf-8")
        for setting in ('firmware = "efi"', 'sata0:0.fileName = "vantheor.vmdk"',
                        'serial0.fileName = "vantheor.serial.log"', 'ethernet0.present = "FALSE"'):
            self.assertIn(setting, config)
        self.assertTrue((self.directory / "work").is_dir())
