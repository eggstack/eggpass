"""Staging-only synthetic OAuth exchange against a frozen local TLS peer."""
import contextlib
from pathlib import Path
import subprocess
import sys
import tempfile
import time

client, binary = map(lambda p: str(Path(p).resolve()), sys.argv[1:])

@contextlib.contextmanager
def peer(mode):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        logs = root / "peer.log"
        with logs.open("w") as log:
            proc = subprocess.Popen([binary, temp, mode], stdout=log, stderr=log)
            try:
                deadline = time.monotonic() + 10
                while not (root / "port").exists():
                    assert proc.poll() is None and time.monotonic() < deadline, logs.read_text()
                    time.sleep(0.05)
                yield root, logs, int((root / "port").read_text())
            finally:
                proc.terminate()
                proc.wait(timeout=5)

for mode, trust, name, success, expected in [
    ("mixed", True, "localhost", True, "X25519MLKEM768"),
    ("classical", True, "localhost", True, "X25519"),
    ("hybrid", False, "localhost", False, None),
    ("hybrid", True, "127.0.0.1", False, None),
]:
    with peer(mode) as (root, logs, port):
        args = [client, f"https://{name}:{port}", str(root / "ca.pem") if trust else "-", "success" if success else "failure"]
        subprocess.run(args, check=True, timeout=20)
        observed = [line for line in logs.read_text().splitlines() if line.startswith("group=")]
        assert observed == ([f"group={expected}"] if success else []), observed
        print(f"{mode}/{name}/trusted={trust}: {observed or 'no accepted handshake'}", flush=True)
