#!/usr/bin/env node
// Loomy 2.0 login: pull the desktop session and import it into PolyGate.
//
// Loomy 2.0 keeps its model session in
//   %USERPROFILE%\.loomy\Cache\official-models\session.enc
// encrypted with Electron safeStorage. loomy-extract.js decrypts it; this tool
// then calls the PolyGate admin import endpoint
//   POST /admin/api/auth/loomy/session
// which validates the session against the live model catalogue and rotates the
// existing Loomy account (matched by userid) instead of creating a duplicate.
//
// The session value is never printed. Only userid, expiry and the resulting
// account are shown.
//
// Usage:
//   node loomy-login.js [--url http://10.0.0.1:8787] [--user admin]
//                       [--password PASS | --password-file PATH]
//                       [--session tools/polygate-session.json]
//                       [--account-file tools/loomy-account.json]
//                       [--name "Loomy ..."] [--no-extract] [--dry-run]
//
// Password precedence: --password, --password-file, POLYGATE_ADMIN_PASSWORD.
// On Windows an argument is visible in the process list; prefer the env var:
//   set POLYGATE_ADMIN_PASSWORD=...
//   tools\loomy-login.cmd
//
// A saved admin session (tools/polygate-session.json, written by
// polygate-login.js) is reused when still valid.
//
// Exit codes: 0 = imported, 1 = import rejected, 2 = configuration/login error.

'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

function arg(name, fallback) {
  const prefix = `--${name}=`;
  const inline = process.argv.find((value) => value.startsWith(prefix));
  if (inline) return inline.slice(prefix.length);
  const index = process.argv.indexOf(`--${name}`);
  if (index === -1 || index + 1 >= process.argv.length) return fallback;
  return process.argv[index + 1];
}

async function promptPassword() {
  const readline = require('node:readline');
  const { Writable } = require('node:stream');
  return new Promise((resolve) => {
    let muted = false;
    const output = new Writable({
      write(chunk, encoding, callback) {
        if (!muted) process.stdout.write(chunk, encoding);
        callback();
      },
    });
    const rl = readline.createInterface({ input: process.stdin, output, terminal: true });
    rl.question('PolyGate admin password: ', (answer) => {
      rl.close();
      process.stdout.write('\n');
      resolve(answer.trim());
    });
    muted = true;
  });
}

async function password() {
  const direct = arg('password', null);
  if (direct) return direct;
  const file = arg('password-file', null);
  if (file) {
    if (!fs.existsSync(file)) throw new Error(`password file not found: ${file}`);
    return fs.readFileSync(file, 'utf8').trim();
  }
  const env = process.env.POLYGATE_ADMIN_PASSWORD;
  if (env) return env;
  if (process.stdin.isTTY) return promptPassword();
  throw new Error('no admin password: use --password, --password-file or POLYGATE_ADMIN_PASSWORD');
}

function describe(error) {
  if (!error) return 'unknown error';
  return typeof error === 'string' ? error : `${error.code || ''} ${error.message || JSON.stringify(error)}`.trim();
}

function savedSession(file) {
  if (!fs.existsSync(file)) return null;
  try {
    const record = JSON.parse(fs.readFileSync(file, 'utf8'));
    if (!record.cookie || !record.csrf_token) return null;
    if (record.expires_at && Date.parse(record.expires_at) <= Date.now() + 60000) return null;
    return record;
  } catch {
    return null;
  }
}

async function adminSession(baseUrl, username) {
  const origin = new URL(baseUrl).origin;
  const file = arg('session', path.join(__dirname, 'polygate-session.json'));
  let saved = savedSession(file);
  if (saved && saved.url && saved.url.replace(/\/+$/, '') !== baseUrl) saved = null;
  if (saved) {
    console.log(`[i] reusing admin session from ${file}`);
    return { cookie: saved.cookie, csrf: saved.csrf_token, origin };
  }
  const response = await fetch(`${baseUrl}/admin/api/login`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Origin: origin },
    body: JSON.stringify({ username, password: await password() }),
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok || !body.csrf_token) {
    console.error(`[!] admin login failed (HTTP ${response.status}): ${describe(body.error) || 'no session'}`);
    return null;
  }
  const setCookie = response.headers.getSetCookie ? response.headers.getSetCookie() : [];
  const cookie =
    setCookie.length > 0
      ? setCookie.map((value) => value.split(';')[0]).join('; ')
      : response.headers.get('set-cookie')?.split(';')[0];
  if (!cookie) {
    console.error('[!] admin login succeeded but the server sent no session cookie');
    return null;
  }
  return { cookie, csrf: body.csrf_token, origin };
}

function extractLoomy(accountFile) {
  const script = path.join(__dirname, 'loomy-extract.js');
  if (!fs.existsSync(script)) throw new Error(`loomy-extract.js not found next to ${__filename}`);
  const temp = path.join(os.tmpdir(), `polygate-loomy-${process.pid}.json`);
  try {
    execFileSync(process.execPath, [script, '--out', temp], {
      stdio: ['ignore', 'inherit', 'inherit'],
      timeout: 60000,
    });
    return JSON.parse(fs.readFileSync(temp, 'utf8'));
  } finally {
    try {
      fs.unlinkSync(temp);
    } catch {
      /* best effort */
    }
  }
}

async function main() {
  const baseUrl = (arg('url', process.env.POLYGATE_URL || 'http://10.0.0.1:8787')).replace(/\/+$/, '');
  const username = arg('user', process.env.POLYGATE_ADMIN_USER || 'admin');
  const accountFile = arg('account-file', path.join(__dirname, 'loomy-account.json'));
  const dryRun = process.argv.includes('--dry-run');

  let account;
  if (process.argv.includes('--no-extract')) {
    if (!fs.existsSync(accountFile)) {
      console.error(`[!] account file not found: ${accountFile}`);
      return 2;
    }
    account = JSON.parse(fs.readFileSync(accountFile, 'utf8'));
  } else {
    console.log('[i] decrypting the Loomy desktop session');
    account = extractLoomy(accountFile);
  }

  if (!account || typeof account.session !== 'string' || account.session.length < 16) {
    console.error('[!] extracted record has no usable session; open Loomy and sign in first');
    return 2;
  }
  const userid = account.userid ? String(account.userid) : '';
  const expiresAt = Number.isFinite(Number(account.expires_at)) ? Number(account.expires_at) : 0;
  const leftDays = expiresAt > 0 ? Math.round((expiresAt * 1000 - Date.now()) / 86400000) : null;
  console.log(`[i] session userid=${userid || '(none)'}${expiresAt ? ` expires=${new Date(expiresAt * 1000).toISOString()} (~${leftDays}d)` : ''}`);
  if (expiresAt > 0 && expiresAt * 1000 <= Date.now()) {
    console.error('[!] this session is already expired; sign in to Loomy again');
    return 1;
  }

  if (dryRun) {
    console.log('[i] dry-run: not contacting PolyGate');
    return 0;
  }

  const session = await adminSession(baseUrl, username);
  if (!session) return 2;

  const payload = { session: account.session, userid: userid || undefined, expires_at: expiresAt || undefined };
  const name = arg('name', null);
  if (name) payload.name = name;

  const response = await fetch(`${baseUrl}/admin/api/auth/loomy/session`, {
    method: 'POST',
    headers: {
      Cookie: session.cookie,
      Origin: session.origin,
      'Content-Type': 'application/json',
      'X-CSRF-Token': session.csrf,
    },
    body: JSON.stringify(payload),
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok) {
    console.error(`[!] import failed (HTTP ${response.status}): ${describe(body.error)}`);
    return 1;
  }
  console.log(`[+] imported ${body.name || 'Loomy'} [${body.account_id || '?'}]`);
  console.log(`    external_id=${body.external_id || '?'} models=${body.models ?? '?'}`);
  if (body.expires_at) console.log(`    expires_at=${body.expires_at}`);
  if (body.restart_required) {
    console.log('[i] the gateway discovers models at startup; restart it to publish a new provider catalogue');
    console.log('    /etc/init.d/polygate restart');
  }
  return 0;
}

main().then(
  (code) => {
    // exitCode lets undici close its sockets; process.exit aborts libuv.
    process.exitCode = code;
  },
  (error) => {
    console.error(`[!] ${error && error.message ? error.message : error}`);
    process.exitCode = 2;
  },
);
