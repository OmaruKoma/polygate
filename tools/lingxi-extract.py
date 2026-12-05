#!/usr/bin/env python3
# Extract a Lingxi (灵犀AI助手) access/refresh chain ("seed") from the running
# desktop client so it can be imported into PolyGate:
#
#   polygate import-lingxi --seed-file <path> [--name "<label>"]
#
# Why memory, not disk: the client keeps the chain only in memory. The on-disk
# store (`~/.lingxi/accounts/*/account.db`) is SQLCipher encrypted with a key
# that is never written to disk (the worker receives it over stdin). So the only
# local source of a usable chain is the access process's memory, read with
# Frida (same-user attach; no admin needed).
#
# Single-chain reality: every refresh rotates BOTH tokens and invalidates the
# old pair at once. The desktop client and PolyGate therefore cannot both own the
# chain. This tool is a TRANSFER: by default it refreshes once (`--rotate`) to
# hand PolyGate a clean, currently-valid pair with real expiries, which means the
# desktop's copy stops working for agent/worker use afterwards (normal GUI chat
# over the web session is unaffected). Use `--no-rotate` to only read and pair
# what is in memory without rotating (best effort; expiries come back unknown).
#
# Multi-account: the desktop client is single-account at a time. To move several
# accounts into PolyGate, repeat per account:
#   1. log the client into account A, run this tool -> seed A;
#   2. `polygate import-lingxi --seed-file seedA.txt --name A`;
#   3. log the client into account B (this mints B's chain), run this tool -> seed B;
#   4. import B.
# PolyGate then holds both accounts with independent chains; each rotates on its
# own and neither depends on the client staying logged in.
#
# Nothing is fabricated: a missing or dead token is reported, not invented.

import argparse
import json
import os
import re
import sys
import time

try:
    import frida
except ImportError:
    sys.stderr.write(
        "\n[x] frida is not installed for this Python. Install it with:\n"
        "    python -m pip install frida\n"
    )
    sys.exit(1)

BASE = "https://ai.soho.komect.com"
GW_PATH = "/ai/llm/gw/v1"
REFRESH_URL = BASE + "/ai/llm/agent/user/agentRefreshToken"
USERINFO_URL = BASE + "/ai/llm/agent/user/getUserInfo"
BALANCE_URL = BASE + "/ai/llm/agent/user/getTokenBalance"
TOKEN_RE = re.compile(r"v2_agent_[0-9a-fA-F-]{36}")
PROCESS_HINTS = ("lingxi-agent-access", "lingxi-assistant", "lingxi-agent-worker")

SCAN_SCRIPT = r"""
var PREFIX = '76 32 5f 61 67 65 6e 74 5f'; // "v2_agent_"
var seen = {};
Process.enumerateRanges('rw-').forEach(function (r) {
  try {
    var hits = Memory.scanSync(r.base, r.size, PREFIX);
    hits.forEach(function (m) {
      try {
        var s = m.address.readUtf8String(80);
        if (s) seen[s] = true;
      } catch (e) {}
    });
  } catch (e) {}
});
send(Object.keys(seen));
"""


def fail(msg):
    sys.stderr.write("\n[x] %s\n" % msg)
    sys.exit(1)


def http_json(url, body, token=None, timeout=25):
    import urllib.request

    data = json.dumps(body).encode()
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(url, data=data, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.load(resp)
    except urllib.error.HTTPError as exc:
        try:
            return exc.code, json.loads(exc.read().decode("utf-8", "replace"))
        except Exception:
            return exc.code, {"code": -1, "message": "HTTP %s" % exc.code}
    except Exception as exc:  # network
        return 0, {"code": -1, "message": "%s: %s" % (type(exc).__name__, exc)}


def scan_process(pid):
    session = frida.get_local_device().attach(pid)
    try:
        script = session.create_script(SCAN_SCRIPT)
        out = []
        script.on("message", lambda message, data: out.append(message))
        script.load()
        strings = out[0].get("payload", []) if out else []
        tokens = set()
        for text in strings:
            tokens.update(TOKEN_RE.findall(text))
        return tokens
    finally:
        session.detach()


def collect_tokens(explicit_pid=None):
    device = frida.get_local_device()
    if explicit_pid is not None:
        targets = [(explicit_pid, "pid %d" % explicit_pid)]
    else:
        targets = [
            (p.pid, p.name)
            for p in device.enumerate_processes()
            if any(h in p.name.lower() for h in PROCESS_HINTS)
        ]
    if not targets:
        fail(
            "no Lingxi client process found; start the desktop client and sign in, "
            "then run again (or pass --pid)"
        )
    tokens = set()
    for pid, name in targets:
        try:
            found = scan_process(pid)
            sys.stderr.write("[*] %s (pid %d): %d candidate(s)\n" % (name, pid, len(found)))
            tokens.update(found)
        except Exception as exc:
            sys.stderr.write("[!] %s (pid %d): %s\n" % (name, pid, exc))
    return sorted(tokens)


def classify_access(token):
    """Read-only probe: does this token work as an access token?"""
    status, body = http_json(USERINFO_URL, {}, token)
    code = body.get("code")
    if status == 200 and code == 0:
        data = body.get("data") or {}
        phone = data.get("phone") or data.get("userPhone") or data.get("mobile") or ""
        credit = data.get("compute_credit")
        return True, phone, credit
    return False, None, None


def rotate(token):
    """Try agentRefreshToken; on success returns a fresh (access, refresh, exp...)."""
    status, body = http_json(REFRESH_URL, {"refresh_token": token})
    code = body.get("code")
    if status == 200 and code == 0:
        data = body.get("data") or {}
        access = data.get("access_token")
        refresh = data.get("refresh_token")
        if access and refresh:
            return {
                "access_token": access,
                "refresh_token": refresh,
                "access_expires_at": int(data.get("access_token_expires_at") or 0),
                "refresh_expires_at": int(data.get("refresh_token_expires_at") or 0),
            }
    return None


def balance(token):
    status, body = http_json(BALANCE_URL, {}, token)
    if status == 200 and body.get("code") == 0:
        return (body.get("data") or {}).get("compute_credit")
    return None


def fmt_time(epoch):
    if not epoch:
        return "unknown"
    return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(epoch))


def render_seed(pair, account):
    lines = [
        "LINGXI SEED v3 - exported by tools/lingxi-extract.py",
        "account=%s" % (account or ""),
        "source=desktop client memory (agent access instance with model channel)",
        "access_token=%s" % pair["access_token"],
        "access_expires_at=%s" % pair["access_expires_at"],
        "refresh_token=%s" % pair["refresh_token"],
        "refresh_expires_at=%s" % pair["refresh_expires_at"],
        "gw_base=%s%s" % (BASE, GW_PATH),
        "note=import with: polygate import-lingxi --seed-file <this file>",
    ]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(
        description="Extract a Lingxi access/refresh seed from the running client (via Frida)."
    )
    parser.add_argument("--out", help="seed file to write (default tools/lingxi-seed.txt)")
    parser.add_argument("--pid", type=int, help="scan this PID only")
    parser.add_argument(
        "--no-rotate",
        action="store_true",
        help="only read/pair in memory; do not refresh (expiries become unknown)",
    )
    parser.add_argument(
        "--print", dest="print_tokens", action="store_true",
        help="also print the tokens to stdout (default: redacted)",
    )
    args = parser.parse_args()

    tokens = collect_tokens(args.pid)
    if not tokens:
        fail(
            "no v2_agent tokens found in memory. Make sure the client is signed in "
            "and has opened a chat / finished logging in, then retry."
        )
    sys.stderr.write("[*] %d unique token(s) in memory\n" % len(tokens))

    if not args.no_rotate:
        # Transfer mode: refresh the live refresh token -> clean pair + expiries.
        for token in tokens:
            pair = rotate(token)
            if pair is None:
                continue
            ok, phone, credit = classify_access(pair["access_token"])
            if not ok:
                # Rotated but the new access does not answer: still hand it over.
                phone, credit = "", None
            seed = render_seed(pair, phone)
            break
        else:
            fail(
                "none of the tokens in memory refresh successfully (they are dead or "
                "not refresh tokens). Sign the desktop client in again, then rerun."
            )
    else:
        # Read-only mode: find the access token, pair with the remaining candidate.
        access = None
        phone = ""
        credit = None
        for token in tokens:
            ok, token_phone, token_credit = classify_access(token)
            if ok:
                access = token
                phone = token_phone or ""
                credit = token_credit
                break
        if access is None:
            fail(
                "no live access token found (all candidates are expired). Sign the "
                "desktop client in again, then rerun."
            )
        others = [t for t in tokens if t != access]
        if len(others) != 1:
            fail(
                "ambiguous pairing: need exactly one refresh candidate, found %d. "
                "Signed-in client should hold one pair; log out other accounts or use "
                "--rotate." % len(others)
            )
        seed = render_seed(
            {
                "access_token": access,
                "refresh_token": others[0],
                "access_expires_at": 0,
                "refresh_expires_at": 0,
            },
            phone,
        )

    out_path = args.out or os.path.join(os.path.dirname(os.path.abspath(__file__)), "lingxi-seed.txt")
    with open(out_path, "w", encoding="utf-8") as handle:
        handle.write(seed)
    try:
        os.chmod(out_path, 0o600)
    except Exception:
        pass

    print("[+] seed written to %s" % out_path)
    print("    account : %s" % (phone or "(unknown)"))
    if not args.no_rotate:
        print("    access  : valid until %s" % fmt_time(pair["access_expires_at"]))
        print("    refresh : valid until %s" % fmt_time(pair["refresh_expires_at"]))
    if credit is not None:
        print("    credits : %s" % credit)
    print("    note    : this transfer rotated the chain; desktop agent/worker use of")
    print("              this account stops working until you log in again.")
    if args.print_tokens:
        print("\n" + seed)


if __name__ == "__main__":
    main()
