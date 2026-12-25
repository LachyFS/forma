"""Release validation must fail before incomplete or mis-versioned publication."""
import importlib.util
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


def script(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release = script("release")
sign_updates = script("sign-updates")
package_update = script("package-update")
notices = script("notices")


def assets(directory):
    for platform, extension in release.PLATFORMS.items():
        (directory / f"Supersolid-v1.2.3-{platform}.{extension}").write_bytes(b"abc")
        name = f"Supersolid-v1.2.3-{platform}-full.nupkg"
        (directory / name).write_bytes(b"abc")
        payload = {"schema": 1, "repository": "lachyfs/forma", "platform": platform,
                   "channel": "stable", "version": "1.2.3", "asset": {
                       "FileName": name, "Version": "1.2.3", "PackageId": "Forma", "Type": "Full",
                       "Size": 3, "SHA256": hashlib.sha256(b"abc").hexdigest()}}
        (directory / f"update-{platform}.payload.json").write_text(json.dumps(payload))


class ReleaseTests(unittest.TestCase):
    def test_version_and_prerelease(self):
        manifest = {"workspace": {"package": {"version": "1.2.3"}}}
        self.assertFalse(release.validate("v1.2.3", manifest))
        for stage in ("alpha", "beta", "rc"):
            self.assertTrue(release.validate(f"v1.2.3-{stage}.1", manifest))
        for tag in ("1.2.3", "v1.2", "v01.2.3", "v1.2.3-rc.01", "v1.2.4", "v1.2.3\n", "v1.2.3-other"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                release.validate(tag, manifest)

    def test_notes_must_name_the_version_being_released(self):
        release.check_notes("v0.3.0", "Supersolid 0.3.0 adds fillets:\n\n- Fillets\n")
        release.check_notes("v0.3.0-rc.1", "Supersolid 0.3.0 adds fillets.")
        release.check_notes("v0.3.0", "Everything in Supersolid 0.3.0.\n")
        for notes in ("", "Supersolid 0.2.3 improves navigation:\n\n- Newer than 0.3.0\n",
                      "Supersolid 0.3.01", "Supersolid 10.3.0", "Supersolid 0.3.0.1"):
            with self.subTest(notes=notes), self.assertRaises(ValueError):
                release.check_notes("v0.3.0", notes)

    def test_the_repository_is_ready_for_a_manual_run_of_the_workflow(self):
        with (SCRIPTS.parent / "Cargo.toml").open("rb") as source:
            version = release.tomllib.load(source)["workspace"]["package"]["version"]
        result = subprocess.run([sys.executable, "scripts/release.py", f"v{version}"],
                                cwd=SCRIPTS.parent, check=True, capture_output=True, text=True)
        self.assertEqual(result.stdout, "prerelease=false\n")

    def test_a_backport_does_not_become_the_latest_release(self):
        published = ["v0.3.4", "v0.4.0", "v0.5.0-rc.1", "nightly"]
        self.assertFalse(release.is_latest("v0.3.5", published))
        self.assertTrue(release.is_latest("v0.4.1", published))
        self.assertTrue(release.is_latest("v0.10.0", published))
        self.assertFalse(release.is_latest("v0.5.0-rc.2", published))
        self.assertTrue(release.is_latest("v0.1.0", []))
        with tempfile.TemporaryDirectory() as temporary:
            listed = Path(temporary) / "published.txt"
            listed.write_text("\n".join(published))
            for tag, answer in (("v0.3.5", "false\n"), ("v0.4.1", "true\n")):
                result = subprocess.run([sys.executable, "scripts/release.py", tag, "--latest-among", str(listed)],
                                        cwd=SCRIPTS.parent, check=True, capture_output=True, text=True)
                self.assertEqual(result.stdout, answer)

    @unittest.skipIf(os.name == "nt", "the stand-in packager is a script")
    def test_packages_keep_the_identity_installed_copies_accept(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            packager = root / "vpk"
            packager.write_text(f"""#!{sys.executable}
import json, sys
from pathlib import Path
option = lambda name: sys.argv[sys.argv.index(name) + 1]
output = Path(option("--outputDir"))
(output / "new-full.nupkg").write_bytes(b"abc")
(output / "Supersolid.AppImage").write_bytes(b"abc")
asset = {{"PackageId": option("--packId"), "Version": option("--packVersion"), "Type": "Full", "FileName": "new-full.nupkg"}}
(output / f"releases.{{option('--channel')}}.json").write_text(json.dumps({{"Assets": [asset]}}))
""")
            packager.chmod(0o755)
            package_update.package("v1.2.3", "linux-x86_64", root, root / "dist", vpk=str(packager))
            payload = json.loads((root / "dist/update-linux-x86_64.payload.json").read_text())
        # Releases since 0.2.1 refuse an update that says anything else.
        self.assertEqual(payload["asset"]["PackageId"], "Forma")
        self.assertEqual(payload["repository"], "lachyfs/forma")

    def test_packages_carry_the_third_party_notices(self):
        listed = {str(path) for path in notices.files()}
        text = (SCRIPTS.parent / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        for licence in ("assets/fonts/LICENSE-Inter.txt", "assets/fonts/LICENSE-DejaVu.txt", "assets/icons/LICENSE-lucide.txt"):
            self.assertIn(licence, listed)
            self.assertIn(licence, text)
        for platform in release.PLATFORMS:
            with self.subTest(platform=platform), tempfile.TemporaryDirectory() as temporary:
                package = Path(temporary)
                with self.assertRaises(ValueError):
                    notices.check(platform, package)
                notices.install(notices.folder(platform, package))
                notices.check(platform, package)
                (notices.folder(platform, package) / "assets/icons/LICENSE-lucide.txt").unlink()
                with self.assertRaises(ValueError):
                    notices.check(platform, package)

    def test_complete_asset_manifest_and_hashes(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            with self.assertRaises(ValueError):
                release.checksums(directory, "v1.2.3", unsigned=True)
            assets(directory)
            release.checksums(directory, "v1.2.3", unsigned=True)
            lines = (directory / "SHA256SUMS").read_text().splitlines()
            self.assertEqual(len(lines), 12)
            self.assertEqual(sum(line.startswith("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  ") for line in lines), 8)
            release.checksums(directory, "v1.2.3", unsigned=True)  # Safe to regenerate.
            extra = directory / "unexpected.zip"
            extra.write_bytes(b"abc")
            with self.assertRaises(ValueError):
                release.checksums(directory, "v1.2.3", unsigned=True)
            extra.unlink()
            next(directory.glob("*.zip")).write_bytes(b"")
            with self.assertRaises(ValueError):
                release.checksums(directory, "v1.2.3", unsigned=True)

    def test_sign_verify_and_reject_modified_release(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) / "dist"
            directory.mkdir()
            assets(directory)
            key = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
            key_path = Path(temporary) / "key.pem"
            key_path.write_bytes(key)
            public = subprocess.check_output(["openssl", "pkey", "-in", str(key_path), "-pubout", "-outform", "DER"])
            public = base64.b64encode(public[-32:]).decode()
            sign_updates.sign(directory, key.decode(), public)
            release.checksums(directory, "v1.2.3", public_key=public)
            package = next(directory.glob("*-full.nupkg"))
            package.write_bytes(b"abd")
            with self.assertRaises(ValueError):
                release.checksums(directory, "v1.2.3", public_key=public)
            package.write_bytes(b"abc")
            manifest = next(directory.glob("update-*.json"))
            envelope = json.loads(manifest.read_text())
            envelope["signature"] = base64.b64encode(bytes(64)).decode()
            manifest.write_text(json.dumps(envelope))
            with self.assertRaises(subprocess.CalledProcessError):
                release.checksums(directory, "v1.2.3", public_key=public)

    def test_signer_refuses_wrong_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            key = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
            with self.assertRaises(ValueError):
                sign_updates.sign(Path(temporary), key.decode(), base64.b64encode(bytes(32)).decode())


if __name__ == "__main__":
    unittest.main()
