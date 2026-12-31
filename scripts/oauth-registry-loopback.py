import argparse
import queue
import socket
import ssl
import subprocess
import threading
from pathlib import Path
from urllib.parse import parse_qs


def read_request(stream):
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = stream.recv(1024)
        assert chunk, "closed before request headers"
        data += chunk
        assert len(data) < 8192, "fixture request too large"
    headers, body = data.split(b"\r\n\r\n", 1)
    lines = headers.decode("ascii").split("\r\n")
    assert lines[0] == "POST /revoke HTTP/1.1", lines[0]
    names = {}
    for line in lines[1:]:
        key, value = line.split(":", 1)
        key = key.lower()
        assert key not in names, f"duplicate header {key}"
        names[key] = value.strip()
    assert "authorization" not in names
    assert names["content-type"].startswith("application/x-www-form-urlencoded")
    length = int(names["content-length"])
    assert 0 < length <= 4096
    while len(body) < length:
        chunk = stream.recv(1024)
        assert chunk, "closed before request body"
        body += chunk
    assert len(body) == length
    assert parse_qs(body.decode("ascii"), strict_parsing=True) == {
        "token": ["synthetic-fixture-token"],
        "token_type_hint": ["refresh_token"],
        "client_id": ["fixture-client"],
    }


def run_probe(binary, ca, cert, key, mode, success, label):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(cert, key)
    context.set_alpn_protocols(["http/1.1"])
    results = queue.Queue()
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(6)
        address = listener.getsockname()

        def serve():
            try:
                connection, _ = listener.accept()
                with connection:
                    connection.settimeout(5)
                    try:
                        tls = context.wrap_socket(connection, server_side=True)
                    except ssl.SSLError as error:
                        print("Fixture TLS rejection", label, error.reason, flush=True)
                        results.put("handshake-rejected")
                        return
                    with tls:
                        print("Fixture TLS accepted", label, tls.version(), tls.selected_alpn_protocol(), flush=True)
                        # hyper-rustls H1-only leaves ALPN empty; require actual H1 request below.
                        assert tls.selected_alpn_protocol() in (None, "http/1.1")
                        read_request(tls)
                        tls.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                                    b"Content-Length: 2\r\nConnection: close\r\n\r\n{}")
                        results.put("request-observed")
            except BaseException as error:
                results.put(error)

        worker = threading.Thread(target=serve, daemon=True)
        worker.start()
        completed = subprocess.run(
            [str(binary), f"https://{address[0]}:{address[1]}",
             str(ca) if mode == "explicit" else "default",
             "success" if success else "reject"],
            check=False, timeout=12,
        )
        worker.join(8)
        assert not worker.is_alive(), "fixture did not terminate"
        observed = results.get_nowait()
        if isinstance(observed, BaseException):
            raise observed
        assert observed == ("request-observed" if success else "handshake-rejected"), (label, observed)
        completed.check_returncode()
        print("PASS", label, observed, flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("phase", choices=["before", "after"])
    parser.add_argument("cli", type=Path)
    parser.add_argument("lean", type=Path)
    parser.add_argument("fixtures", type=Path)
    args = parser.parse_args()
    ca = args.fixtures / "ca.crt"
    good = args.fixtures / "good.crt"
    bad = args.fixtures / "bad.crt"
    good_key = args.fixtures / "good.key"
    bad_key = args.fixtures / "bad.key"
    if args.phase == "before":
        run_probe(args.cli, ca, good, good_key, "default", False, "CLI unknown CA")
        run_probe(args.lean, ca, good, good_key, "default", False, "lean unknown CA")
        run_probe(args.lean, ca, good, good_key, "explicit", True, "lean explicit CA")
        run_probe(args.lean, ca, bad, bad_key, "explicit", False, "lean wrong SAN")
    else:
        run_probe(args.cli, ca, good, good_key, "default", True, "CLI native CA")
        run_probe(args.lean, ca, good, good_key, "default", False, "lean remains WebPKI-only")
        run_probe(args.cli, ca, bad, bad_key, "default", False, "CLI wrong SAN")


if __name__ == "__main__":
    main()
