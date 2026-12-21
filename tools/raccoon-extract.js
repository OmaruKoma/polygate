#!/usr/bin/env node
// Extract the SenseTime Raccoon (商汤小浣熊 desktop) login token so it can be
// imported into PolyGate's admin console (Accounts -> Raccoon -> 导入 token).
//
// Where the token lives (both read from disk, nothing is synthesized):
//   1. %USERPROFILE%\.office-raccoon\agent\config\auth.json
//      The desktop client writes the SSO session there in plain text
//      (`access_token`, ~30 days). This is the primary source and needs no
//      decryption.
//   2. <user-data>\Network\Cookies (Electron/Chromium cookie DB)
//      The web layer also keeps it as a cookie whose name ends in `xhx_token`.
//      Values are `v10` (DPAPI-wrapped AES-256-GCM); the DB is locked while the
//      client runs, so it is read from a copy after the client is closed.
//
// Usage:
//   node raccoon-extract.js [--root <profile dir>] [--out <file>] [--print] [--kill]
//
// --kill closes 商汤小浣熊.exe first (only needed for the cookie fallback).
// Requires Node 22.5+ (node:sqlite) for the cookie fallback; auth.json alone
// works on any Node 18+.

'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');

const CLIENT_EXE = '商汤小浣熊.exe';
const TOKEN_COOKIE = /(^|_)xhx_token$/i;

function parseArgs(argv) {
  const args = { root: null, out: null, print: false, kill: false, auth: null, userData: null };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === '--root') args.root = argv[++i];
    else if (flag === '--out') args.out = argv[++i];
    else if (flag === '--auth') args.auth = argv[++i];
    else if (flag === '--user-data') args.userData = argv[++i];
    else if (flag === '--print') args.print = true;
    else if (flag === '--kill') args.kill = true;
    else if (flag === '-h' || flag === '--help') {
      console.log(
        '用法: node raccoon-extract.js [--root "<.office-raccoon 目录>"] [--out <输出文件>] [--print] [--kill]',
      );
      process.exit(0);
    }
  }
  return args;
}

function fail(message) {
  console.error(`\n[x] ${message}`);
  process.exit(1);
}

function sleep(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function decodeJwt(token) {
  const parts = token.split('.');
  if (parts.length !== 3) return null;
  try {
    const padded = parts[1].replace(/-/g, '+').replace(/_/g, '/');
    return JSON.parse(Buffer.from(padded, 'base64').toString('utf8'));
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// Source 1: the client's own auth.json
// ---------------------------------------------------------------------------

function readAuthFile(authPath) {
  if (!authPath || !fs.existsSync(authPath)) return null;
  let raw;
  try {
    raw = JSON.parse(fs.readFileSync(authPath, 'utf8'));
  } catch {
    return null;
  }
  const token = raw.access_token || raw.token || raw.auth_token || '';
  if (typeof token !== 'string' || !token.trim()) return null;
  return {
    token: token.trim(),
    refresh_token: raw.refresh_token || '',
    office_identity: raw.office_identity || '',
    office_org_name: raw.office_org_name || '',
    source: 'auth.json',
    auth_path: authPath,
  };
}

// ---------------------------------------------------------------------------
// Source 2: the Chromium cookie DB (v10 / DPAPI)
// ---------------------------------------------------------------------------

function closeClient() {
  try {
    execFileSync('taskkill', ['/F', '/IM', CLIENT_EXE], { stdio: 'ignore', windowsHide: true });
  } catch {
    // Not running, or already gone.
  }
  sleep(2500);
}

function copyDatabase(src, dst, kill) {
  for (let attempt = 0; ; attempt += 1) {
    try {
      fs.copyFileSync(src, dst);
      return true;
    } catch (error) {
      if (error.code !== 'EBUSY') throw error;
      if (attempt === 0 && kill) {
        console.log('Cookies 库被占用，正在关闭小浣熊…');
        closeClient();
        continue;
      }
      if (attempt >= 2) return false;
      sleep(600);
    }
  }
}

function osCryptKey(localStatePath) {
  const state = JSON.parse(fs.readFileSync(localStatePath, 'utf8'));
  const osCrypt = state.os_crypt || {};
  if (!osCrypt.encrypted_key) fail('Local State 里没有 os_crypt.encrypted_key。');
  const wrapped = Buffer.from(osCrypt.encrypted_key, 'base64');
  if (wrapped.subarray(0, 5).toString('latin1') !== 'DPAPI') {
    fail('os_crypt.encrypted_key 不是 DPAPI 格式，当前只支持 Windows。');
  }
  const blob = wrapped.subarray(5).toString('base64');
  const script =
    'Add-Type -AssemblyName System.Security; ' +
    `$b=[Convert]::FromBase64String('${blob}'); ` +
    "$p=[Security.Cryptography.ProtectedData]::Unprotect($b,$null,'CurrentUser'); " +
    '[Convert]::ToBase64String($p)';
  let out;
  try {
    out = execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', script], {
      encoding: 'utf8',
      windowsHide: true,
    });
  } catch (error) {
    fail(`DPAPI 解包失败（需要与客户端同一个 Windows 账号）: ${String(error.stderr || error.message).trim()}`);
  }
  const key = Buffer.from(out.trim(), 'base64');
  if (key.length !== 32) fail(`Cookie 密钥长度异常: ${key.length}`);
  return key;
}

function decryptCookie(key, hostKey, raw) {
  const buf = Buffer.from(raw);
  const version = buf.subarray(0, 3).toString('latin1');
  if (version === 'v20') return { error: 'v20 app-bound 加密，本脚本不支持' };
  if (version !== 'v10') return { value: null };
  const nonce = buf.subarray(3, 15);
  const tag = buf.subarray(buf.length - 16);
  const body = buf.subarray(15, buf.length - 16);
  const decipher = crypto.createDecipheriv('aes-256-gcm', key, nonce);
  decipher.setAuthTag(tag);
  let plain;
  try {
    plain = Buffer.concat([decipher.update(body), decipher.final()]);
  } catch {
    return { value: null };
  }
  const prefix = crypto.createHash('sha256').update(hostKey).digest();
  if (plain.length > 32 && plain.subarray(0, 32).equals(prefix)) plain = plain.subarray(32);
  return { value: plain.toString('utf8') };
}

function readCookieToken(userData, kill) {
  const dbPath = path.join(userData, 'Network', 'Cookies');
  const statePath = path.join(userData, 'Local State');
  if (!fs.existsSync(dbPath) || !fs.existsSync(statePath)) return null;
  const { DatabaseSync } = require('node:sqlite');
  const copy = path.join(os.tmpdir(), `polygate-raccoon-cookies-${process.pid}.db`);
  if (!copyDatabase(dbPath, copy, kill)) {
    fail(
      'Cookies 库正被小浣熊独占，读不到。\n' +
        '    请在托盘退出小浣熊再重跑；或者加 --kill 让脚本替你关掉它。',
    );
  }
  let rows;
  try {
    const db = new DatabaseSync(copy);
    rows = db
      .prepare('select host_key, name, encrypted_value, value from cookies')
      .all();
    db.close();
  } finally {
    fs.rmSync(copy, { force: true });
  }
  if (!rows.some((row) => TOKEN_COOKIE.test(row.name))) return null;
  const key = osCryptKey(statePath);
  const hits = [];
  for (const row of rows) {
    if (!TOKEN_COOKIE.test(row.name)) continue;
    let value = row.value;
    if ((!value || value.length === 0) && row.encrypted_value && row.encrypted_value.length) {
      const decoded = decryptCookie(key, row.host_key, row.encrypted_value);
      if (decoded.error) fail(`Cookie ${row.name}: ${decoded.error}；请改用 DevTools 方式。`);
      value = decoded.value;
    }
    if (!value) continue;
    hits.push({ name: row.name, host: row.host_key, token: value });
  }
  if (!hits.length) return null;
  // Prefer a well-formed JWT; otherwise the longest value.
  hits.sort((a, b) => {
    const aw = decodeJwt(a.token) ? 1 : 0;
    const bw = decodeJwt(b.token) ? 1 : 0;
    if (aw !== bw) return bw - aw;
    return b.token.length - a.token.length;
  });
  return {
    token: hits[0].token,
    source: `cookie ${hits[0].name} @ ${hits[0].host}`,
  };
}

// Read the device this session is actually bound to. A synthesized device id
// (anything not equal to this) presents as "a bound device with a foreign
// session" and trips risk code 200109, so the gateway must send the real one.
async function fetchBoundDevice(token) {
  try {
    const response = await fetch('https://xiaohuanxiong.com/api/web/auth/v1/user_info', {
      headers: {
        authorization: `Bearer ${token}`,
        accept: 'application/json',
        'user-agent': 'AsyncOpenAI/Python 2.8.0',
      },
    });
    if (!response.ok) return {};
    const body = await response.json();
    const td = body?.data?.trusted_device || {};
    return { device_id: td.device_id || '', session_id: td.session_id || '' };
  } catch {
    return {};
  }
}

function mask(value, keep = 8) {
  if (!value) return '(空)';
  if (value.length <= keep * 2) return `${value.slice(0, keep)}…`;
  return `${value.slice(0, keep)}…${value.slice(-keep)}`;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const root = args.root || path.join(os.homedir(), '.office-raccoon');
  const authPath = args.auth || path.join(root, 'agent', 'config', 'auth.json');
  const userData = args.userData || path.join(root, 'user-data');

  let found = readAuthFile(authPath);
  if (!found) {
    if (Number(process.versions.node.split('.')[0]) < 22) {
      fail('auth.json 不存在；Cookie 兜底需要 Node 22.5+（node:sqlite）。');
    }
    console.log(`auth.json 没有可用 token，尝试从 Cookie 库读取…`);
    found = readCookieToken(userData, args.kill);
  }
  if (!found) {
    fail(
      `找不到小浣熊登录令牌。\n` +
        `    已查: ${authPath}\n` +
        `    以及: ${path.join(userData, 'Network', 'Cookies')}\n\n` +
        `    先在客户端登录一次，然后任选一种方式：\n` +
        `    A. 重跑本脚本（客户端开着也能读到 auth.json）\n` +
        `    B. 网页 https://xiaohuanxiong.com 登录后，F12 → Application → Cookies\n` +
        `       → https://xiaohuanxiong.com，复制 xhx_token 的值（eyJ 开头）\n` +
        `       （或 Application → Local Storage 里 electron_xhx_token 的值）\n` +
        `    把值直接贴进管理台「Raccoon → 导入 token」，或先存为 raccoon-account.json 再 import-raccoon。`,
    );
  }

  const bound = found.token ? await fetchBoundDevice(found.token) : {};
  const claims = decodeJwt(found.token);
  const uid = claims?.sub || '';
  const exp = Number(claims?.exp || 0);
  const daysLeft = exp ? Math.round(((exp * 1000 - Date.now()) / 86400000) * 10) / 10 : null;

  // Informational only: PolyGate derives its own device id from uid.
  let clientDeviceId = '';
  try {
    const identity = path.join(
      process.env.APPDATA || '',
      'office-raccoon',
      'desktop-device-identity.json',
    );
    if (fs.existsSync(identity)) {
      clientDeviceId = JSON.parse(fs.readFileSync(identity, 'utf8')).clientDeviceId || '';
    }
  } catch {
    // Best effort.
  }

  const payload = {
    token: found.token,
    device_id: bound.device_id || '',
    session_id: bound.session_id || '',
    uid,
    expires_at: exp,
    office_identity: found.office_identity || '',
    refresh_token: found.refresh_token || '',
    device_id_client: clientDeviceId,
    source: found.source,
    name: uid ? `Raccoon ${uid.slice(-6)}` : 'Raccoon',
  };
  const outPath = args.out || path.join(__dirname, 'raccoon-account.json');
  fs.writeFileSync(outPath, `${JSON.stringify(payload, null, 2)}\n`, 'utf8');

  console.log(`来源: ${found.source}`);
  console.log(`uid : ${uid || '(JWT 里没有 sub)'}`);
  console.log(`exp : ${exp ? new Date(exp * 1000).toISOString() : '(未知)'}${daysLeft !== null ? `（剩余 ${daysLeft} 天）` : ''}`);
  console.log(`token: ${mask(found.token, 16)}`);
  if (bound.device_id) {
    console.log(`绑定设备: ${bound.device_id}${bound.session_id ? `（会话 ${bound.session_id.slice(0, 18)}…）` : ''}`);
  } else {
    console.log('[!] 未能读出绑定设备；网关会用按 uid 派生的设备 id，可能被判为非官方客户端（200109）。');
  }
  if (claims && claims.iss && !String(claims.iss).includes('xiaohuanxiong')) {
    console.log(`[!] JWT iss = ${claims.iss}，不是小浣熊签发的令牌。`);
  }
  if (clientDeviceId) console.log(`客户端设备 id: ${clientDeviceId}（本机 uuid，参考用）`);
  if (args.print) {
    console.log('---- 直接粘贴用（含明文凭据）----');
    console.log(found.token);
  }
  console.log(`\n[ok] 已写入 ${outPath}`);
  if (uid) {
    console.log('     再执行: polygate import-raccoon --seed-file raccoon-account.json');
    console.log('     或者管理台 → 账号管理 → Raccoon → 导入 token，粘贴上面 token。');
  } else {
    console.log('     管理台 → 账号管理 → Raccoon → 导入 token，粘贴上面 token（或整段 Cookie 也可以）。');
  }
  if (!uid) console.log('[!] JWT 没有 sub，管理台导入时建议手填 uid，否则每次导入会新建账号。');
}

main().catch((error) => fail(String(error && error.stack ? error.stack : error)));
