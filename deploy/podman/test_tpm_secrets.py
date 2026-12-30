import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import tpm_secrets  # noqa: E402


def has_tpm2_tools() -> bool:
    return bool(shutil.which("tpm2_create") and shutil.which("tpm2_unseal") and shutil.which("tpm2_getrandom"))


def adjacent_ports() -> tuple[int, int]:
    for _ in range(50):
        s1 = socket.socket()
        s1.bind(("127.0.0.1", 0))
        p = s1.getsockname()[1]
        try:
            s2 = socket.socket()
            s2.bind(("127.0.0.1", p + 1))
            s1.close()
            s2.close()
            return p, p + 1
        except OSError:
            s1.close()
    raise RuntimeError("no adjacent free ports")


class SwtpmFixture:
    """Runs a real TPM 2.0 emulator speaking the TPM2 protocol over its TCTI."""

    def __init__(self):
        self.dir = tempfile.mkdtemp()
        os.chmod(self.dir, 0o700)
        os.makedirs(f"{self.dir}/state")
        port, ctrl_port = adjacent_ports()
        self.port = port
        self.proc = subprocess.Popen(
            [
                "swtpm", "socket", "--tpm2",
                f"--tpmstate=dir={self.dir}/state",
                f"--ctrl=type=tcp,port={ctrl_port},bindaddr=127.0.0.1",
                f"--server=type=tcp,port={port},bindaddr=127.0.0.1",
                "--flags", "startup-clear",
                "--seccomp", "action=none",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.tcti = f"swtpm:host=127.0.0.1,port={port}"
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            probe = subprocess.run(
                ["tpm2_getrandom", "4", "--hex", "-T", self.tcti],
                capture_output=True,
            )
            if probe.returncode == 0:
                break
            if self.proc.poll() is not None:
                err = self.proc.stderr.read().decode(errors="replace")
                raise RuntimeError(f"swtpm exited early: {err[-500:]}")
            time.sleep(0.2)
        else:
            raise RuntimeError("swtpm did not become ready within 15s")

    def close(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        shutil.rmtree(self.dir, ignore_errors=True)


class TpmSecretsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if has_tpm2_tools() and shutil.which("swtpm"):
            cls.swtpm = SwtpmFixture()
        else:
            cls.swtpm = None

    @classmethod
    def tearDownClass(cls):
        if cls.swtpm is not None:
            cls.swtpm.close()

    def setUp(self):
        if self.swtpm is None:
            self.skipTest("tpm2-tools or swtpm unavailable")
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.sdir = Path(self.tmp.name) / "secrets"
        self._old_env = dict(os.environ)
        os.environ["COWABUNGA_SECRETS_DIR"] = str(self.sdir)
        os.environ["COWABUNGA_TPM_TCTI"] = self.swtpm.tcti
        self.addCleanup(self._restore_env)
        self.env_file = Path(self.tmp.name) / ".env"

    def _restore_env(self):
        os.environ.clear()
        os.environ.update(self._old_env)

    def test_tpm_status_and_roundtrip_and_tamper(self):
        ok, detail = tpm_secrets.tpm_status()
        self.assertTrue(ok, detail)

        secret = "lfai_unit_test_secret_0123456789abcdef"
        priv = tpm_secrets.seal("API_KEY", secret)
        pub = self.sdir / "API_KEY.pub"
        self.assertTrue(priv.exists() and pub.exists())
        self.assertNotIn(secret.encode(), priv.read_bytes())
        self.assertNotIn(secret.encode(), pub.read_bytes())
        self.assertEqual(oct(priv.stat().st_mode & 0o777), "0o600")
        self.assertEqual(oct(self.sdir.stat().st_mode & 0o777), "0o700")
        self.assertEqual(tpm_secrets.unseal("API_KEY").decode(), secret)
        self.assertEqual(tpm_secrets.unseal("API_KEY").decode(), secret)

        raw = bytearray(pub.read_bytes())
        raw[len(raw) // 2] ^= 0xFF
        pub.write_bytes(bytes(raw))
        with self.assertRaises(tpm_secrets.TpmSecretError):
            tpm_secrets.unseal("API_KEY")

    def test_pcr_bound_seal_rejects_wrong_pcr(self):
        tpm_secrets.seal("TURSO_AUTH_TOKEN", "token-value-abc", pcrs="7")
        self.assertEqual(tpm_secrets.unseal("TURSO_AUTH_TOKEN"), b"token-value-abc")

        # Extend PCR 7 in the emulator so PCR value changes; unseal must fail.
        subprocess.run(
            ["tpm2_pcrextend", "7:sha256=" + "00" * 32, "-T", self.swtpm.tcti],
            check=True,
            capture_output=True,
        )
        with self.assertRaises(tpm_secrets.TpmSecretError):
            tpm_secrets.unseal("TURSO_AUTH_TOKEN")

    def test_rejects_invalid_key_names_and_empty_values(self):
        for bad in ("../escape", "lower", "", "A B", "FOO;BAR"):
            with self.assertRaises(tpm_secrets.TpmSecretError):
                tpm_secrets.validate_key(bad)
        with self.assertRaises(tpm_secrets.TpmSecretError):
            tpm_secrets.seal("API_KEY", "")

    def test_import_env_real_seal_and_strips_plaintext(self):
        self.env_file.write_text(
            "API_KEY=lfai_env_secret_abcdef\n"
            "LOCAL_AUTH_USER=alice\n"
            "NON_SECRET_SETTING=http://localhost:8080\n"
        )
        sealed = tpm_secrets.import_env(self.env_file)
        self.assertEqual(sealed, ["API_KEY", "LOCAL_AUTH_USER"])
        text = self.env_file.read_text()
        self.assertNotIn("lfai_env_secret_abcdef", text)
        self.assertNotIn("alice", text)
        self.assertIn("NON_SECRET_SETTING=http://localhost:8080", text)
        self.assertEqual(tpm_secrets.unseal("API_KEY").decode(), "lfai_env_secret_abcdef")
        self.assertEqual(tpm_secrets.unseal("LOCAL_AUTH_USER").decode(), "alice")
        self.assertEqual(sorted(tpm_secrets.sealed_keys()), ["API_KEY", "LOCAL_AUTH_USER"])


if __name__ == "__main__":
    unittest.main()
