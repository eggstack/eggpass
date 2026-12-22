"""Staging-only synthetic OAuth exchange against the disposable IPv4 TLS fixture."""
import contextlib
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

client, binary = map(lambda p: str(Path(p).resolve()), sys.argv[1:])
print("localhost resolution:", socket.getaddrinfo("localhost", 0, type=socket.SOCK_STREAM), flush=True)

@contextlib.contextmanager
def peer(mode, san):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        logs = root / "peer.log"
        with logs.open("w") as log:
            proc = subprocess.Popen([binary, temp, mode, san], stdout=log, stderr=log)
            try:
                deadline = time.monotonic() + 10
                while not (root / "port").exists():
                    assert proc.poll() is None and time.monotonic() < deadline, logs.read_text()
                    time.sleep(0.05)
                yield root, logs, int((root / "port").read_text())
            except Exception:
                print(logs.read_text(), flush=True)
                raise
            finally:
                proc.terminate()
                proc.wait(timeout=5)

for mode, trust, san, success, expected in [
    ("mixed", True, "ip", True, "X25519MLKEM768"),
    ("classical", True, "ip", True, "X25519"),
    ("hybrid", False, "ip", False, None),
    ("hybrid", True, "wrong", False, None),
]:
    with peer(mode, san) as (root, logs, port):
        args = [client, f"https://127.0.0.1:{port}", str(root / "ca.pem") if trust else "-", "success" if success else "failure"]
        subprocess.run(args, check=True, timeout=20)
        observed = [line for line in logs.read_text().splitlines() if line.startswith("group=")]
        assert observed == ([f"group={expected}"] if success else []), observed
        print(f"{mode}/{san}/trusted={trust}: {observed or 'no accepted handshake'}", flush=True)
