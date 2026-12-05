#!/usr/bin/env node
// PolyGate admin login + daily check-in from the command line.
//
// Logs in to the running gateway's admin API and runs the check-in through the
// same path the panel uses, so the per-day de-duplication, result recording and
// quota refresh all happen exactly as they do in the UI.
//
// A provider whose bonus needs an in-app captcha (Loomy) reports a failed
// check-in with that reason; the tool prints it and moves on.
//
// Usage:
//   node polygate-checkin.js [--url http://10.0.0.1:8787] [--user admin]
//                             [--password PASS | --password-file PATH]
//                             [--session tools/polygate-session.json]
//                             [--provider loomy] [--account ID]
//                             [--dry-run] [--list]
//
// The session saved by polygate-login.js is reused when it is still valid, so
// the password is only needed once. Password precedence: --password,
// --password-file, POLYGATE_ADMIN_PASSWORD. On Windows an argument is visible
// in the process list; prefer the env var or a file.
//
// Exit codes: 0 = all requested accounts succeeded, 1 = some failed,
//             2 = configuration / login error.

'use strict';

const fs = require('node:fs');
const path = require('node:path');

function arg(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index === -1 || index + 1 >= process.argv.length) return fallback;
  return process.argv[index + 1];
}

const dryRun = process.argv.includes('--dry-run');
const listOnly = process.argv.includes('--list');
const baseUrl = (arg('url', process.env.POLYGATE_URL || 'http://127.0.0.1:8787')).replace(/\/+$/, '');
const username = arg('user', process.env.POLYGATE_ADMIN_USER || 'admin');
const provider = arg('provider', null);
const onlyAccount = arg('account', null);

function password() {
  const direct = arg('password', null);
  if (direct) return direct;
  const file = arg('password-file', null);
  if (file) {
    if (!fs.existsSync(file)) throw new Error(`password file not found: ${file}`);
    return fs.readFileSync(file, 'utf8').trim();
  }
  const env = process.env.POLYGATE_ADMIN_PASSWORD;
  if (env) return env;
  throw new Error('no password: use --password, --password-file or POLYGATE_ADMIN_PASSWORD');
}

function describe(error) {
  if (!error) return 'unknown error';
  return typeof error === 'string' ? error : `${error.code || ''} ${error.message || JSON.stringify(error)}`.trim();
}

function savedSession(path) {
  if (!fs.existsSync(path)) return null;
  try {
    const record = JSON.parse(fs.readFileSync(path, 'utf8'));
    if (!record.cookie || !record.csrf_token) return null;
    if (record.expires_at && Date.parse(record.expires_at) <= Date.now() + 60000) return null;
    return record;
  } catch {
    return null;
  }
}

async function login() {
  const origin = new URL(baseUrl).origin;
  const login = await fetch(`${baseUrl}/admin/api/login`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Origin: origin },
    body: JSON.stringify({ username, password: password() }),
  });
  const loginBody = await login.json().catch(() => ({}));
  if (!login.ok || !loginBody.csrf_token) {
    console.error(`[!] login failed (HTTP ${login.status}): ${describe(loginBody.error) || 'no session'}`);
    return null;
  }
  const setCookie = login.headers.getSetCookie ? login.headers.getSetCookie() : [];
  const cookieHeader =
    setCookie.length > 0
      ? setCookie.map((value) => value.split(';')[0]).join('; ')
      : login.headers.get('set-cookie')?.split(';')[0];
  if (!cookieHeader) {
    console.error('[!] login succeeded but the server sent no session cookie');
    return null;
  }
  return { cookie: cookieHeader, csrf: loginBody.csrf_token };
}

async function main() {
  const origin = new URL(baseUrl).origin;
  const sessionPath = arg('session', path.join(__dirname, 'polygate-session.json'));
  let session = savedSession(sessionPath);
  if (session && session.url && session.url.replace(/\/+$/, '') !== baseUrl) session = null;
  if (session) {
    console.log(`[i] reusing session from ${sessionPath}${session.expires_at ? ` (expires ${session.expires_at})` : ''}`);
  } else {
    session = await login();
    if (!session) return 2;
  }
  const cookieHeader = session.cookie;
  const csrf = session.csrf;

  const headers = { Cookie: cookieHeader, Origin: origin, 'Content-Type': 'application/json' };
  const accountsResponse = await fetch(`${baseUrl}/admin/api/accounts`, { headers });
  const accountsBody = await accountsResponse.json().catch(() => ({}));
  if (!accountsResponse.ok) {
    console.error(`[!] account list failed (HTTP ${accountsResponse.status}): ${describe(accountsBody.error)}`);
    return 2;
  }
  const accounts = accountsBody.items || [];
  let selected = provider ? accounts.filter((account) => account.kind === provider) : accounts;
  if (onlyAccount) {
    selected = selected.filter(
      (account) => account.id === onlyAccount || account.name === onlyAccount,
    );
  }
  if (selected.length === 0) {
    console.error(`[!] no accounts${provider ? ` for provider ${provider}` : ''}`);
    return 2;
  }
  if (listOnly) {
    for (const account of selected) {
      const last = account.last_checkin
        ? `${account.last_checkin.status} ${account.last_checkin.business_date}`
        : 'no record';
      console.log(`${account.kind}/${account.region} ${account.name} [${account.id}] ${last}`);
    }
    return 0;
  }

  let failures = 0;
  for (const account of selected) {
    const label = `${account.kind}/${account.region} ${account.name} [${account.id}]`;
    if (!account.enabled) {
      console.log(`[-] ${label}: disabled, skipped`);
      continue;
    }
    if (dryRun) {
      const last = account.last_checkin ? account.last_checkin.status : 'no record';
      console.log(`[i] ${label}: dry-run (last: ${last})`);
      continue;
    }
    const response = await fetch(`${baseUrl}/admin/api/accounts/${account.id}/checkin`, {
      method: 'POST',
      headers: { ...headers, 'X-CSRF-Token': csrf },
    });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) {
      failures += 1;
      console.error(`[!] ${label}: HTTP ${response.status} ${describe(body.error)}`);
      continue;
    }
    const status = body.status || 'unknown';
    const summary = body.summary || '';
    const marker = status === 'succeeded' || status === 'already_checked_in' ? '[+]' : '[!]';
    if (marker === '[!]') failures += 1;
    console.log(`${marker} ${label}: ${status} ${summary}`);
  }
  return failures === 0 ? 0 : 1;
}

main().then(
  (code) => {
    // Setting exitCode instead of calling process.exit lets undici close its
    // sockets; a hard exit aborts libuv and trips an assertion on Windows.
    process.exitCode = code;
  },
  (error) => {
    console.error(`[!] ${error && error.message ? error.message : error}`);
    process.exitCode = 2;
  },
);