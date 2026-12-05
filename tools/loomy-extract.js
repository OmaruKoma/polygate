#!/usr/bin/env node
// Extract the Loomy 2.0 desktop session from its encrypted model credential.
//
// Loomy 2.0 stores the model credential at
//   %USERPROFILE%\.loomy\Cache\official-models\session.enc
// encrypted with Electron safeStorage (OSCrypt "v10": DPAPI-protected AES key in
// Local State + AES-256-GCM payload). The decrypted record carries
// {baseUrl, expiresAt, session, userId}.
//
// Output is a JSON file PolyGate can import (session + userid + expiry). The
// session itself is never printed unless --print is given.
//
// Windows only (DPAPI). Requires Node 18+; uses only node:crypto plus a PowerShell
// DPAPI call, so no extra npm package is needed.

'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');

function arg(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index === -1 || index + 1 >= process.argv.length) return fallback;
  return process.argv[index + 1];
}

const root = arg('root', path.join(os.homedir(), '.loomy'));
const out = arg('out', path.join(__dirname, 'loomy-account.json'));
const print = process.argv.includes('--print');

const localState = path.join(root, 'Local State');
const sessionFile = path.join(root, 'Cache', 'official-models', 'session.enc');

if (!fs.existsSync(localState) || !fs.existsSync(sessionFile)) {
  console.error(`[!] Loomy 2.0 credential not found under ${root}`);
  console.error('    Open Loomy and sign in once so it writes Cache/official-models/session.enc');
  process.exit(1);
}

function dpapiUnprotect(blob) {
  // PowerShell gets the bytes through stdin and returns base64 plaintext, so the
  // key never touches disk or the command line.
  const script = `
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Security
$in = [Console]::OpenStandardInput()
$ms = New-Object System.IO.MemoryStream
$in.CopyTo($ms)
$bytes = $ms.ToArray()
$plain = [System.Security.Cryptography.ProtectedData]::Unprotect($bytes, $null, [System.Security.Cryptography.DataProtectionScope]::CurrentUser)
[Convert]::ToBase64String($plain)`;
  const encoded = execFileSync(
    'powershell.exe',
    ['-NoProfile', '-NonInteractive', '-Command', script],
    { input: blob, maxBuffer: 16 * 1024 * 1024 },
  )
    .toString('utf8')
    .trim();
  return Buffer.from(encoded, 'base64');
}

const state = JSON.parse(fs.readFileSync(localState, 'utf8'));
const encryptedKey = Buffer.from(state?.os_crypt?.encrypted_key || '', 'base64');
if (encryptedKey.subarray(0, 5).toString('ascii') !== 'DPAPI') {
  console.error('[!] Unexpected Local State key format');
  process.exit(1);
}
const aesKey = dpapiUnprotect(encryptedKey.subarray(5));

const payload = fs.readFileSync(sessionFile);
if (payload.subarray(0, 3).toString('ascii') !== 'v10') {
  console.error('[!] Unexpected session.enc format');
  process.exit(1);
}
const nonce = payload.subarray(3, 15);
const ciphertext = payload.subarray(15);
const tag = ciphertext.subarray(ciphertext.length - 16);
const body = ciphertext.subarray(0, ciphertext.length - 16);
const decipher = crypto.createDecipheriv('aes-256-gcm', aesKey, nonce);
decipher.setAuthTag(tag);
const plaintext = Buffer.concat([decipher.update(body), decipher.final()]);
const record = JSON.parse(plaintext.toString('utf8'));

const value = record?.value || {};
if (!value.session || !value.userId) {
  console.error('[!] Decrypted record has no session/userId');
  process.exit(1);
}
const account = {
  session: value.session,
  userid: String(value.userId),
  expires_at: Number.isFinite(value.expiresAt) ? Math.floor(value.expiresAt / 1000) : 0,
  base_url: value.baseUrl || '',
};
fs.writeFileSync(out, JSON.stringify(account, null, 2) + '\n', { mode: 0o600 });
console.log(`[+] wrote ${out}`);
console.log(`    userid=${account.userid} expires_at=${account.expires_at}`);
if (print) console.log(account.session);