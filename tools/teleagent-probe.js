#!/usr/bin/env node
// Capture the TeleAgent "ban on model use" transition with a FRESH account.
//
// For each requested owner (or the newest token.json by default) it:
//   1. decrypts the owner token (Electron safeStorage / OSCrypt v10, DPAPI key),
//   2. reads metadata  (GET  /sapi/user/portal/companyStore/userCenter),
//   3. issues ONE signed chat completion (POST /sapi/api/v1/chat/completions),
//   4. reads metadata again.
// The printed before/after shows whether a previously-good account flips to
// `40109 current user is banned` the moment it calls the model.
//
// Token on disk:
//   %USERPROFILE%\.local\share\TeleAgent\users\<owner>\app-auth\token.json
//   { version:1, encryptedToken: base64( OSCrypt-v10 ) }
// OSCrypt key: Local State.os_crypt.encrypted_key = "DPAPI"+blob -> AES-256 key.
// Plaintext token is `<tenant>:<JWT>`; userId is the JWT `userId` claim.
//
// Usage:
//   node tools/teleagent-probe.js --list                # show owners + token age
//   node tools/teleagent-probe.js --owner v1_public_... # probe that owner
//   node tools/teleagent-probe.js                       # newest owner
//   node tools/teleagent-probe.js --owner X --no-chat    # metadata only
//   node tools/teleagent-probe.js --owner X --print-token
//
// Exit: 0 = chat accepted (200); 3 = chat 40109 (banned); 2 = other reject.

'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');

const PRODUCT_KEY = 'sk-uvptyXtdMUmf1iuokBw7'; // 3.1.1+ product key
const BASE = 'https://agent.teleai.com.cn';
const CHAT_PATH = '/superCowork/sapi/api/v1/chat/completions';
const USER_CENTER = '/superCowork/sapi/user/portal/companyStore/userCenter';
const MODEL_OPTIONS = '/superCowork/sapi/api/v1/model-options?language=zh-CN';
const APP_VERSION = '3.2.0-rc.3';
const OS_VERSION = '10.0.26300';
const DATA = path.join(os.homedir(), '.local', 'share', 'TeleAgent');

function parseArgs(argv) {
  const args = { owner: null, tokenFile: null, print: false, model: 'chat-pro', noChat: false, list: false };
  for (let i = 0; i < argv.length; i += 1) {
    const f = argv[i];
    if (f === '--owner') args.owner = argv[++i];
    else if (f === '--token-file') args.tokenFile = argv[++i];
    else if (f === '--model') args.model = argv[++i];
    else if (f === '--print-token') args.print = true;
    else if (f === '--no-chat') args.noChat = true;
    else if (f === '--list') args.list = true;
    else if (f === '-h' || f === '--help') {
      console.log('用法: node teleagent-probe.js [--list] [--owner <ownerDir>] [--token-file <path>] [--model chat-pro] [--no-chat] [--print-token]');
      process.exit(0);
    }
  }
  return args;
}
function fail(m) { console.error(`\n[x] ${m}`); process.exit(1); }

function owners() {
  const base = path.join(DATA, 'users');
  const out = [];
  if (!fs.existsSync(base)) return out;
  for (const owner of fs.readdirSync(base)) {
    const file = path.join(base, owner, 'app-auth', 'token.json');
    const exists = fs.existsSync(file);
    let at = 0;
    if (exists) { try { at = fs.statSync(file).mtimeMs; } catch {} }
    out.push({ owner, file, exists, at });
  }
  return out.sort((a, b) => b.at - a.at);
}

function dpapiUnprotect(b64) {
  const script =
    'Add-Type -AssemblyName System.Security; ' +
    `$b=[Convert]::FromBase64String('${b64}'); ` +
    "$p=[Security.Cryptography.ProtectedData]::Unprotect($b,$null,'CurrentUser'); " +
    '[Convert]::ToBase64String($p)';
  return Buffer.from(
    execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', script], {
      encoding: 'utf8', windowsHide: true,
    }).trim(),
    'base64',
  );
}

function oscryptKey() {
  const state = JSON.parse(fs.readFileSync(path.join(DATA, 'Local State'), 'utf8'));
  const wrapped = Buffer.from((state.os_crypt || {}).encrypted_key || '', 'base64');
  if (wrapped.subarray(0, 5).toString('latin1') !== 'DPAPI') fail('encrypted_key not DPAPI');
  const key = dpapiUnprotect(wrapped.subarray(5).toString('base64'));
  if (key.length !== 32) fail(`key length ${key.length}`);
  return key;
}

function decryptToken(file, key) {
  const raw = JSON.parse(fs.readFileSync(file, 'utf8'));
  const blob = raw.encryptedToken || raw.token || '';
  if (!blob) fail(`${file} has no encryptedToken`);
  const buf = Buffer.from(blob, 'base64');
  if (buf.subarray(0, 3).toString('latin1') !== 'v10') fail('token blob is not v10');
  const d = crypto.createDecipheriv('aes-256-gcm', key, buf.subarray(3, 15));
  d.setAuthTag(buf.subarray(buf.length - 16));
  return Buffer.concat([d.update(buf.subarray(15, buf.length - 16)), d.final()]).toString().trim();
}

function jwtClaims(token) {
  const jwt = token.includes(':') ? token.split(':')[1] : token;
  const p = jwt.split('.')[1];
  try { return JSON.parse(Buffer.from(p.replace(/-/g, '+').replace(/_/g, '/'), 'base64').toString('utf8')); }
  catch { return {}; }
}

function deviceIds(owner) {
  // The client writes device/install ids under app-auth (root or per-owner).
  for (const dir of [path.join(DATA, 'users', owner, 'app-auth'), path.join(DATA, 'app-auth')]) {
    const f = path.join(dir, 'device-meta.json');
    if (fs.existsSync(f)) {
      try { const m = JSON.parse(fs.readFileSync(f, 'utf8')); return { device: m.deviceId || '', install: m.installId || '' }; } catch {}
    }
  }
  return { device: '', install: '' };
}

function hexHmac(key, msg) { return crypto.createHmac('sha256', key).update(msg).digest('hex'); }

async function get(url, headers) {
  const r = await fetch(url, { headers });
  return { status: r.status, text: await r.text() };
}
async function post(url, headers, body) {
  const r = await fetch(url, { method: 'POST', headers, body });
  return { status: r.status, text: await r.text() };
}

// Exactly the GET header set the official client sends (trace sessions 38/41/45):
// x-nonce/x-timestamp/x-token/x-superagent-device-id/x-os-type/x-runtime-env/
// x-app-version + browser-ish UA; NO bearer, NO x-platform/x-arch/x-source.
function metaHeaders(token, uid, ts, nonce, device) {
  return {
    accept: '*/*',
    'content-type': 'application/json',
    'user-agent': `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) TeleAgent/${APP_VERSION}`,
    'x-nonce': nonce,
    'x-channel-id': '',
    'x-timestamp': ts,
    'x-token': token,
    'x-superagent-device-id': device || '',
    'x-os-type': 'Windows',
    'x-runtime-env': '',
    'x-app-version': APP_VERSION,
    'accept-language': 'en-US',
  };
}

async function probe(owner, file, key, args) {
  const token = decryptToken(file, key);
  const claims = jwtClaims(token);
  const uid = String(claims.userId || claims.sub || '');
  const tenant = token.split(':')[0];
  const { device, install } = deviceIds(owner);
  console.log(`\n##### owner=${owner}`);
  console.log(`  token : ${token.slice(0, 16)}… (${token.length}) tenant=${tenant} uid=${uid || '?'}`);
  console.log(`  exp   : ${claims.exp ? new Date(claims.exp * 1000).toISOString() : '?'}${claims.exp && Date.now() / 1000 > claims.exp ? '  <EXPIRED>' : ''}`);
  console.log(`  device: ${device || '?'} install: ${install || '?'}`);
  if (args.print) console.log(`  full  : ${token}`);

  const ts0 = String(Math.floor(Date.now() / 1000));
  console.log('\n  [1] metadata BEFORE chat');
  const m1 = await get(BASE + USER_CENTER, metaHeaders(token, uid, ts0, crypto.randomUUID(), device));
  console.log(`      userCenter     HTTP ${m1.status}: ${m1.text.slice(0, 120)}`);
  const mo = await get(BASE + MODEL_OPTIONS, metaHeaders(token, uid, ts0, crypto.randomUUID(), device));
  console.log(`      model-options  HTTP ${mo.status}: ${mo.text.slice(0, 90)}`);

  if (args.noChat) {
    console.log('\n  (--no-chat: skipping model call)');
    return { ok: false, banned: false, skipped: true };
  }

  const body = JSON.stringify({ model: args.model, messages: [{ role: 'user', content: 'say ok' }], max_tokens: 8, stream: false });
  const ts = String(Math.floor(Date.now() / 1000));
  const nonce = crypto.randomUUID();
  const step = hexHmac(token.split(':').pop().split('.').pop(), ['superagent-auth-v1', token, install, ts, nonce].join('/'));
  const bh = crypto.createHash('sha256').update(body).digest('hex');
  const sig = hexHmac(step, ['superagent-auth-v1', 'POST', CHAT_PATH, ts, nonce, APP_VERSION, bh].join('\n'));
  // Exactly the header set the official 3.2.0-rc.3 client sends on chat
  // (Charles session 120). Correlation ids are fresh per request; the signature
  // covers method/uri/ts/nonce/appVersion/bodyHash (verified byte-identical).
  const sessionId = `ses_${crypto.randomBytes(16).toString('base64url')}`;
  const requestId = crypto.randomUUID();
  const chatHeaders = {
    accept: 'text/event-stream',
    'cache-control': 'no-cache',
    'connection': 'keep-alive',
    'content-type': 'application/json',
    authorization: `Bearer ${PRODUCT_KEY}`,
    'user-agent': 'super-agent/1.0',
    'x-app-version': APP_VERSION,
    'x-device-os': 'Windows',
    'x-device-os-version': OS_VERSION,
    'x-message-id': `msg_${requestId}`,
    'x-request-id': requestId,
    'x-route-target': 'ops-gateway',
    'x-session-id': sessionId,
    'x-superagent-device-id': device,
    'x-superagent-install-id': install,
    'x-superagent-nonce': nonce,
    'x-superagent-sign-version': 'v1',
    'x-superagent-signature': sig,
    'x-superagent-timestamp': ts,
    'x-teleai-client-type': 'desktop',
    'x-teleai-query-id': `q_${requestId}`,
    'x-teleai-root-session-id': sessionId,
    'x-teleai-run-unit-type': 'agent_loop',
    'x-teleai-upstream-request-id': crypto.randomUUID(),
    'x-token': token,
  };

  console.log('\n  [2] FIRST chat completion (the model call)');
  const c = await post(BASE + CHAT_PATH, chatHeaders, body);
  console.log(`      chat           HTTP ${c.status}: ${c.text.slice(0, 200)}`);

  console.log('\n  [3] metadata AFTER chat');
  const ts2 = String(Math.floor(Date.now() / 1000));
  const m2 = await get(BASE + USER_CENTER, metaHeaders(token, uid, ts2, crypto.randomUUID(), device));
  console.log(`      userCenter     HTTP ${m2.status}: ${m2.text.slice(0, 120)}`);

  const ok = c.status === 200;
  const banned = /40109|banned/.test(c.text);
  const metaBefore = m1.status === 200;
  const metaAfter = m2.status === 200;
  console.log('\n  => verdict:', ok
    ? 'CHAT ACCEPTED'
    : banned
      ? `BANNED on model call (before=${metaBefore ? 'meta 200' : 'meta ' + m1.status}, after=${metaAfter ? 'meta 200' : 'meta ' + m2.status})`
      : 'rejected (see codes)');
  return { ok, banned };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));

  if (args.list) {
    const list = owners();
    if (!list.length) fail('no owners under ' + path.join(DATA, 'users'));
    console.log('owners (newest first):');
    for (const o of list) {
      console.log(`  ${o.owner}  ${o.exists ? 'token ' + new Date(o.at).toISOString() : '(no token.json)'}`);
    }
    return;
  }

  const key = oscryptKey();
  const targets = [];
  if (args.tokenFile) {
    targets.push({ owner: '(file)', file: args.tokenFile });
  } else if (args.owner) {
    const entry = owners().find((o) => o.owner === args.owner || o.owner.includes(args.owner));
    if (!entry) fail(`owner ${args.owner} not found; try --list`);
    if (!entry.exists) fail(`${entry.owner} has no token.json (log that account in first)`);
    targets.push(entry);
  } else {
    const entry = owners().find((o) => o.exists);
    if (!entry) fail('no token.json found; log an account in, then retry');
    targets.push(entry);
  }

  let anyOk = false;
  let anyBanned = false;
  for (const t of targets) {
    const r = await probe(t.owner, t.file, key, args);
    anyOk = anyOk || r.ok;
    anyBanned = anyBanned || r.banned;
  }
  process.exit(anyOk ? 0 : anyBanned ? 3 : 2);
}

main().catch((e) => fail(String(e && e.stack ? e.stack : e)));