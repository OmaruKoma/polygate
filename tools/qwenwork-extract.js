#!/usr/bin/env node
// Extract the QwenWork (千问办公) desktop OAuth pair so it can be imported into
// the PolyGate admin console (`POST /admin/api/auth/qwenwork/session`).
//
// Sources (Electron userData, normally %APPDATA%\QwenWorkCN):
//   Local State    os_crypt.encrypted_key (DPAPI-wrapped AES key)
//   auth-v2.dat    "v10" + nonce(12) + ciphertext + tag(16), AES-256-GCM
//
// The decrypted file is JSON: schemaVersion 3, `endpoints`, `token` (access
// JWT), `refreshToken` (`ory_rt_…`), `expiresAt` / `refreshTokenExpiresAt`
// (ISO-8601) and a `user` object with name / email / plan. Nothing is
// synthesized; a missing field is reported, never guessed.

const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');

function fail(message) {
  console.error(`\n[x] ${message}`);
  process.exit(1);
}

function parseArgs(argv) {
  const args = { root: null, out: null, print: false };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === '--root') args.root = argv[++i];
    else if (flag === '--out') args.out = argv[++i];
    else if (flag === '--print') args.print = true;
    else if (flag === '-h' || flag === '--help') {
      console.log('用法: node qwenwork-extract.js [--root "<QwenWork 数据目录>"] [--out <输出文件>] [--print]');
      process.exit(0);
    }
  }
  return args;
}

function defaultRoot() {
  const base = process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
  return path.join(base, 'QwenWorkCN');
}

// Chromium wraps the AES key with DPAPI; only the same Windows user can unwrap it.
function osCryptKey(localStatePath) {
  if (!fs.existsSync(localStatePath)) {
    fail(`找不到 ${localStatePath}：QwenWork 桌面端还没有登录过。`);
  }
  const state = JSON.parse(fs.readFileSync(localStatePath, 'utf8'));
  const osCrypt = state.os_crypt || {};
  if (!osCrypt.encrypted_key) {
    fail('Local State 里没有 os_crypt.encrypted_key，这个客户端可能没有启用加密存储。');
  }
  const wrapped = Buffer.from(osCrypt.encrypted_key, 'base64');
  if (wrapped.subarray(0, 5).toString('latin1') !== 'DPAPI') {
    fail('os_crypt.encrypted_key 不是 DPAPI 格式，当前只支持 Windows DPAPI。');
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
    fail(`DPAPI 解包失败（需要与 QwenWork 同一个 Windows 账号）: ${String(error.stderr || error.message).trim()}`);
  }
  const key = Buffer.from(out.trim(), 'base64');
  if (key.length !== 32) fail(`存储密钥长度异常: ${key.length}`);
  return key;
}

// v10 = "v10" + nonce(12) + ciphertext + tag(16); AES-256-GCM keyed by DPAPI.
function decryptV10(key, file) {
  const buf = fs.readFileSync(file);
  const version = buf.subarray(0, 3).toString('latin1');
  if (version !== 'v10') fail(`不支持的密文版本 "${version}"（只支持 v10）。`);
  const nonce = buf.subarray(3, 15);
  const tag = buf.subarray(buf.length - 16);
  const body = buf.subarray(15, buf.length - 16);
  const decipher = crypto.createDecipheriv('aes-256-gcm', key, nonce);
  decipher.setAuthTag(tag);
  try {
    return Buffer.concat([decipher.update(body), decipher.final()]).toString('utf8');
  } catch {
    fail('AES-GCM 解密失败：密文可能被截断，或属于另一个 Windows 用户。');
  }
}

function unixSeconds(iso) {
  if (!iso) return null;
  const millis = Date.parse(iso);
  return Number.isFinite(millis) ? Math.floor(millis / 1000) : null;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const root = args.root || defaultRoot();
  const authFile = path.join(root, 'auth-v2.dat');
  if (!fs.existsSync(authFile)) {
    fail(`找不到 ${authFile}；如果 QwenWork 装在其他位置，用 --root 指定其数据目录。`);
  }

  const key = osCryptKey(path.join(root, 'Local State'));
  const plain = decryptV10(key, authFile);
  let auth;
  try {
    auth = JSON.parse(plain);
  } catch (error) {
    fail(`解密结果不是 JSON（客户端版本可能换了格式）: ${error.message}`);
  }

  const accessToken = String(auth.token || '').trim();
  const refreshToken = String(auth.refreshToken || '').trim();
  if (!accessToken || !refreshToken) {
    fail('auth-v2.dat 里没有 token / refreshToken，请先在客户端里正常登录一次。');
  }
  const expiresAt = unixSeconds(auth.expiresAt);
  const refreshExpiresAt = unixSeconds(auth.refreshTokenExpiresAt);
  const user = auth.user || {};

  const result = {
    access_token: accessToken,
    refresh_token: refreshToken,
    expires_at: expiresAt,
    refresh_expires_at: refreshExpiresAt,
    user: {
      id: user.id || null,
      name: user.name || null,
      email: user.email || null,
      plan: user.planName || null,
    },
    endpoints: auth.endpoints || null,
    login_method: auth.loginMethod || null,
  };

  if (args.print) {
    console.log(JSON.stringify(result, null, 2));
  } else {
    const target = args.out || 'qwenwork-account.json';
    fs.writeFileSync(target, `${JSON.stringify(result, null, 2)}\n`);
    console.log(`[ok] 已写入 ${path.resolve(target)}`);
    console.log(`     账号: ${result.user.name || '?'} (${result.user.email || '?'}) · ${result.user.plan || '?'}`);
    if (expiresAt) {
      console.log(`     访问令牌到期: ${new Date(expiresAt * 1000).toLocaleString('zh-CN', { hour12: false })}`);
    }
    if (refreshExpiresAt) {
      console.log(`     刷新令牌到期: ${new Date(refreshExpiresAt * 1000).toLocaleString('zh-CN', { hour12: false })}`);
    }
    console.log('     把 access_token / refresh_token / expires_at 填进 PolyGate 管理台「添加账号 → QwenWork」。');
  }
}

main();
