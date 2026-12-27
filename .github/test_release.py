import os
from pathlib import Path
import tempfile
import unittest

import release


class ReleaseTests(unittest.TestCase):
    def test_release_profiles(self):
        self.assertEqual(release.targets_for("fast"), ["x86_64-unknown-linux-musl"])
        self.assertCountEqual(release.targets_for("full"), [
            "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl",
            "x86_64-apple-darwin", "aarch64-apple-darwin",
        ])
        with self.assertRaises(ValueError):
            release.targets_for("typo")

    def test_dependency_changes_invalidate_cache(self):
        lock = Path("Cargo.lock").read_text()
        self.assertNotEqual(release.dependency_key(lock),
                            release.dependency_key(lock + '\n[[package]]\nname = "new-dependency"\n'))
        with self.assertRaises(ValueError):
            release.dependency_key("")

    def test_selects_highest_stable_version(self):
        tags = ["v0.1.5", "0.1.6", "0.2.0-rc.1", "1.0.0+build", "v2", "test"]
        for bump, expected in [("patch", "0.1.7"), ("minor", "0.2.0"), ("major", "1.0.0")]:
            self.assertEqual(release.next_version("0.1.4", tags, bump), expected)
        self.assertEqual(release.next_version("1.0.9", ["v1.0.10"], "patch"), "1.0.11")
        self.assertEqual(release.next_version("1.1.0", tags, "patch"), "1.1.1")

    def test_only_updates_the_package(self):
        manifest = Path("Cargo.toml")
        lock = Path("Cargo.lock")
        old = release.current()
        new = release.next_version(old, [], "patch")
        manifest_text, lock_text = manifest.read_text(), lock.read_text()
        with tempfile.TemporaryDirectory() as tmp:
            original = Path.cwd()
            try:
                os.chdir(tmp)
                manifest.write_text(manifest_text)
                lock.write_text(lock_text)
                release.prepare(new)
                self.assertEqual(release.current(), new)
                self.assertEqual(release.dependency_key(lock_text),
                                 release.dependency_key(lock.read_text()))
                self.assertEqual(lock.read_text(), lock_text.replace(
                    f'name = "ord-hosting-test"\nversion = "{old}"',
                    f'name = "ord-hosting-test"\nversion = "{new}"', 1))
                with self.assertRaises(ValueError):
                    release.prepare(new)
                lock.write_text(lock_text)
                with self.assertRaises(ValueError):
                    release.prepare(release.next_version(new, [], "major"))
                self.assertEqual(release.current(), new)
            finally:
                os.chdir(original)


if __name__ == "__main__":
    unittest.main()
