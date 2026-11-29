import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location('check_bundle', Path(__file__).with_name('check_bundle.py'))
check_bundle = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_bundle)


class BundleSeparationTests(unittest.TestCase):
    def test_normal_bundle_allows_shared_runtimes_and_documentation(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for name in ('rustdesk.exe', 'librustdesk.dll', 'msvcp140.dll',
                         'Qt5Core.dll', 'GameViewer-integration.md'):
                (root / name).write_bytes(b'ordinary fixture')
            self.assertEqual(check_bundle.check_bundle(root), [])

    def test_vendor_files_and_directories_are_rejected_case_insensitively(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'drivers').mkdir()
            (root / 'drivers' / 'UUYCInput.SYS').write_bytes(b'driver fixture')
            (root / 'gAmEvIeWeRServer.ExE').write_bytes(b'executable fixture')
            (root / 'GameViewerBinary').mkdir()
            paths = {path for path, reason in check_bundle.check_bundle(root)}
            self.assertEqual(paths, {str(Path('drivers') / 'UUYCInput.SYS'),
                                     'gAmEvIeWeRServer.ExE', 'GameViewerBinary'})

    def test_known_component_is_rejected_after_renaming(self):
        data = b'known external component fixture'
        fingerprint = hashlib.sha256(data).hexdigest()
        with tempfile.TemporaryDirectory() as folder:
            (Path(folder) / 'innocent.bin').write_bytes(data)
            with patch.dict(check_bundle.KNOWN_HASHES, {fingerprint: 'vendor/fixture.exe'}, clear=True):
                violations = check_bundle.check_bundle(folder)
            self.assertEqual(len(violations), 1)
            self.assertEqual(violations[0][0], 'innocent.bin')
            self.assertIn('vendor/fixture.exe', violations[0][1])


if __name__ == '__main__':
    unittest.main()
