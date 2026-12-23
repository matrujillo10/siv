"""Verifies that vendorized copies of sdk/python modules match byte-for-byte."""

from pathlib import Path
import unittest


REPO_ROOT = Path(__file__).resolve().parents[2]
SDK_DIR = REPO_ROOT / "sdk" / "python"

VENDORIZED_COPIES = [
    (
        SDK_DIR / "siv_extractor.py",
        REPO_ROOT / "examples/no-io-in-tx/extractors/python-transactions/src/siv_extractor.py",
    ),
    (
        SDK_DIR / "siv_extractor.py",
        REPO_ROOT / "examples/golden-set/extractors/topology-json-extractor/src/siv_extractor.py",
    ),
]


class TestVendorizedSdkParity(unittest.TestCase):
    def test_vendorized_copies_match_sdk_exactly(self) -> None:
        for src, copy in VENDORIZED_COPIES:
            with self.subTest(copy=str(copy.relative_to(REPO_ROOT))):
                self.assertTrue(src.is_file(), f"Missing canonical SDK file: {src}")
                self.assertTrue(copy.is_file(), f"Missing vendorized SDK copy: {copy}")
                self.assertEqual(
                    src.read_bytes(),
                    copy.read_bytes(),
                    f"Vendorized SDK copy drifted from canonical {src.name}: {copy}",
                )


if __name__ == "__main__":
    unittest.main()
