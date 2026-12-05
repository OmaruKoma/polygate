#!/usr/bin/env node
// Log in to the PolyGate admin API and save the session for later tools.
//
// Writes tools/polygate-session.json (gitignored, mode 0600) with the
// `polygate_admin` cookie, the CSRF token and the expiry. polygate-checkin
// reuses it, so the password is entered once.
//
// Usage:
//   node polygate-login.js [--url http://10.0.0.1:8787] [--user admin]
//                          [--password PASS | --password-file PATH]
//                          [--out PATH] [--print-cookie]
//
// Password precedence: --password, --password-file, POLYGATE_ADMIN_PASSWORD.
// On Windows an argument is visible in the process list; prefer the env var:
//   set POLYGATE_ADMIN_PASSWORD=...
//   tools\polygate-login.cmd --url http://10.0.0.1:8787

'use strict';

const fs = require('node:fs');
const path = require('node:path');

function option(name) {
  const prefix = `--${name}=`;
  const inline = process.argv.find((value) => value.startsWith(prefix));
  if (inline) return inline.slice(prefix.length);
  const index = process.argv.indexOf(`--${name}`);
  if (index !== -1 && index + 1 < process.argv.length) return process.argv[index + 1];
  return null;
}

function password() {
  const direct = option('password');
  if (direct) return direct;
  const file = option('password-file');
  if (file) {
    if (!fs.existsSync(file)) throw new Error(`password file not found: ${file}`);
    return fs.readFileSync(file, 'utf8').trim();
  }
  if (process.env.POLYGATE_ADMIN_PASSWORD) return process.env.POLYGATE_ADMIN_PASSWORD;
  throw new Error('no password: use --password, --password-file or POLYGATE_ADMIN_PASSWORD');
}

function sessionCookie(headers) {
  const all = typeof headers.getSetCookie === 'function' ? headers.getSetCookie() : [];
  const joined = all.map((value) => value.split(';')[0]).join('; ');
  if (joined) return joined;
  const single = headers.get('set-cookie');
  return single ? single.split(';')[0] : '';
}

async function main() {
  const baseUrl = (option('url') || process.env.POLYGATE_URL || 'http://127.0.0.1:8787').replace(/\/+$/, '');
  const username = option('user') || process.env.POLYGATE_ADMIN_USER || 'admin';
  const outPath = option('out') || path.join(__dirname, 'polygate-session.json');
  const origin = new URL(baseUrl).origin;

  const response = await fetch(`${baseUrl}/admin/api/login`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Origin: origin },
    body: JSON.stringify({ username, password: password() }),
  });
  const body = await response.json().catch(() => ({}));
  const error = (body && body.error) || {};
  if (!response.ok || !body.csrf_token) {
    console.error(`[!] login failed (HTTP ${response.status}): ${`${error.code || ''} ${error.message || ''}`.trim()}`);
    return 2;
  }
  const cookie = sessionCookie(response.headers);
  if (!cookie) {
    console.error('[!] login succeeded but no session cookie was returned');
    return 2;
  }
  const record = {
    url: baseUrl,
    username: body.username || username,
    cookie,
    csrf_token: body.csrf_token,
    expires_at: body.expires_at || null,
    saved_at: new Date().toISOString(),
  };
  fs.writeFileSync(outPath, JSON.stringify(record, null, 2) + '\n', { mode: 0o600 });
  console.log(`[+] logged in as ${record.username}`);
  console.log(`    session saved to ${outPath}`);
  if (record.expires_at) {
    const left = Math.max(0, Math.round((Date.parse(record.expires_at) - Date.now()) / 3600000));
    console.log(`    expires ${record.expires_at} (~${left}h left)`);
  }
  if (process.argv.includes('--print-cookie')) console.log(`    cookie: ${cookie}`);
  return 0;
}

main().then(
  (code) => {
    process.exitCode = code;
  },
  (error) => {
    console.error(`[!] ${error && error.message ? error.message : error}`);
    process.exitCode = 2;
  },
);