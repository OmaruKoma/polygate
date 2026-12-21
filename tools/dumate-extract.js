#!/usr/bin/env node
// Extract a DuMate (百度 qianfan-desktop / DuMate) login for PolyGate.
//
// PolyGate's DuMate provider authenticates with a `personal` gateway bearer
// (`Authorization: Bearer <uuid>`, measured ~24 h). The desktop client never writes that
// bearer to disk, but it does persist everything needed to mint it:
//
//   %APPDATA%\qianfan-desktop-app\auth.json
//     accountProfiles[]  -> per-account { bceUserId, bceAccountId, displayName,
//                            encryptedCookies }
//     activeProviderType -> "bce";  activeProfileId -> the account in use
//   %APPDATA%\qianfan-desktop-app\.cookie-key
//     32-byte AES-256-GCM key for encryptedCookies
//        = base64( iv(12) || tag(16) || ciphertext )
//
// The decrypted Cookie header authenticates the Baidu console. Swapping it at
// `GET https://console.bce.baidu.com/api/dumate/app/token/get` returns
// `{result:{token, expired_at}}` — the same bearer the client uses. Nothing is
// synthesized: a missing field is reported, never invented.
//
// Usage:
//   node dumate-extract.js [--root <qianfan-desktop-app dir>] [--profile <id|name>]
//                          [--out <file>] [--no-token] [--print]
//
// By default every logged-in profile is exported (PolyGate takes one seed per
// account). `--profile` limits it to one. `--no-token` skips the network call
// and only writes the console Cookie (useful when the console is unreachable).

'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');

const AUTH_DIR = 'qianfan-desktop-app';
const CONSOLE_TOKEN_URL = 'https://console.bce.baidu.com/api/dumate/app/token/get';
const CSRF_COOKIE = 'bce-user-info';

function fail(message) {
  console.error(`\n[x] ${message}`);
  process.exit(1);
}

function parseArgs(argv) {
  const args = { root: null, profile: null, out: null, noToken: false, print: false };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === '--root') args.root = argv[++i];
    else if (flag === '--profile') args.profile = argv[++i];
    else if (flag === '--out') args.out = argv[++i];
    else if (flag === '--no-token') args.noToken = true;
    else if (flag === '--print') args.print = true;
    else if (flag === '-h' || flag === '--help') {
      console.log(
        '用法: node dumate-extract.js [--root "<qianfan-desktop-app 目录>"] [--profile <id|显示名>] [--out <文件>] [--no-token] [--print]',
      );
      console.log('     默认导出所有已登录档案，每个账号一份种子；--profile 只导一个。');
      console.log('     --no-token 不联网，只写控制台 Cookie（控制台不可达时用）。');
      process.exit(0);
    }
  }
  return args;
}

function defaultRoot() {
  const base = process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
  return path.join(base, AUTH_DIR);
}

// The desktop client derives this once per machine
// (`device_info.node` → deriveDeviceID) and stores it under the app's data dir.
// The `gpt-*` catalogue models require it: without a real device id the gateway
// answers 400 "required headers invalid", while other models ignore it.
function readDeviceId(root) {
  const candidates = [
    path.join(root, 'qianfan_desk_xdg', 'data', 'sts', 'device_id.json'),
  ];
  for (const file of candidates) {
    try {
      const parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
      const value = String(parsed.device_id || parsed.deviceId || '').trim();
      if (value) return value;
    } catch {}
  }
  return '';
}

// auth.json layout: base64( iv(12) || tag(16) || ciphertext ), AES-256-GCM.
function decryptCookies(encrypted, keyFile) {
  const key = fs.readFileSync(keyFile);
  if (key.length !== 32) fail(`${keyFile} 不是 32 字节密钥，无法解密 DuMate Cookie`);
  const buffer = Buffer.from(encrypted, 'base64');
  if (buffer.length < 28) fail('DuMate Cookie 密文长度不足，文件可能已损坏');
  const iv = buffer.subarray(0, 12);
  const tag = buffer.subarray(12, 28);
  const ciphertext = buffer.subarray(28);
  const decipher = crypto.createDecipheriv('aes-256-gcm', key, iv);
  decipher.setAuthTag(tag);
  return JSON.parse(
    Buffer.concat([decipher.update(ciphertext), decipher.final()]).toString('utf8'),
  );
}

function cookieHeader(cookies) {
  return cookies
    .filter((cookie) => cookie && typeof cookie.name === 'string' && cookie.value)
    .map((cookie) => `${cookie.name}=${cookie.value}`)
    .join('; ');
}

function requireCsrf(header) {
  const has = header
    .split(';')
    .some((part) => part.trim().toLowerCase().startsWith(`${CSRF_COOKIE}=`));
  if (!has) {
    fail(`Cookie 里没有 ${CSRF_COOKIE}，登录态可能失效；请在 DuMate 客户端重新登录。`);
  }
}

async function mintToken(header) {
  const response = await fetch(CONSOLE_TOKEN_URL, {
    headers: {
      cookie: header,
      accept: 'application/json',
      'user-agent': 'Mozilla/5.0',
    },
  });
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`控制台换 token 失败 HTTP ${response.status}: ${text.slice(0, 160)}`);
  }
  let body;
  try {
    body = JSON.parse(text);
  } catch {
    throw new Error(`控制台返回非 JSON: ${text.slice(0, 160)}`);
  }
  const token = body?.result?.token;
  if (!token) {
    throw new Error(
      `控制台没有返回 token（code=${body?.code} message=${body?.message || ''}）；登录态可能过期`,
    );
  }
  return { token: String(token), expired_at: body.result.expired_at || null };
}

function mask(value, keep = 6) {
  if (!value) return '(空)';
  if (value.length <= keep * 2) return `${value.slice(0, keep)}…`;
  return `${value.slice(0, keep)}…${value.slice(-keep)}`;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const root = args.root || defaultRoot();
  const authPath = path.join(root, 'auth.json');
  const keyPath = path.join(root, '.cookie-key');
  if (!fs.existsSync(authPath)) fail(`找不到 ${authPath}；先在 DuMate 客户端登录一次，或用 --root 指定。`);
  if (!fs.existsSync(keyPath)) fail(`找不到 ${keyPath}；该目录不是 DuMate 的 userData，或尚未登录过。`);

  let auth;
  try {
    auth = JSON.parse(fs.readFileSync(authPath, 'utf8'));
  } catch (error) {
    fail(`${authPath} 解析失败: ${error.message}`);
  }
  const profiles = Array.isArray(auth.accountProfiles) ? auth.accountProfiles : [];
  if (!profiles.length) fail('auth.json 里没有 accountProfiles；请先在 DuMate 客户端登录。');

  const wanted = args.profile;
  const selected = wanted
    ? profiles.filter(
        (p) =>
          p.profileId === wanted ||
          p.displayName === wanted ||
          p.bceAccountId === wanted ||
          p.bceUserId === wanted,
      )
    : profiles;
  if (!selected.length) {
    fail(`没有匹配的档案 ${wanted}；可选: ${profiles.map((p) => `${p.displayName}(${p.bceAccountId})`).join(', ')}`);
  }

  const out = [];
  for (const profile of selected) {
    if (!profile.encryptedCookies) {
      console.error(`[!] ${profile.displayName}: 没有 encryptedCookies，跳过`);
      continue;
    }
    let cookies;
    try {
      cookies = decryptCookies(profile.encryptedCookies, keyPath);
    } catch (error) {
      console.error(`[!] ${profile.displayName}: 解密失败 ${error.message}，跳过`);
      continue;
    }
    const header = cookieHeader(cookies);
    if (!header) {
      console.error(`[!] ${profile.displayName}: Cookie 为空，跳过`);
      continue;
    }
    requireCsrf(header);

    let token = '';
    let expiredAt = null;
    if (!args.noToken) {
      try {
        const minted = await mintToken(header);
        token = minted.token;
        expiredAt = minted.expired_at;
      } catch (error) {
        // mintToken calls process.exit on failure; only transient fetch errors
        // reach here.
        console.error(`[!] ${profile.displayName}: 换 token 出错 ${error.message}`);
      }
    }

    const accountId = String(profile.bceAccountId || profile.bceUserId || '');
    const expiresAtSec = expiredAt ? Math.floor(Date.parse(expiredAt) / 1000) : 0;
    const name = profile.displayName ? `DuMate ${profile.displayName}` : `DuMate ${accountId.slice(-6)}`;
    // `key=value` lines: the format both `import-dumate` and the admin import
    // expect (see DumateCredential::from_seed).
    const lines = [
      '# DuMate seed (contains live credentials; do not commit, delete after import).',
      `# name=${name}${profile.profileId === auth.activeProfileId ? ' (active)' : ''}`,
    ];
    if (token) lines.push(`access_token=${token}`);
    lines.push(`account_id=${accountId}`);
    const deviceId = readDeviceId(root);
    if (deviceId) lines.push(`device_id=${deviceId}`);
    lines.push(`console_cookie=${header}`);
    if (expiresAtSec) lines.push(`expires_at=${expiresAtSec}`);
    const seed = {
      name,
      profileId: profile.profileId,
      accountId,
      hasToken: Boolean(token),
      text: `${lines.join('\n')}\n`,
    };
    out.push(seed);

    const days = expiredAt ? ((Date.parse(expiredAt) - Date.now()) / 86400000).toFixed(1) : '?';
    console.log('');
    console.log(`档案 ${profile.profileId}${profile.profileId === auth.activeProfileId ? '（当前使用）' : ''}: ${profile.displayName || '?'}`);
    console.log(`  account_id : ${accountId}`);
    if (deviceId) console.log(`  device_id  : ${mask(deviceId, 16)} (gpt-* 模型必需)`);
    console.log(`  控制台 Cookie: ${cookies.length} 个（含 ${CSRF_COOKIE}）`);
    console.log(`  bearer     : ${token ? `${mask(token, 6)}（剩 ${days} 天 / 约 18 小时）` : `(未获取；--no-token 或控制台不可达)`}`);
  }

  if (!out.length) fail('没有可导出的 DuMate 账号（所有档案都缺 Cookie）。');

  const single = args.out || (out.length === 1 ? path.join(__dirname, 'dumate-account.txt') : null);
  const written = [];
  if (single) {
    fs.writeFileSync(single, out[0].text, { encoding: 'utf8', mode: 0o600 });
    written.push(single);
  } else {
    for (const seed of out) {
      const file = path.join(__dirname, `dumate-seed-${seed.accountId.slice(-6)}.txt`);
      fs.writeFileSync(file, seed.text, { encoding: 'utf8', mode: 0o600 });
      written.push(file);
    }
  }
  console.log(`
[ok] 已写入 ${written.length} 份种子:`);
  for (const file of written) console.log(`     ${file}`);

  console.log('');
  console.log('导入:');
  console.log('  polygate import-dumate --seed-file tools/dumate-seed-<id>.txt [--name "<label>"]');
  console.log('  或管理台「账号管理 → DuMate → 导入 bearer」，把种子文件内容整体粘贴进去。');
  console.log('  bearer 约 18 小时；只要导入了 console_cookie，网关临近过期会自动用 cookie 重换（cookie 有效期很长）。');
  if (args.print) {
    console.log('\n---- 种子内容（含明文凭据）----');
    for (const seed of out) {
      console.log(`\n# ${seed.name}`);
      console.log(seed.text.trimEnd());
    }
  }
}

main().catch((error) => fail(String(error && error.stack ? error.stack : error)));
