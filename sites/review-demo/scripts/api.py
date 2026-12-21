"""Calls the demo computer's API: POST <CODEG_DEMO_URL>/api/<command>.

    CODEG_DEMO_URL=https://… CODEG_DEMO_TOKEN=… python3 -I api.py <command> ['<json body>']

Proxies come from the usual environment variables (HTTPS_PROXY).
"""
import json
import os
import ssl
import sys
import urllib.error
import urllib.request

BASE = os.environ["CODEG_DEMO_URL"].rstrip("/") + "/api/"
TOKEN = os.environ["CODEG_DEMO_TOKEN"]
# python.org builds on macOS ship without the system's certificates.
_CAFILE = "/etc/ssl/cert.pem" if os.path.exists("/etc/ssl/cert.pem") else None
_OPENER = urllib.request.build_opener(
    urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=_CAFILE))
)


def call(cmd, body=None):
    req = urllib.request.Request(
        BASE + cmd,
        data=json.dumps(body or {}).encode(),
        headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"},
    )
    try:
        with _OPENER.open(req, timeout=60) as r:
            text = r.read().decode()
            return json.loads(text) if text else None
    except urllib.error.HTTPError as e:
        raise SystemExit(f"{cmd}: HTTP {e.code} {e.read().decode()[:400]}")


if __name__ == "__main__":
    body = json.loads(sys.argv[2]) if len(sys.argv) > 2 else {}
    print(json.dumps(call(sys.argv[1], body), ensure_ascii=False))
