#!/usr/bin/env node
// Extract the Comate (Baidu / DuMate) client license so it can be imported into
// the PolyGate admin console (`POST /admin/api/auth/comate/session`).
//
// Two source modes:
//   * default   — VS Code-based Comate client stores the license in its own
//                 user settings (%APPDATA%\Comate\User\settings.json) as
//                 `baidu.comate.license`.
//   * --dumate  — the DuMate shell (%APPDATA%\qianfan-desktop-app\auth.json)
//                 stores an AES-256-GCM encrypted Cookie header, with the
//                 key in a sibling `.cookie-key`. DuMate never writes the
//                 license to disk (it fetches it in memory at startup), so the
//                 license still comes from the Comate settings.json; --dumate
//                 adds the DuMate Cookie so points/check-in are enabled.
//
// Nothing is synthesized; a missing field is reported.

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');

const LICENSE_KEY = 'baidu.comate.license';
const USERNAME_KEY = 'baidu.comate.username';

// DuMate auth.json layout (verified from the decompiled shell).
const DUMATE_AUTH_KEY = 'cookies';
const DUMATE_KEY_FILE = '.cookie-key';
const DUMATE_AUTH_DIR_NAME = 'qianfan-desktop-app';

// Cookie header value the PolyGate admin console requires.
const DUMATE_CSRF_COOKIE = 'bce-user-info';

function fail(message) {
  console.error(`\n[x] ${message}`);
  process.exit(1);
}

function parseArgs(argv) {
  const args = { root: null, out: null, print: false, dumate: false, dumateRoot: null };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === '--root') args.root = argv[++i];
    else if (flag === '--out') args.out = argv[++i];
    else if (flag === '--dumate-root') args.dumateRoot = argv[++i];
    else if (flag === '--dumate') args.dumate = true;
    else if (flag === '--print') args.print = true;
    else if (flag === '-h' || flag === '--help') {
      console.log('用法: node comate-extract.js [--root "<Comate 数据目录>"] [--out <输出文件>] [--print]');
      console.log('      node comate-extract.js --dumate [--dumate-root "<DuMate userData>"]');
      console.log('      --dumate 额外从 DuMate auth.json 解密 Cookie 头（含 bce-user-info），');
      console.log('      使 PolyGate 侧积分/签到可用；license 仍从 Comate settings.json 读取。');
      process.exit(0);
    }
  }
  return args;
}

function defaultRoot() {
  const base = process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
  return path.join(base, 'Comate');
}

function defaultDumateRoot() {
  const base = process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
  return path.join(base, DUMATE_AUTH_DIR_NAME);
}

// DuMate cookie ciphertext format (same as the historical Node/Go cookie-tool):
// base64( iv(12) || authTag(16) || ciphertext ), AES-256-GCM with the
// 32-byte key in `<userData>/.cookie-key`.
function decryptDumateCookies(encrypted, keyFile) {
  const key = fs.readFileSync(keyFile);
  if (key.length !== 32) {
    fail(`${keyFile} 不是 32 字节密钥，无法解密 DuMate Cookie`);
  }
  const buffer = Buffer.from(encrypted, 'base64');
  if (buffer.length < 12 + 16) {
    fail('DuMate Cookie 密文长度不足，文件可能已损坏');
  }
  const iv = buffer.subarray(0, 12);
  const tag = buffer.subarray(12, 28);
  const ciphertext = buffer.subarray(28);
  const decipher = crypto.createDecipheriv('aes-256-gcm', key, iv);
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(ciphertext), decipher.final()]).toString('utf8');
}

// Rebuild the console Cookie header from the decrypted cookie array, matching
// the shell's buildCookieHeader: one `name=value` pair per entry.
function buildCookieHeader(cookies) {
  return cookies
    .map((cookie) => {
      if (!cookie || typeof cookie.name !== 'string' || !cookie.value) return '';
      return `${cookie.name}=${cookie.value}`;
    })
    .filter((pair) => pair.length > 0)
    .join('; ');
}

function requireCsrfCookie(header) {
  const entry = header
    .split(';')
    .map((part) => part.trim())
    .find((part) => {
      const eq = part.indexOf('=');
      return eq !== -1 && part.slice(0, eq).trim().toLowerCase() === DUMATE_CSRF_COOKIE;
    });
  if (!entry) {
    fail(`DuMate Cookie 里没有 ${DUMATE_CSRF_COOKIE}，请重新在 DuMate 客户端登录后再试。`);
  }
  return header;
}

// settings.json allows // and /* */ comments; strip them without touching
// string contents.
function stripComments(text) {
  let out = '';
  let inString = false;
  let escaped = false;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    const next = text[i + 1];
    if (inString) {
      out += ch;
      if (escaped) escaped = false;
      else if (ch === '\\') escaped = true;
      else if (ch === '"') inString = false;
      continue;
    }
    if (ch === '"') {
      inString = true;
      out += ch;
      continue;
    }
    if (ch === '/' && next === '/') {
      while (i < text.length && text[i] !== '\n') i += 1;
      out += '\n';
      continue;
    }
    if (ch === '/' && next === '*') {
      i += 2;
      while (i < text.length && !(text[i] === '*' && text[i + 1] === '/')) i += 1;
      i += 1;
      continue;
    }
    out += ch;
  }
  return out;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const root = args.root || defaultRoot();
  const settingsPath = path.join(root, 'User', 'settings.json');
  if (!fs.existsSync(settingsPath)) {
    fail(`找不到 ${settingsPath}；先在 Comate 客户端里登录一次，或用 --root 指定数据目录。`);
  }

  const raw = fs.readFileSync(settingsPath, 'utf8');
  let settings;
  try {
    settings = JSON.parse(stripComments(raw));
  } catch (error) {
    fail(`settings.json 解析失败（客户端版本可能换了格式）: ${error.message}`);
  }

  const license = String(settings[LICENSE_KEY] || '').trim();
  const username = String(settings[USERNAME_KEY] || '').trim();
  if (!license) {
    fail(`settings.json 里没有 ${LICENSE_KEY}；请先在 Comate 客户端正常登录。`);
  }
  if (/\s/.test(license)) {
    fail('license 里包含空白字符，文件可能已损坏；请在客户端重新登录。');
  }

  const result = {
    license,
    username: username || null,
    source: settingsPath,
  };
  let cookie = null;

  if (args.dumate) {
    const dumateRoot = args.dumateRoot || defaultDumateRoot();
    const authPath = path.join(dumateRoot, 'auth.json');
    const keyPath = path.join(dumateRoot, DUMATE_KEY_FILE);
    if (!fs.existsSync(authPath)) {
      fail(`找不到 ${authPath}；请先在 DuMate 客户端登录，或用 --dumate-root 指定 userData。`);
    }
    if (!fs.existsSync(keyPath)) {
      fail(`找不到 ${keyPath}；该目录不是 DuMate 的 userData，或 DuMate 尚未登录过。`);
    }
    let auth;
    try {
      auth = JSON.parse(fs.readFileSync(authPath, 'utf8'));
    } catch (error) {
      fail(`${authPath} 解析失败: ${error.message}`);
    }
    const encrypted = auth[DUMATE_AUTH_KEY];
    if (!encrypted) {
      fail(`${authPath} 里没有 ${DUMATE_AUTH_KEY}；DuMate 尚未登录或登录态已清除。`);
    }
    let cookies;
    try {
      cookies = JSON.parse(decryptDumateCookies(encrypted, keyPath));
    } catch (error) {
      fail(`解密 DuMate Cookie 失败: ${error.message}`);
    }
    if (!Array.isArray(cookies) || cookies.length === 0) {
      fail('Decrypted DuMate Cookie 不是有效数组；登录态可能已过期。');
    }
    cookie = requireCsrfCookie(buildCookieHeader(cookies));
    result.dumate_cookie = cookie;
  }

  if (args.print) {
    console.log(JSON.stringify(result, null, 2));
  } else {
    const target = args.out || 'comate-account.json';
    fs.writeFileSync(target, `${JSON.stringify(result, null, 2)}\n`);
    console.log(`[ok] 已写入 ${path.resolve(target)}`);
    console.log(`     账号: ${username || '?'}`);
    console.log(`     license: ${license}`);
    if (cookie) {
      console.log(`     dumate cookie: 已包含 bce-user-info（${cookie.length} 字符）`);
    }
    console.log('     把内容填进 PolyGate 管理台「Comate」页，或直接 POST /admin/api/auth/comate/session。');
  }
}

main();
