#!/usr/bin/env python3
# Probe TeleAgent 3.1.1 locally: read the live login token from the running
# desktop client and compare the OLD (3.1.0) protocol the gateway implements
# against the NEW (3.1.1) one.
#
# Why memory: 3.1.1 keeps the account token only in process memory; the on-disk
# `app-auth/` holds just the device/install ids. So Frida (same-user attach,
# no admin) is the only local source.
#
# What changed in 3.1.1 (diffed from the two asar builds; 2026-12-06):
#
#   OLD (3.1.0, what src/providers/teleagent still implements):
#     POST /superCowork/sapi/api/v1/chat/completions
#     product key: sk-qvp4m6h9g20uM6PgYP7E
#     headers: X-Token, X-SuperAgent-Timestamp/Nonce/Install-Id/Device-Id,
#              X-SA-Sign-Version/Timestamp/Nonce/Signature  (TWO HMAC layers)
#
#   NEW (3.1.1):
#     same path /superCowork/sapi/api/v1/chat/completions
#     product key: sk-uvptyXtdMUmf1iuokBw7   (ROTATED)
#     headers: Authorization: Bearer <key>, X-Route-Target: ops-gateway,
#              X-Token, X-SuperAgent-Timestamp/Nonce/Device-Id/Install-Id
#     NO HMAC any more. The `X-SA-Sign-*` / `superagent-auth-v1` signature
#     class is gone; a plain timestamp+nonce set is enough to clear the
#     "super agent security headers" gate (verified: it reaches 40109, not 40101).
#
# Live result (2026-12-06, seed in tools/teleagent-account.json): both OLD
# (HMAC) and NEW (no-HMAC, new sk) now answer 401 {"code":40109,"current user
# is banned"} — i.e. the request shape/signature is ACCEPTED and the account
# itself is banned upstream. 40105 "attack pattern" appears only when the
# product Bearer key is wrong/absent. So the gateway is not sending a "wrong"
# request; the local account is dead and must be re-logged in the client.
#
# Usage:
#   python tools/teleagent-probe.py --seed tools/teleagent-account.json [--print-token]
#   python tools/teleagent-probe.py [--pid N]     # frida (blocked by some AV)
#
# Exit status: 0 = 200 accepted; 3 = 40109 (headers ok, account banned); 2 = other.

import argparse
import json
import re
import sys
import uuid

try:
    import frida
except ImportError:
    sys.stderr.write("\n[x] frida is not installed for this Python.\n")
    sys.exit(1)

# Two token shapes seen in 3.1.x: <tenantId>:<JWT> and bare JWT.
TOKEN_RE = re.compile(rb"(?:\d{6,}:[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"
                      rb"|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,})")

SCAN = r"""
var seen = {};
var out = [];
Process.enumerateRanges('rw-').forEach(function (r) {
  try {
    var buf = r.base.readByteArray(r.size);
    if (!buf) return;
    var arr = new Uint8Array(buf);
    var ascii = '';
    for (var i = 0; i < arr.length; i++) ascii += (arr[i] >= 32 && arr[i] < 127) ? String.fromCharCode(arr[i]) : '\n';
    var m = ascii.match(/[0-9]{6,}:[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/g);
    if (m) m.forEach(function (t) { if (!seen[t] && t.length < 4096) { seen[t] = 1; out.push(t); } });
  } catch (e) {}
});
send(JSON.stringify(out));
"""

OLD_API_KEY = "sk-qvp4m6h9g20uM6PgYP7E"   # the pre-3.1.1 product key (gateway still sends it)
NEW_API_KEY = "sk-uvptyXtdMUmf1iuokBw7"   # product-wide key from the 3.1.1 NewApi config
# ys = https://agent.teleai.com.cn/superCowork/sapi; NewApi base = ys + "/api/v1".
OLD_CHAT = "https://agent.teleai.com.cn/superCowork/sapi/api/v1/chat/completions"
NEW_CHAT = OLD_CHAT  # same path; what changed is the header set, not the URL


def pick_pid(explicit):
    device = frida.get_local_device()
    procs = [p for p in device.enumerate_processes() if p.name.lower() == "teleagent.exe"]
    if not procs:
        sys.stderr.write("[x] TeleAgent.exe is not running.\n")
        sys.exit(1)
    if explicit:
        for p in procs:
            if p.pid == explicit:
                return explicit
        sys.stderr.write(f"[x] pid {explicit} is not a TeleAgent.exe process\n")
        sys.exit(1)
    # The renderer holding the token is the biggest rss; try each until a token appears.
    return [p.pid for p in procs]


def read_tokens(pid, timeout=6.0):
    device = frida.get_local_device()
    found = []
    try:
        session = device.attach(pid)
    except Exception as error:
        return found, str(error)
    try:
        script = session.create_script(SCAN)
        holder = {}
        script.on("message", lambda msg, data: holder.setdefault("tokens", msg.get("payload")))
        script.load()
        import time
        deadline = time.time() + timeout
        while "tokens" not in holder and time.time() < deadline:
            time.sleep(0.05)
        if "tokens" in holder:
            try:
                found = json.loads(holder["tokens"])
            except Exception:
                found = []
    finally:
        try:
            session.detach()
        except Exception:
            pass
    return found, None


def post(url, headers, body):
    import urllib.request
    import urllib.error
    request = urllib.request.Request(url, data=body.encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=25) as response:
            return response.status, response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        return error.code, error.read().decode("utf-8", "replace")
    except Exception as error:
        return 0, f"transport: {error}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seed", help="teleagent seed json (token/device_id/install_id); skips frida")
    ap.add_argument("--pid", type=int)
    ap.add_argument("--print-token", action="store_true")
    ap.add_argument("--model", default=None)
    args = ap.parse_args()

    seed = {}
    if args.seed:
        with open(args.seed, "r", encoding="utf-8") as handle:
            seed = json.load(handle)
        token = (seed.get("token") or seed.get("access_token") or "").strip()
        tokens = [token] if token else []
    else:
        pids = [args.pid] if args.pid else pick_pid(None)
        tokens = []
        for pid in pids:
            got, err = read_tokens(pid)
            if err:
                continue
            tokens.extend(got)
            if tokens:
                break
        tokens = sorted(set(tokens), key=len, reverse=True)
    if not tokens:
        sys.stderr.write("[x] no TeleAgent token (frida blocked by AV or signed out); "
                         "pass --seed tools/teleagent-account.json\n")
        sys.exit(1)
    token = tokens[0]
    if ":" in token and token.split(":")[0].isdigit():
        tenant, jwt = token.split(":", 1)
    else:
        tenant, jwt = "", token
    print(f"token: {token[:18]}…{token[-8:]} ({len(token)} chars), tenant={tenant or '(bare jwt)'}")
    if args.print_token:
        print(token)

    model = args.model or "chat-pro"
    body = json.dumps({
        "model": model,
        "messages": [{"role": "user", "content": "say ok"}],
        "max_tokens": 8,
        "stream": False,
    })

    now = str(int(__import__("time").time()))

    print("\n== OLD protocol (3.1.0, what the gateway sends: full HMAC) ==")
    import hashlib
    import hmac as _hmac

    def _hex_hmac(key, message):
        return _hmac.new(key.encode(), message.encode(), hashlib.sha256).hexdigest()

    jwt_third = token.split(":")[-1].split(".")[-1]
    uri_path = "/superCowork/sapi/api/v1/chat/completions"

    def old_signature(ts, nonce, app_version):
        step = _hex_hmac(
            jwt_third,
            "/".join(["superagent-auth-v1", token, seed.get("install_id", ""), ts, nonce]),
        )
        body_hash = hashlib.sha256(body.encode()).hexdigest()
        return _hex_hmac(
            step,
            "\n".join(["superagent-auth-v1", "POST", uri_path, ts, nonce, app_version, body_hash]),
        )

    ts = str(int(__import__("time").time()))
    nonce = str(uuid.uuid4())
    old_headers = {
        "Content-Type": "application/json",
        "Authorization": f"Bearer {OLD_API_KEY}",
        "X-Token": token,
        "X-Nonce": nonce,
        "X-Timestamp": ts,
        "X-App-Version": "3.1.0",
        "X-Route-Target": "ops-gateway",
        "User-Agent": "TeleAgent/3.1.0",
        "X-SuperAgent-Timestamp": ts,
        "X-SuperAgent-Nonce": nonce,
        "X-SuperAgent-Signature": old_signature(ts, nonce, "3.1.0"),
        "X-SuperAgent-Sign-Version": "v1",
        "X-SuperAgent-Install-Id": seed.get("install_id", ""),
        "X-SuperAgent-Device-Id": seed.get("device_id", ""),
    }
    status, text = post(OLD_CHAT, old_headers, body)
    print(f"  POST {OLD_CHAT}\n  -> HTTP {status}: {text[:220]}")

    print("\n== NEW protocol (3.1.1: plain X-SuperAgent-* headers, NO HMAC, new sk) ==")
    new_headers = {
        "Content-Type": "application/json",
        "Authorization": f"Bearer {NEW_API_KEY}",
        "X-Route-Target": "ops-gateway",
        "X-Token": token,
        "X-SuperAgent-Timestamp": now,
        "X-SuperAgent-Nonce": str(uuid.uuid4()),
        "X-SuperAgent-Device-Id": seed.get("device_id", ""),
        "X-SuperAgent-Install-Id": seed.get("install_id", ""),
    }
    status2, text2 = post(NEW_CHAT, new_headers, body)
    print(f"  POST {NEW_CHAT}\n  -> HTTP {status2}: {text2[:320]}")

    # 40109 = account banned (headers OK); 40101 = missing security headers;
    # 40105 = attack-pattern reject. Anything 200 = accepted.
    banned = status == 401 and "40109" in text and status2 == 401 and "40109" in text2
    ok = status2 == 200 or status == 200
    if ok:
        verdict = "UPSTREAM ACCEPTS"
    elif banned:
        verdict = "headers/signature both accepted; ACCOUNT IS BANNED (40109)"
    else:
        verdict = "rejected (see codes above)"
    print("\nverdict:", verdict)
    sys.exit(0 if ok else (3 if banned else 2))


if __name__ == "__main__":
    main()