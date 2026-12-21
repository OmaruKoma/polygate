(() => {
  "use strict";

  const state = {
    csrf: null,
    user: null,
    view: "dashboard",
    provider: "codearts",
    accountRegion: "cn",
    bootstrap: null,
    flow: null,
    flowKind: null,
    flowTimer: null,
    flowPopup: null,
    newApiKey: null,
  };

  const PROVIDERS = {
    codearts: {
      label: "CodeArts",
      authPath: "codearts",
      siteNote:
        "将打开华为 CodeArts 官方授权页面。PolyGate 只保存授权返回的凭据，不接触账号密码。授权完成后浏览器会跳到 127.0.0.1 的回调页；若该地址打不开（例如面板在路由器上），把地址栏链接粘贴回本窗口即可。",
      startLabel: "打开授权页面",
      successToast: "CodeArts 账号授权成功",
      supportsCheckin: true,
      pasteCallback: true,
      autoCheckNote: "等待在官方页面完成授权；回调页打不开时把地址栏链接粘贴到下方。",
    },
    qoder: {
      label: "Qoder",
      authPath: "qoder",
      siteNote:
        "将打开 Qoder 官方授权页面。在官方页面登录并确认后回到本页面，PolyGate 只保存授权返回的凭据，不接触账号密码。",
      startLabel: "打开授权页面",
      successToast: "Qoder 账号授权成功",
      supportsCheckin: true,
      pollInterval: 2000,
      autoCheckNote: "等待在官方页面完成授权，本页面会自动检查结果…",
    },
    workbuddy: {
      label: "WorkBuddy",
      authPath: "workbuddy",
      siteNote:
        "将打开 WorkBuddy 官方授权页面。在官方页面登录并确认后回到本页面，PolyGate 只保存授权返回的凭据，不接触账号密码；不会伪造设备指纹或代替你在页面上操作。",
      startLabel: "打开授权页面",
      successToast: "WorkBuddy 账号授权成功",
      supportsCheckin: true,
      pollInterval: 5000,
      autoCheckNote: "等待在官方页面完成授权，本页面会自动检查结果…",
    },
    doubao: {
      label: "Doubao",
      authPath: "doubao",
      siteNote:
        "豆包没有浏览器授权入口：登录态是桌面客户端的 Cookie。PolyGate 只保存 Cookie 与你从客户端复制来的设备参数，不保存账号密码，也不生成或伪造设备身份。",
      startLabel: "导入登录态",
      successToast: "Doubao 账号已导入",
      supportsCheckin: false,
      cookieImport: true,
      sessionPath: "doubao",
      cnLoginOnly: true,
      regionHint: "豆包只有 www.doubao.com 一个部署，站点固定为 CN。",
    },
    loomy: {
      label: "Loomy",
      authPath: "loomy",
      siteNote:
        "Loomy 支持浏览器授权：点「打开授权页面」用讯飞账号登录，完成后浏览器停在 loomy-desktop:// 深链页，把地址栏链接粘贴回本窗口即可。PolyGate 会用登录得到的网站会话换出模型 session（约 14 天、无刷新令牌），只保存该 session，不保存手机号或密码。也可以直接粘贴 desktop 端的 auth-session.json 里的 session。",
      startLabel: "打开授权页面",
      successToast: "Loomy 账号已导入",
      supportsCheckin: true,
      sessionImport: true,
      browserAuth: true,
      pasteCallback: true,
      sessionPath: "loomy",
      sessionPattern: "^[0-9a-zA-Z._-]{16,512}$",
      sessionLabel: "登录会话",
      sessionPlaceholder: "32 位十六进制会话字符串",
      sessionHint: "会话位于桌面客户端的 userData/auth-session.json，复制其中 session 的值即可。",
      sessionUserId: true,
      cnLoginOnly: true,
      regionHint: "Loomy 只有中国站一个部署，站点固定为 CN。",
      autoCheckNote: "等待在 Loomy 页面完成登录；完成后把地址栏链接粘贴到下方。",
    },
    teleagent: {
      label: "TeleAgent",
      authPath: "teleagent",
      siteNote:
        "TeleAgent（中国电信星辰）没有浏览器授权入口：登录令牌是桌面端 token.json 里的 <租户>:<JWT>（约 7 天有效、无刷新令牌）。PolyGate 只保存这个令牌与设备标识，不保存手机号或密码，也不生成设备身份。",
      startLabel: "导入令牌",
      successToast: "TeleAgent 账号已导入",
      supportsCheckin: true,
      tokenImport: true,
      sessionPath: "teleagent",
      cnLoginOnly: true,
      regionHint: "TeleAgent 只有 agent.teleai.com.cn 一个部署，站点固定为 CN。",
    },
    qwenwork: {
      label: "QwenWork",
      authPath: "qwenwork",
      siteNote:
        "QwenWork（千问办公）支持浏览器授权：点「打开授权页面」后用千问账号登录，完成后浏览器停在 127.0.0.1 回调页，把地址栏链接粘贴回本窗口即可。PolyGate 只保存授权返回的 OAuth access/refresh 令牌（access 约 7 天、refresh 约 25 天），过期在网关内存中自动续期，不接触密码、不生成设备身份。也可以直接导入 auth-v2.dat 里的令牌对。",
      startLabel: "打开授权页面",
      successToast: "QwenWork 账号已导入",
      supportsCheckin: false,
      oauthPairImport: true,
      browserAuth: true,
      pasteCallback: true,
      sessionPath: "qwenwork",
      cnLoginOnly: true,
      regionHint: "QwenWork 只有 qwenwork.cn 一个部署，站点固定为 CN。",
      autoCheckNote: "等待在千问办公页面完成登录；完成后把浏览器地址栏链接粘贴到下方。",
    },
    joycode: {
      label: "JoyCode",
      authPath: "joycode",
      siteNote:
        "JoyCode（京东科技）支持浏览器授权：点「打开授权页面」用京东账号登录，完成后浏览器停在 127.0.0.1 回调页，把地址栏链接粘贴回本窗口即可。PolyGate 只保存 JD SSO 的 pt_key，不接触密码。也可以直接粘贴 pt_key（取自 ~/.joycode/auth.json）。",
      startLabel: "打开授权页面",
      successToast: "JoyCode 账号已导入",
      supportsCheckin: false,
      ptKeyImport: true,
      browserAuth: true,
      pasteCallback: true,
      sessionPath: "joycode",
      cnLoginOnly: true,
      regionHint: "JoyCode 只有 joycode-cn 一个部署，站点固定为 CN。",
      autoCheckNote: "等待在京东登录页完成授权；完成后把浏览器地址栏链接粘贴到下方。",
    },
    lingxi: {
      label: "Lingxi",
      authPath: "lingxi",
      siteNote:
        "灵犀AI助手（中国移动）支持网页授权：可扫码（推荐，手机灵犀/微信扫，有模型通道）或手机验证码登录。PolyGate 只保存登录产出的 access/refresh 令牌对并自动轮换，不接触密码、不生成设备身份。注意：桌面端与网关只能一方持有这条链，桌面重新登录会顶掉网关的对。也可直接粘贴种子（短信产出的链可能无模型通道，会被探活挡下）。",
      startLabel: "开始登录",
      successToast: "Lingxi 账号已导入",
      supportsCheckin: true,
      lingxiAuth: true,
      seedImport: true,
      sessionPath: "lingxi",
      cnLoginOnly: true,
      regionHint: "灵犀只有 ai.soho.komect.com 一个部署，站点固定为 CN。",
    },
    dumate: {
      label: "DuMate",
      authPath: "dumate",
      siteNote:
        "DuMate（百度）走云端 OpenAI 兼容网关，工具调用是真的。没有浏览器授权入口：凭据是桌面客户端从控制台会话换来的 personal gateway bearer（Authorization: Bearer，约 18 小时有效）。PolyGate 只保存这个 bearer、账号/设备标识和可选的控制台 Cookie，不接触账号密码。带上 Cookie 会显示积分、启用每日签到（+500 分），并让网关在 bearer 临近过期时自动重换（Cookie 有效期很长，不用每天重导）；没有 Cookie 时 bearer 过期需重新导入。",
      startLabel: "导入 bearer",
      successToast: "DuMate 账号已导入",
      supportsCheckin: true,
      seedImport: true,
      sessionPath: "dumate",
      cnLoginOnly: true,
      regionHint: "DuMate 只有 dumate-svc.baidu.com 一个部署，站点固定为 CN。",
    },
    raccoon: {
      label: "Raccoon",
      authPath: "raccoon",
      siteNote:
        "商汤小浣熊走网页同源的 OpenAI 兼容接口。支持浏览器授权：点「打开授权页面」用小浣熊账号登录，完成后浏览器停在 office-raccoon:// 深链页，把地址栏链接粘贴回本窗口即可。授权换回的是 access/refresh 配对，网关会在临期前自动续期（IAM 会话约 30 天上限，到顶后需重新登录）；只粘贴 xhx_token 则视为浏览器令牌，不续期、到期重导。设备 id 用该账号上游真实绑定的那台（导入时从 user_info 读出），不伪造。不保存手机号或密码。",
      startLabel: "打开授权页面",
      successToast: "Raccoon 账号已导入",
      supportsCheckin: true,
      sessionImport: true,
      browserAuth: true,
      pasteCallback: true,
      sessionPath: "raccoon",
      sessionPattern: "^[A-Za-z0-9._~+/=%:;\\- ]{16,4096}$",
      sessionLabel: "会话令牌 / Cookie",
      sessionPlaceholder: "xhx_token 的值（eyJ...）或整段 Cookie",
      sessionHint: "在网页开发者工具里取 Cookie 的 xhx_token（或整段 Cookie 直接粘贴）。uid 可选，填了能把新令牌绑到同一账号。若粘贴的是桌面端 auth.json，请改用 CLI 的 import-raccoon 以便同时保存 refresh_token。",
      sessionUserId: true,
      cnLoginOnly: true,
      regionHint: "小浣熊只有 xiaohuanxiong.com 一个部署，站点固定为 CN。",
      autoCheckNote: "等待在小浣熊页面完成授权；完成后把浏览器地址栏链接粘贴到下方。",
    },
    officeace: {
      label: "OfficeAce",
      authPath: "officeace",
      siteNote:
        "将打开华为云官方授权页面。回调由云端承接，PolyGate 只保存授权返回的聊天密钥与临时 AK/SK，不接触账号密码，也不修改任何设备标识。",
      startLabel: "打开授权页面",
      successToast: "OfficeAce 账号授权成功",
      supportsCheckin: true,
      pollInterval: 2500,
      cnLoginOnly: true,
      switchAccount: true,
      regionHint: "OfficeAce 只有中国站（cn-southwest-2）一个部署。",
      autoCheckNote: "等待在华为云页面完成授权，本页面会自动检查结果…",
    },
    trae: {
      label: "TRAE",
      authPath: "trae",
      siteNote:
        "将打开 TRAE 官方授权页面（3.4.x 登录流程），用 TRAE 账号登录即可。machineId / deviceId 可不填：留空时网关为本次登录随机生成一对（仅作推理请求头，不影响登录），填了则用你提供的值并随该账号保存。网关还会为本次登录生成 PKCE 校验与设备签名密钥并随凭据保存（用于后续刷新）。授权完成后浏览器会停在一个提示页，把地址栏链接粘贴回本窗口即可完成绑定。",
      startLabel: "打开授权页面",
      successToast: "TRAE 账号授权成功",
      supportsCheckin: true,
      needsDeviceIds: true,
      deviceIdsOptional: true,
      pasteCallback: true,
      cnLoginOnly: true,
      autoCheckNote: "等待在官方页面完成授权；完成后把地址栏链接粘贴到下方。",
    },
  };

  const $ = (selector, root = document) => root.querySelector(selector);
  const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));

  function esc(value) {
    return String(value ?? "")
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;")
      .replaceAll("'", "&#39;");
  }

  function fmtDate(value) {
    if (!value) return "—";
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return esc(value);
    return date.toLocaleString("zh-CN", { hour12: false });
  }

  function toast(message, kind = "") {
    const node = $("#toast");
    node.textContent = message;
    node.className = `toast ${kind}`.trim();
    node.classList.remove("hidden");
    clearTimeout(toast.timer);
    toast.timer = setTimeout(() => node.classList.add("hidden"), 3600);
  }

  async function api(path, options = {}) {
    const headers = { "Content-Type": "application/json" };
    if (state.csrf) headers["X-CSRF-Token"] = state.csrf;
    const response = await fetch(path, {
      credentials: "same-origin",
      ...options,
      headers: { ...headers, ...(options.headers || {}) },
    });
    let data = null;
    try {
      data = await response.json();
    } catch (_) {
      data = null;
    }
    if (response.status === 401 && options.auth !== false) {
      state.csrf = null;
      showAuth("login");
    }
    if (!response.ok) {
      const error = new Error(data?.error?.message || `请求失败 (HTTP ${response.status})`);
      error.status = response.status;
      error.code = data?.error?.code;
      throw error;
    }
    return data;
  }

  // ---------------------------------------------------------------- auth flow

  function showAuth(mode) {
    $("#boot").classList.add("hidden");
    $("#app").classList.add("hidden");
    $("#auth-screen").classList.remove("hidden");
    $("#setup-form").classList.toggle("hidden", mode !== "setup");
    $("#login-form").classList.toggle("hidden", mode !== "login");
    $("#recover-form").classList.toggle("hidden", mode !== "recover");
    $("#auth-error").textContent = "";
    if (mode === "setup") $("#setup-password").focus();
    if (mode === "login") $("#login-password").focus();
    if (mode === "recover") $("#recover-code").focus();
  }

  function enterApp(session) {
    state.csrf = session.csrf_token;
    state.user = session.username || "admin";
    $("#admin-user").textContent = state.user;
    $("#auth-screen").classList.add("hidden");
    $("#boot").classList.add("hidden");
    $("#app").classList.remove("hidden");
    renderRoute();
  }

  async function loadSession() {
    try {
      const session = await api("/admin/api/session", { auth: false });
      enterApp(session);
      return true;
    } catch (error) {
      if (error.status === 401) return false;
      throw error;
    }
  }

  async function boot() {
    applyTheme(localStorage.getItem("polygate.theme") || "dark");
    try {
      state.bootstrap = await api("/admin/api/bootstrap", { auth: false });
      $("#version-label").textContent = `v${state.bootstrap.version || ""}`;
      if (!state.bootstrap.initialized) {
        showAuth("setup");
        return;
      }
      if (await loadSession()) return;
      showAuth("login");
    } catch (error) {
      showAuth("login");
      $("#auth-error").textContent = error.message;
    }
  }

  async function submitSetup(event) {
    event.preventDefault();
    const password = $("#setup-password").value;
    const confirm = $("#setup-confirm").value;
    if (password !== confirm) {
      $("#auth-error").textContent = "两次输入的密码不一致";
      return;
    }
    try {
      const data = await api("/admin/api/setup", {
        method: "POST",
        auth: false,
        body: JSON.stringify({ password }),
      });
      showRecovery(data.recovery_code, () => enterApp(data));
    } catch (error) {
      $("#auth-error").textContent = error.message;
    }
  }

  async function submitLogin(event) {
    event.preventDefault();
    try {
      const data = await api("/admin/api/login", {
        method: "POST",
        auth: false,
        body: JSON.stringify({
          username: $("#login-username").value.trim() || "admin",
          password: $("#login-password").value,
        }),
      });
      $("#login-password").value = "";
      enterApp(data);
    } catch (error) {
      $("#auth-error").textContent = error.message;
    }
  }

  async function submitRecover(event) {
    event.preventDefault();
    try {
      const data = await api("/admin/api/recover", {
        method: "POST",
        auth: false,
        body: JSON.stringify({
          recovery_code: $("#recover-code").value.trim(),
          new_password: $("#recover-password").value,
        }),
      });
      $("#recover-code").value = "";
      $("#recover-password").value = "";
      showRecovery(data.recovery_code, () => enterApp(data));
    } catch (error) {
      $("#auth-error").textContent = error.message;
    }
  }

  function showRecovery(code, after) {
    openModal({
      title: "保存恢复码",
      body: `
        <p class="muted">恢复码只显示这一次。请保存在离线位置；忘记管理员密码时用它恢复访问。</p>
        <pre class="json">${esc(code)}</pre>`,
      actions: [
        {
          label: "我已保存",
          primary: true,
          onClick: () => {
            closeModal();
            after();
          },
        },
      ],
      dismissible: false,
    });
  }

  async function logout() {
    try {
      await api("/admin/api/logout", { method: "POST" });
    } catch (_) {
      // Session may already be gone.
    }
    state.csrf = null;
    showAuth("login");
  }

  // ---------------------------------------------------------------- navigation

  const routeMeta = {
    dashboard: ["仪表盘", "账号、额度与运行状态"],
    accounts: ["账号管理", "Provider 账号授权与状态"],
    models: ["模型管理", "原生模型目录、别名与多目标路由"],
    checkins: ["签到管理", "签到记录与一键签到"],
    usage: ["用量统计", "已记录的下游请求"],
    alerts: ["告警中心", "积分过期、登录凭据过期与上游稳定性"],
    logs: ["请求日志", "请求元数据与清理策略（不含提示词与凭据）"],
    settings: ["系统设置", "实例与安全信息"],
  };

  function navigate(view) {
    state.view = view;
    location.hash = `#/${view}`;
    renderRoute();
  }

  function renderRoute() {
    const raw = location.hash.replace(/^#\/?/, "");
    const view = routeMeta[raw] ? raw : "dashboard";
    state.view = view;
    const [title, subtitle] = routeMeta[view];
    $("#page-title").textContent = title;
    $("#page-subtitle").textContent = subtitle;
    $$(".nav-item").forEach((item) => item.classList.toggle("active", item.dataset.view === view));
    $$(".subnav-item[data-provider]").forEach((item) =>
      item.classList.toggle(
        "active",
        view === "accounts" && item.dataset.provider === state.provider,
      ),
    );
    const container = $("#view");
    container.innerHTML = `<div class="empty">正在加载…</div>`;
    const render = {
      dashboard: renderDashboard,
      accounts: renderAccounts,
      models: renderModels,
      checkins: renderCheckins,
      usage: renderUsage,
      alerts: renderAlerts,
      logs: renderLogs,
      settings: renderSettings,
    }[view];
    render(container).catch((error) => {
      container.innerHTML = `<div class="empty"><strong>加载失败</strong>${esc(error.message)}</div>`;
    });
  }

  // ---------------------------------------------------------------- dashboard

  async function renderDashboard(container) {
    const data = await api("/admin/api/dashboard");
    const checkin = data.checkin?.latest;
    const requestRecent = data.requests?.recent || [];
    const routing = data.routing || {};
    const successRate =
      routing.success_rate_24h === null || routing.success_rate_24h === undefined
        ? "—"
        : `${(routing.success_rate_24h * 100).toFixed(1)}%`;
    const latency = routing.requests_24h
      ? `${Math.round(routing.avg_latency_ms_24h || 0)} ms`
      : "—";
    container.innerHTML = `
      <div class="grid cards">
        ${statCard("Providers", `${data.providers.total}`, `${data.providers.enabled} 个已启用`)}
        ${statCard("账号", `${data.accounts.total}`, `${data.accounts.available} 个可用 · ${data.accounts.abnormal} 个异常`)}
        ${statCard("额度", `${data.quota.known}`, `${data.quota.unknown} 个未知`)}
        ${statCard("请求总数", `${data.requests.total}`, `${formatTokens(data.requests.input_tokens)} 输入 / ${formatTokens(data.requests.output_tokens)} 输出`)}
      </div>
      <div class="grid cards three">
        ${statCard("24h 成功率", successRate, `${routing.requests_24h || 0} 请求 · ${routing.failures_24h || 0} 失败`)}
        ${statCard("24h 平均延迟", latency, "来自请求日志")}
        ${statCard("调度策略", strategyLabel(routing.strategy), "账号轮询与故障冷却", true)}
      </div>
      <div class="card">
        <div class="section-head"><h2>Provider 积分总和</h2><span class="muted">按最近一次额度快照汇总 · 未知不计入</span></div>
        ${providerCreditsTable(data.quota?.by_provider || [])}
      </div>
      <div class="grid two">
        <div class="card">
          <h2>最近签到</h2>
          ${checkin
            ? `<div class="value">${esc(checkinStatus(checkin.status).label)}</div>
               <div class="sub">${esc(checkin.account_name || "")} · ${esc(checkin.business_date || "")}</div>
               <div class="sub">${esc(checkin.summary || "")}</div>`
            : `<div class="empty"><strong>暂无签到记录</strong>签到数据会在账号执行签到后出现。</div>`}
        </div>
        <div class="card">
          <h2>最近请求</h2>
          ${requestRecent.length
            ? `<table class="compact"><tbody>${requestRecent
                .map(
                  (item) => `<tr><td><span class="strong">${esc(item.model || "—")}</span><div class="tiny">${esc(item.status)} · ${fmtDate(item.created_at)}</div></td>
                  <td class="tiny">${formatTokens(item.input_tokens)} / ${formatTokens(item.output_tokens)}</td></tr>`,
                )
                .join("")}</tbody></table>`
            : `<div class="empty"><strong>暂无请求</strong>通过 /v1 调用后这里会显示统计。</div>`}
        </div>
      </div>
      <div class="card">
        <div class="section-head"><h2>最近错误</h2><span class="muted">不含请求内容</span></div>
        ${(routing.recent_errors || []).length
          ? `<div class="table-wrap"><table><thead><tr><th>时间</th><th>Provider</th><th>模型</th><th>API</th><th>状态</th><th>分类</th><th>延迟</th></tr></thead><tbody>
            ${(routing.recent_errors || [])
              .map(
                (item) => `<tr>
                  <td class="tiny">${fmtDate(item.created_at)}</td>
                  <td>${esc(item.provider_kind)}</td>
                  <td>${esc(item.model || "—")}</td>
                  <td class="tiny">${esc(item.api)}</td>
                  <td><span class="badge bad">${item.http_status}</span></td>
                  <td class="tiny">${esc(item.error_category || "—")}</td>
                  <td class="tiny">${item.latency_ms} ms</td>
                </tr>`,
              )
              .join("")}
          </tbody></table></div>`
          : `<div class="empty"><strong>最近没有失败请求</strong>失败会在 /v1 调用出错时记录在这里。</div>`}
      </div>
      <div class="card">
        <div class="section-head"><h2>最近账号</h2><button class="btn small" id="dash-add">添加账号</button></div>
        ${data.recent_accounts.length
          ? `<div class="table-wrap"><table><thead><tr><th>账号</th><th>Region</th><th>认证</th><th>可用</th><th>更新时间</th></tr></thead><tbody>
            ${data.recent_accounts
              .map(
                (account) => `<tr>
                  <td><span class="strong">${esc(account.name)}</span><div class="tiny">${esc((PROVIDERS[account.kind] || {}).label || account.kind)} · ${esc(account.id.slice(0, 8))}</div></td>
                  <td>${regionLabel(account.region)}</td>
                  <td>${authBadge(account.auth_status)}</td>
                  <td>${account.enabled ? '<span class="badge ok">已启用</span>' : '<span class="badge muted">已禁用</span>'}</td>
                  <td class="tiny">${fmtDate(account.updated_at)}</td>
                </tr>`,
              )
              .join("")}
          </tbody></table></div>`
          : `<div class="empty"><strong>还没有账号</strong>添加一个 CodeArts 或 Qoder 账号以开始使用真实 Provider。</div>`}
      </div>`;
    $("#dash-add")?.addEventListener("click", () => {
      state.provider = "codearts";
      navigate("accounts");
    });
  }

  function statCard(label, value, sub, compact = false) {
    return `<div class="card"><h3>${esc(label)}</h3><div class="value${compact ? " compact" : ""}">${esc(value)}</div><div class="sub">${esc(sub)}</div></div>`;
  }

  function formatTokens(value) {
    const number = Number(value || 0);
    if (number >= 1_000_000) return `${(number / 1_000_000).toFixed(1)}M`;
    if (number >= 1_000) return `${(number / 1_000).toFixed(1)}k`;
    return String(number);
  }

  function formatCredits(value) {
    const number = Number(value);
    if (!Number.isFinite(number)) return "—";
    return number.toLocaleString(undefined, { maximumFractionDigits: 2 });
  }

  function sumCredits(items) {
    let remaining = 0;
    let known = 0;
    let unknown = 0;
    for (const item of items || []) {
      const quota = item.quota;
      if (quota && quota.unit === "credits" && typeof quota.remaining === "number") {
        remaining += quota.remaining;
        known += 1;
      } else {
        unknown += 1;
      }
    }
    return { remaining, known, unknown };
  }

  function providerCreditsTable(rows) {
    if (!rows.length) {
      return `<div class="empty"><strong>暂无额度数据</strong>刷新账号额度后这里会按 Provider 汇总。</div>`;
    }
    return `<div class="table-wrap"><table>
      <thead><tr><th>Provider</th><th>区域</th><th>账号</th><th>剩余积分</th><th>总额</th><th>未知</th></tr></thead>
      <tbody>${rows
        .map(
          (row) => `<tr>
            <td><span class="strong">${esc(row.kind)}</span></td>
            <td>${regionLabel(row.region)}</td>
            <td>${row.accounts}</td>
            <td>${row.credits
              ? quotaText({ status: "known", unit: "credits", remaining: row.credits.remaining, total: row.credits.total })
              : '<span class="badge muted">未知</span>'}</td>
            <td>${row.credits && row.credits.total !== null ? formatCredits(row.credits.total) : "—"}</td>
            <td>${row.unknown}</td>
          </tr>`,
        )
        .join("")}
      </tbody></table></div>`;
  }

  // ---------------------------------------------------------------- accounts

  async function renderAccounts(container) {
    const region = state.accountRegion;
    const provider = PROVIDERS[state.provider] || PROVIDERS.codearts;
    const data = await api(
      `/admin/api/accounts?kind=${encodeURIComponent(state.provider)}&region=${encodeURIComponent(region)}`,
    );
    const credits = sumCredits(data.items);
    container.innerHTML = `
      <div class="section-head">
        <div class="filters">
          <div class="segmented" id="region-filter">
            <button data-region="cn" class="${region === "cn" ? "active" : ""}">CN 中国站</button>
            <button data-region="intl" class="${region === "intl" ? "active" : ""}">Intl 国际站</button>
          </div>
          <span class="muted">${provider.label} · ${data.count} 个账号${
            credits.known ? ` · 剩余合计 ${formatCredits(credits.remaining)}` : ""
          }${credits.unknown ? ` · ${credits.unknown} 个未知` : ""}</span>
        </div>
        <div class="row-actions">
          <button class="btn" id="refresh-all-quotas" title="为所有启用账号重新查询一次额度">一键刷新额度</button>
          <button class="btn primary" id="add-account">添加账号</button>
        </div>
      </div>
      ${data.items.length ? accountsTable(data.items, provider) : `
        <div class="empty">
          <strong>还没有 ${provider.label} ${region === "cn" ? "CN" : "Intl"} 账号</strong>
          ${provider.sessionImport
            ? "点击“添加账号”，导入桌面客户端的登录会话。"
            : `点击“添加账号”，在官方 ${provider.label} 页面完成浏览器授权。`}
        </div>`}`;

    $$("#region-filter button").forEach((button) =>
      button.addEventListener("click", () => {
        state.accountRegion = button.dataset.region;
        renderRoute();
      }),
    );
    $("#add-account")?.addEventListener("click", openAddAccount);
    $("#refresh-all-quotas")?.addEventListener("click", (event) => refreshAllQuotas(event.currentTarget));
    $$("[data-action]", container).forEach((button) =>
      button.addEventListener("click", () => handleAccountAction(button.dataset.action, button.dataset.id)),
    );
  }

  function supportsCheckin(provider, region) {
    if (!provider.supportsCheckin) return false;
    // WorkBuddy and TRAE only expose a CN check-in endpoint; the server also
    // reports `Unsupported` for Intl, this keeps the button honest.
    if (["workbuddy", "trae"].includes(provider.authPath) && region === "intl") {
      return false;
    }
    return true;
  }

  function accountsTable(items, provider) {
    return `<div class="table-wrap"><table>
      <thead><tr><th>账号</th><th>认证</th><th>额度</th><th>最近签到</th><th>启用</th><th>更新时间</th><th></th></tr></thead>
      <tbody>${items
        .map(
          (account) => `<tr>
            <td><span class="strong">${esc(account.name)}</span>
              <div class="tiny">${regionLabel(account.region)} · ${esc(account.credential?.present ? "凭据已加密保存" : "未授权")}</div></td>
            <td>${authBadge(account.auth_status)}</td>
            <td>${quotaText(account.quota)}</td>
            <td>${account.last_checkin
              ? checkinStatus(account.last_checkin.status).badge
              : supportsCheckin(provider, account.region)
                ? '<span class="badge muted" title="只记录 PolyGate 自己的签到运行；在官方网页签到不会写入本地记录">本地无记录</span>'
                : '<span class="badge muted">不支持</span>'}</td>
            <td>${account.enabled ? '<span class="badge ok">已启用</span>' : '<span class="badge muted">已禁用</span>'}</td>
            <td class="tiny">${fmtDate(account.updated_at)}</td>
            <td><div class="row-actions">
              <button class="btn small" data-action="detail" data-id="${esc(account.id)}">详情</button>
              <button class="btn small" data-action="${account.enabled ? "disable" : "enable"}" data-id="${esc(account.id)}">${account.enabled ? "禁用" : "启用"}</button>
              <button class="btn small danger" data-action="delete" data-id="${esc(account.id)}">删除</button>
            </div></td>
          </tr>`,
        )
        .join("")}</tbody></table></div>`;
  }

  async function handleAccountAction(action, id) {
    if (action === "detail") return openAccountDetail(id);
    if (action === "delete") return openDeleteAccount(id);
    if (action === "enable" || action === "disable") {
      try {
        await api(`/admin/api/accounts/${encodeURIComponent(id)}`, {
          method: "PATCH",
          body: JSON.stringify({ enabled: action === "enable" }),
        });
        toast(action === "enable" ? "账号已启用" : "账号已禁用", "ok");
        renderRoute();
      } catch (error) {
        toast(error.message, "error");
      }
    }
  }

  function openAddAccount() {
    const region = state.accountRegion;
    const provider = PROVIDERS[state.provider] || PROVIDERS.codearts;
    const modal = openModal({
      title: `添加 ${provider.label} 账号`,
      body: `
        <p class="muted">${esc(provider.siteNote)}</p>
        <label>站点</label>
        <div class="segmented" id="flow-region">
          <button data-region="cn" class="${region === "cn" ? "active" : ""}">CN 中国站</button>
          <button data-region="intl" class="${region === "intl" ? "active" : ""}" ${provider.cnLoginOnly ? `disabled title="${esc(provider.intlDisabledNote || "该 Provider 只提供 CN 站点")}"` : ""}>Intl 国际站</button>
        </div>
        ${state.provider === "qoder"
          ? `<p class="hint">Qoder Intl 授权流程尚未用真实账号实测；失败时请改用 CN 站点。</p>`
          : ""}
        ${provider.cnLoginOnly
          ? `<p class="hint">${esc(provider.regionHint || "该 Provider 仅 CN 站点提供已验证的授权入口。")}</p>`
          : ""}
        ${provider.sessionImport
          ? `<details class="token-fallback"${provider.browserAuth ? "" : " open"}>
               <summary>${provider.browserAuth ? `或手动粘贴${esc(provider.sessionLabel)}` : esc(provider.sessionLabel)}</summary>
               <label>${esc(provider.sessionLabel)}<input id="flow-session" spellcheck="false" autocomplete="off" placeholder="${esc(provider.sessionPlaceholder)}"></label>
               ${provider.sessionUserId
                 ? `<label>用户 ID（可选）<input id="flow-userid" spellcheck="false" autocomplete="off" placeholder="填了就能把新会话绑到同一账号"></label>`
                 : ""}
               <p class="hint">${esc(provider.sessionHint)}</p>
               <button class="btn" type="button" id="flow-import-session">导入${esc(provider.sessionLabel)}</button>
             </details>`
          : ""}
        ${provider.cookieImport
          ? `<label>Cookie 串<textarea id="flow-cookies" rows="3" spellcheck="false" placeholder="sessionid=...; ttwid=...; passport_csrf_token=..."></textarea></label>
             <label>device_id（必需）<input id="flow-device-id" spellcheck="false" placeholder="桌面端请求参数里的 device_id"></label>
             <label>web_id（必需）<input id="flow-web-id" spellcheck="false" placeholder="桌面端请求参数里的 web_id"></label>
             <label>fp（必需）<input id="flow-fp" spellcheck="false" placeholder="桌面端请求参数里的 fp"></label>
             <p class="hint">这三个设备参数必须来自你自己的登录：上游会把陌生设备当成风控信号（710022004），PolyGate 不会替你生成。</p>`
          : ""}
        ${provider.tokenImport
          ? `<label>登录令牌<textarea id="flow-token" rows="3" spellcheck="false" placeholder="Em9xR4:eyJhbGciOi..."></textarea></label>
             <label>deviceId（可选）<input id="flow-ta-device" spellcheck="false" placeholder="device-meta.json 的 deviceId"></label>
             <label>installId（可选）<input id="flow-ta-install" spellcheck="false" placeholder="device-meta.json 的 installId"></label>
             <p class="hint">令牌在 <code>~/.local/share/TeleAgent/users/v1_public_*/app-auth/token.json</code>（v10 加密），可用 tools/teleagent-extract.cmd 一键导出。上游实测不校验设备标识，但客户端会携带，建议一并导入。</p>`
          : ""}
        ${provider.oauthPairImport
          ? `<details class="token-fallback"${provider.browserAuth ? "" : " open"}>
               <summary>${provider.browserAuth ? "或手动粘贴 OAuth 令牌" : "OAuth 令牌"}</summary>
               <label>access token<textarea id="flow-access-token" rows="2" spellcheck="false" placeholder="eyJhbGciOi..."></textarea></label>
               <label>refresh token<input id="flow-refresh-token" spellcheck="false" autocomplete="off" placeholder="ory_rt_..."></label>
               <label>到期时间（可选）<input id="flow-expires-at" spellcheck="false" placeholder="2026-12-06T07:14:47.365Z 或 Unix 秒"></label>
               <p class="hint">令牌在 <code>%APPDATA%/QwenWorkCN/auth-v2.dat</code>（v10 加密），可用 tools/qwenwork-extract.cmd 一键导出。</p>
               <button class="btn" type="button" id="flow-import-pair">导入这对令牌</button>
             </details>`
          : ""}
        ${provider.ptKeyImport
          ? `<details class="token-fallback"${provider.browserAuth ? "" : " open"}>
               <summary>${provider.browserAuth ? "或手动粘贴 pt_key" : "pt_key"}</summary>
               <label>pt_key（auth.json 的 tokens.access_token）<textarea id="flow-pt-key" rows="3" spellcheck="false" placeholder="MTc5NjI2...cmJR"></textarea></label>
               <label>tenant（可选）<input id="flow-tenant" spellcheck="false" autocomplete="off" placeholder="tenant_jd_..."></label>
               <label>login_type（可选）<input id="flow-login-type" spellcheck="false" autocomplete="off" placeholder="PIN_JD_CLOUD"></label>
               <p class="hint">在 <code>~/.joycode/auth.json</code> 取 <code>tokens.access_token</code>（与 refresh_token 相同）、<code>tenant</code>、<code>login_type</code>。不填可默认 JD / PIN_JD_CLOUD。</p>
               <button class="btn" type="button" id="flow-import-ptkey">导入 pt_key</button>
             </details>`
          : ""}
        ${provider.lingxiAuth
          ? `<div id="lingxi-auth">
               <div class="segmented" id="lingxi-mode">
                 <button data-mode="qr" class="active">扫码登录</button>
                 <button data-mode="sms">手机验证码</button>
               </div>
               <div id="lingxi-qr" class="lingxi-pane">
                 <button class="btn" type="button" id="lingxi-qr-start">生成二维码</button>
                 <div id="lingxi-qr-box" class="muted"></div>
               </div>
               <div id="lingxi-sms" class="lingxi-pane" style="display:none">
                 <label>手机号<input id="lingxi-phone" spellcheck="false" autocomplete="off" placeholder="11 位手机号"></label>
                 <button class="btn" type="button" id="lingxi-sms-send">发送验证码</button>
                 <label>验证码<input id="lingxi-sms-code" spellcheck="false" autocomplete="off" placeholder="6 位短信验证码"></label>
                 <button class="btn primary" type="button" id="lingxi-sms-login">登录</button>
               </div>
               <div id="lingxi-status" class="muted"></div>
             </div>`
          : ""}
        ${provider.seedImport
          ? (provider.authPath === "dumate"
              ? `<label>种子（key=value 行）<textarea id="flow-seed" rows="6" spellcheck="false" autocomplete="off" placeholder="access_token=99a56bbf-...&#10;account_id=94e28884...&#10;device_id=1|windows....&#10;console_cookie=BDUSS=...; bce-user-info=...&#10;expires_at=1796..."></textarea></label>
                 <p class="hint">DuMate 的 bearer 从桌面客户端进程内存取（约 18 小时有效）。access_token 必填；account_id / device_id 建议带上（对应 X-Dumate-Account-Id / X-Dumate-Device-Id）；console_cookie（完整 Cookie 头，含 bce-user-info）建议必填：显示积分、启用签到（+500 分，Baidu points 账），并让网关自动续 bearer（临近过期重换，不必每天重导）；expires_at 是 epoch 秒，可省。</p>`
              : `<details class="token-fallback">
                 <summary>或手动粘贴种子（桌面端 auth-session）</summary>
                 <label>种子（key=value 行）<textarea id="flow-seed" rows="7" spellcheck="false" autocomplete="off" placeholder="account=13616509143&#10;access_token=v2_agent_...&#10;access_expires_at=...&#10;refresh_token=v2_agent_...&#10;refresh_expires_at=..."></textarea></label>
                 <p class="hint">从桌面客户端 SSO 登录环境导出：account/access_token/access_expires_at/refresh_token/refresh_expires_at 五行。access 约 2 小时、refresh 约 48 小时；每次刷新轮换两枚令牌。短信登录产出的令牌可能没有模型通道，会被探活挡下。</p>
                 <button class="btn" type="button" id="lingxi-import-seed">导入种子</button>
               </details>`)
          : ""}
        ${provider.needsDeviceIds
          ? `<details${provider.deviceIdsOptional ? "" : " open"}>
               <summary>设备标识 machineId / deviceId（${provider.deviceIdsOptional ? "可选，留空自动生成" : "必填"}）</summary>
               <label>machineId（客户端 machine id）<input id="flow-machine" maxlength="128" spellcheck="false" placeholder="留空则自动生成；或填本机 Trae 的 telemetry.machineId（64 位十六进制）"></label>
               <label>deviceId（客户端 device id）<input id="flow-device" maxlength="128" spellcheck="false" placeholder="留空则自动生成；或填本机 Trae 的 deviceId（通常纯数字）"></label>
               <p class="hint">${provider.deviceIdsOptional
                 ? "留空时网关为本次登录随机生成一对 hex32（仅作推理请求头，登录不校验），随该账号凭据保存；填写时须为字母/数字/-/_。"
                 : "PolyGate 不会生成设备标识，也不会修改浏览器指纹；这两个值只随该账号凭据保存。"}</p>
             </details>`
          : ""}
        ${provider.switchAccount
          ? `<label class="check"><input type="checkbox" id="flow-switch"> 先退出当前华为云会话（添加另一个账号时勾选，否则会直接复用浏览器里的账号）</label>`
          : ""}
        <label>账号名称（可选）<input id="flow-name" maxlength="64" placeholder="例如：主账号"></label>
        <div id="flow-status" class="muted"></div>`,
      actions: [
        { label: "取消", onClick: cancelFlowAndClose },
        { label: provider.startLabel, primary: true, onClick: () => startAuthFlow(modal) },
      ],
    });
    let selected = region;
    const pairButton = $("#flow-import-pair", modal);
    if (pairButton) {
      pairButton.addEventListener("click", () => importOAuthPair(modal, provider));
    }
    const ptKeyButton = $("#flow-import-ptkey", modal);
    if (ptKeyButton) {
      ptKeyButton.addEventListener("click", () => importPtKey(modal, provider));
    }
    const sessionButton = $("#flow-import-session", modal);
    if (sessionButton) {
      sessionButton.addEventListener("click", () => importSession(modal, provider));
    }
    bindLingxiControls(modal, provider);
    $$("#flow-region button", modal).forEach((button) =>
      button.addEventListener("click", () => {
        selected = button.dataset.region;
        $$("#flow-region button", modal).forEach((item) => item.classList.toggle("active", item === button));
      }),
    );
    modal.provider = provider;
    modal.flowRegion = () => selected;
  }

  function importedSessionSummary(result) {
    if (result && typeof result.models === "number") {
      return `（${result.models} 个模型，重启网关后进入 /v1/models）`;
    }
    return "";
  }

  async function importSession(modal, provider) {
    const status = $("#flow-status", modal);
    const session = $("#flow-session", modal).value.trim();
    const useridNode = $("#flow-userid", modal);
    const userid = useridNode ? useridNode.value.trim() : "";
    const name = $("#flow-name", modal).value.trim();
    if (!new RegExp(provider.sessionPattern).test(session)) {
      status.textContent = "格式不对：请粘贴一整串令牌，不含空格。";
      return;
    }
    status.textContent = `正在向 ${provider.label} 校验令牌…`;
    try {
      const result = await api(`/admin/api/auth/${provider.sessionPath}/session`, {
        method: "POST",
        body: JSON.stringify({ session, userid: userid || null, name: name || null }),
      });
      toast(`${provider.successToast}${importedSessionSummary(result)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      status.textContent = error.message;
    }
  }

  async function importCookieLogin(modal, provider) {
    const status = $("#flow-status", modal);
    const cookies = $("#flow-cookies", modal).value.trim();
    const deviceId = $("#flow-device-id", modal).value.trim();
    const webId = $("#flow-web-id", modal).value.trim();
    const fp = $("#flow-fp", modal).value.trim();
    const name = $("#flow-name", modal).value.trim();
    if (!cookies.includes("sessionid")) {
      status.textContent = "Cookie 串里必须包含 sessionid。";
      return;
    }
    if (!deviceId || !webId || !fp) {
      status.textContent = "device_id / web_id / fp 都必须填：网关不会替你生成设备身份。";
      return;
    }
    status.textContent = `正在向 ${provider.label} 校验登录态…`;
    try {
      const result = await api(`/admin/api/auth/${provider.sessionPath}/session`, {
        method: "POST",
        body: JSON.stringify({
          cookies,
          device_id: deviceId,
          web_id: webId,
          fp,
          name: name || null,
        }),
      });
      toast(`${provider.successToast}${importedSessionSummary(result)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      status.textContent = error.message;
    }
  }

  async function importTokenLogin(modal, provider) {
    const status = $("#flow-status", modal);
    const token = $("#flow-token", modal).value.trim();
    const deviceId = $("#flow-ta-device", modal).value.trim();
    const installId = $("#flow-ta-install", modal).value.trim();
    const name = $("#flow-name", modal).value.trim();
    if (!token.includes(":") || token.split(".").length < 3 || /\s/.test(token)) {
      status.textContent = "令牌格式不对：应为 <租户>:<JWT>，一整行、不含空格。";
      return;
    }
    status.textContent = `正在向 ${provider.label} 校验令牌…`;
    try {
      const result = await api(`/admin/api/auth/${provider.sessionPath}/session`, {
        method: "POST",
        body: JSON.stringify({
          token,
          device_id: deviceId || null,
          install_id: installId || null,
          name: name || null,
        }),
      });
      await refreshModelsQuietly();
      toast(`${provider.successToast}${importedSessionSummary(result)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      status.textContent = error.message;
    }
  }

  async function importOAuthPair(modal, provider) {
    const status = $("#flow-status", modal);
    const accessToken = $("#flow-access-token", modal).value.trim();
    const refreshToken = $("#flow-refresh-token", modal).value.trim();
    const expiresRaw = $("#flow-expires-at", modal).value.trim();
    const name = $("#flow-name", modal).value.trim();
    if (!accessToken || /\s/.test(accessToken)) {
      status.textContent = "access token 格式不对：应为一整行 JWT，不含空格。";
      return;
    }
    if (!refreshToken || /\s/.test(refreshToken)) {
      status.textContent = "refresh token 格式不对：应为一整行，不含空格。";
      return;
    }
    let expiresAt = 0;
    if (expiresRaw) {
      if (/^\d+$/.test(expiresRaw)) {
        expiresAt = Number(expiresRaw);
      } else {
        const millis = Date.parse(expiresRaw);
        if (!Number.isFinite(millis)) {
          status.textContent = "到期时间无法解析：填 ISO 时间或 Unix 秒，也可以留空。";
          return;
        }
        expiresAt = Math.floor(millis / 1000);
      }
    }
    status.textContent = `正在向 ${provider.label} 校验令牌…`;
    try {
      const result = await api(`/admin/api/auth/${provider.sessionPath}/session`, {
        method: "POST",
        body: JSON.stringify({
          access_token: accessToken,
          refresh_token: refreshToken,
          expires_at: expiresAt || null,
          name: name || null,
        }),
      });
      await refreshModelsQuietly();
      toast(`${provider.successToast}${importedSessionSummary(result)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      status.textContent = error.message;
    }
  }

  async function importPtKey(modal, provider) {
    const status = $("#flow-status", modal);
    const ptKey = $("#flow-pt-key", modal).value.trim();
    const tenant = $("#flow-tenant", modal).value.trim();
    const loginType = $("#flow-login-type", modal).value.trim();
    const name = $("#flow-name", modal).value.trim();
    if (!ptKey || /\s/.test(ptKey)) {
      status.textContent = "请粘贴一行 pt_key，不要包含空格。";
      return;
    }
    status.textContent = "正在向 JoyCode 校验 pt_key…";
    try {
      const result = await api(`/admin/api/auth/${provider.sessionPath}/session`, {
        method: "POST",
        body: JSON.stringify({
          pt_key: ptKey,
          tenant: tenant || null,
          login_type: loginType || null,
          name: name || null,
        }),
      });
      await refreshModelsQuietly();
      toast(`${provider.successToast}${importedSessionSummary(result)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      status.textContent = error.message;
    }
  }

  async function importLingxiSeed(modal, provider) {
    const status = $("#flow-status", modal);
    const seed = $("#flow-seed", modal).value.trim();
    const name = $("#flow-name", modal).value.trim();
    if (!/^access_token=/m.test(seed) && !/^token=/m.test(seed)) {
      status.textContent = "种子需要包含 access_token 行。";
      return;
    }
    if (provider.authPath !== "dumate" && !/^refresh_token=/m.test(seed)) {
      status.textContent = "种子需要包含 access_token 与 refresh_token 两行。";
      return;
    }
    status.textContent = `正在向 ${provider.label} 校验种子…`;
    try {
      const result = await api(`/admin/api/auth/${provider.sessionPath}/session`, {
        method: "POST",
        body: JSON.stringify({ seed, name: name || null }),
      });
      await refreshModelsQuietly();
      toast(`${provider.successToast}${importedSessionSummary(result)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      status.textContent = error.message;
    }
  }

  async function refreshModelsQuietly() {
    try {
      await api("/admin/api/models/refresh", { method: "POST" });
    } catch (_) {
      // The models page has its own refresh button; import already succeeded.
    }
  }

  // ---- Lingxi: QR scan / SMS (two sub-flows) ----
  function bindLingxiControls(modal, provider) {
    if (!provider.lingxiAuth) return;
    const status = $("#lingxi-status", modal);
    const qrPane = $("#lingxi-qr", modal);
    const smsPane = $("#lingxi-sms", modal);
    let qrTimer = null;
    let smsFlowId = null;

    $$("#lingxi-mode button", modal).forEach((button) =>
      button.addEventListener("click", () => {
        $$("#lingxi-mode button", modal).forEach((b) => b.classList.toggle("active", b === button));
        const qr = button.dataset.mode === "qr";
        qrPane.style.display = qr ? "" : "none";
        smsPane.style.display = qr ? "none" : "";
      }),
    );
    const seedBtn = $("#lingxi-import-seed", modal);
    if (seedBtn) seedBtn.addEventListener("click", () => importLingxiSeed(modal, provider));

    const finish = () => {
      clearInterval(qrTimer);
      qrTimer = null;
      toast(provider.successToast, "ok");
      closeModal();
      renderRoute();
    };

    $("#lingxi-qr-start", modal).addEventListener("click", async () => {
      clearInterval(qrTimer);
      status.textContent = "正在生成二维码…";
      try {
        const result = await api("/admin/api/auth/lingxi/qr/start", {
          method: "POST",
          body: JSON.stringify({ name: $("#flow-name", modal).value.trim() || null }),
        });
        const flow = result.flow || {};
        const img = result.qr_code_base64
          ? `<img alt="二维码" style="width:180px;height:180px" src="${result.qr_code_base64.startsWith("data:") ? "" : "data:image/png;base64,"}${esc(result.qr_code_base64)}">`
          : `<a href="${esc(result.qr_code_url || "")}" target="_blank" rel="noreferrer">打开二维码链接</a>`;
        $("#lingxi-qr-box", modal).innerHTML = `${img}<div class="tiny">用灵犀App/微信扫码后在此等待…</div>`;
        status.textContent = "等待扫码…";
        const flowId = flow.flow_id;
        qrTimer = setInterval(async () => {
          try {
            const view = await api(`/admin/api/auth/lingxi/${encodeURIComponent(flowId)}`);
            if (view.status === "succeeded") return finish();
            if (["failed", "cancelled", "expired"].includes(view.status)) {
              clearInterval(qrTimer);
              qrTimer = null;
              status.textContent = view.error || "扫码登录未完成，请重试。";
            } else {
              status.textContent = "已扫码，等待确认…";
            }
          } catch (error) {
            if (error.status === 401) {
              clearInterval(qrTimer);
              qrTimer = null;
            }
          }
        }, 1600);
      } catch (error) {
        status.textContent = error.message;
      }
    });

    $("#lingxi-sms-send", modal).addEventListener("click", async () => {
      const phone = $("#lingxi-phone", modal).value.trim();
      status.textContent = "正在发送验证码…";
      try {
        const view = await api("/admin/api/auth/lingxi/sms/start", {
          method: "POST",
          body: JSON.stringify({ phone, name: $("#flow-name", modal).value.trim() || null }),
        });
        smsFlowId = view.flow_id;
        status.textContent = "验证码已发送，请查收短信。";
      } catch (error) {
        status.textContent = error.message;
      }
    });

    $("#lingxi-sms-login", modal).addEventListener("click", async () => {
      if (!smsFlowId) {
        status.textContent = "请先发送验证码。";
        return;
      }
      const code = $("#lingxi-sms-code", modal).value.trim();
      status.textContent = "正在登录…";
      try {
        const view = await api(
          `/admin/api/auth/lingxi/${encodeURIComponent(smsFlowId)}/complete`,
          { method: "POST", body: JSON.stringify({ code }) },
        );
        if (view.status === "succeeded") return finish();
        status.textContent = view.error || "登录未完成。";
      } catch (error) {
        status.textContent = error.message;
      }
    });
  }

  function startLingxiAuth(modal) {
    // The dedicated control panel (QR / SMS) drives the actual login; clicking
    // the primary button just nudges the operator to pick a mode.
    const status = $("#lingxi-status", modal) || $("#flow-status", modal);
    status.textContent = "选择「扫码登录」或「手机验证码」开始。";
  }

  async function startAuthFlow(modal) {
    const provider = modal.provider || PROVIDERS[state.provider] || PROVIDERS.codearts;
    const status = $("#flow-status", modal);
    if (provider.ptKeyImport && !provider.browserAuth) {
      return importPtKey(modal, provider);
    }
    if (provider.lingxiAuth) {
      return startLingxiAuth(modal, provider);
    }
    if (provider.seedImport) {
      return importLingxiSeed(modal, provider);
    }
    // A provider that supports the browser flow uses it as the primary action;
    // the manual token fields (if any) are a fallback wired to their own button.
    if (provider.oauthPairImport && !provider.browserAuth) {
      return importOAuthPair(modal, provider);
    }
    if (provider.cookieImport) {
      return importCookieLogin(modal, provider);
    }
    if (provider.tokenImport) {
      return importTokenLogin(modal, provider);
    }
    if (provider.sessionImport && !provider.browserAuth) {
      return importSession(modal, provider);
    }
    const region = provider.cnLoginOnly ? "cn" : modal.flowRegion();
    const name = $("#flow-name", modal).value.trim();
    const body = { region, name: name || null };
    if (provider.needsDeviceIds) {
      const machine = $("#flow-machine", modal).value.trim();
      const device = $("#flow-device", modal).value.trim();
      // Both ids are optional. When provided they must be opaque tokens, the
      // same shape the gateway accepts; a blank field is simply omitted.
      const safeId = /^[A-Za-z0-9_-]{1,128}$/;
      if (machine && !safeId.test(machine)) {
        status.textContent = "machineId 只能包含字母、数字、- 和 _。";
        return;
      }
      if (device && !safeId.test(device)) {
        status.textContent = "deviceId 只能包含字母、数字、- 和 _。";
        return;
      }
      if (machine) body.machine_id = machine;
      if (device) body.device_id = device;
    }
    if (provider.switchAccount) {
      const toggle = $("#flow-switch", modal);
      body.switch_account = Boolean(toggle && toggle.checked);
    }
    status.textContent = "正在创建授权流程…";
    const popup = window.open("about:blank", `polygate-${provider.authPath}-auth`, "width=560,height=760");
    try {
      const flow = await api(`/admin/api/auth/${provider.authPath}/start`, {
        method: "POST",
        body: JSON.stringify(body),
      });
      state.flow = flow;
      state.flowKind = provider.authPath;
      state.flowPopup = popup;
      if (popup) {
        popup.location.href = flow.authorize_url;
      }
      const link = `<a href="${esc(flow.authorize_url)}" target="_blank" rel="noreferrer">打开授权页面</a>`;
      if (provider.pasteCallback) {
        status.innerHTML = `${provider.autoCheckNote || ""} ${link}
          <label>回调链接<input id="flow-callback-url" spellcheck="false" autocomplete="off" placeholder="授权完成后，从浏览器地址栏复制完整链接"></label>
          <button class="btn primary" type="button" id="flow-complete">完成授权</button>
          <div id="flow-paste-hint" class="muted" role="status"></div>`;
        $("#flow-complete").addEventListener("click", () =>
          completePasteFlow(flow.flow_id, provider),
        );
      } else {
        status.innerHTML = `${provider.autoCheckNote || "等待在官方页面完成授权…"} ${link}`;
      }
      pollFlow(flow.flow_id, provider);
    } catch (error) {
      if (popup) popup.close();
      status.textContent = error.message;
      toast(error.message, "error");
      if (String(error.message || "").includes("already in progress")) {
        const cancel = document.createElement("button");
        cancel.className = "btn";
        cancel.type = "button";
        cancel.textContent = "取消进行中的授权";
        cancel.addEventListener("click", async () => {
          cancel.disabled = true;
          try {
            await api("/admin/api/auth/active/cancel", { method: "POST" });
            status.textContent = "已取消进行中的授权，请重新点击「" + provider.startLabel + "」。";
          } catch (err) {
            cancel.disabled = false;
            status.textContent = err.message;
          }
        });
        status.appendChild(document.createElement("br"));
        status.appendChild(cancel);
      }
    }
  }

  function completePasteFlow(flowId, provider) {
    const input = $("#flow-callback-url");
    const hint = $("#flow-paste-hint");
    const url = input?.value.trim() || "";
    if (!url) {
      if (hint) hint.textContent = "请先粘贴授权完成后的回调链接。";
      return;
    }
    if (hint) hint.textContent = "正在完成授权…";
    api(`/admin/api/auth/${provider.authPath}/${encodeURIComponent(flowId)}/complete`, {
      method: "POST",
      body: JSON.stringify({ url }),
    })
      .then(() => {
        // The flow poll observes `succeeded` and closes the modal.
      })
      .catch((error) => {
        if (hint) hint.textContent = error.message;
        toast(error.message, "error");
      });
  }

  function pollFlow(flowId, provider) {
    clearInterval(state.flowTimer);
    const interval = provider.pollInterval || 1600;
    state.flowTimer = setInterval(async () => {
      try {
        const flow = await api(`/admin/api/auth/${provider.authPath}/${encodeURIComponent(flowId)}`);
        if (flow.status === "succeeded") {
          clearInterval(state.flowTimer);
          state.flowTimer = null;
          if (state.flowPopup && !state.flowPopup.closed) state.flowPopup.close();
          closeModal();
          toast(provider.successToast, "ok");
          state.accountRegion = flow.region || state.accountRegion;
          renderRoute();
        } else if (["failed", "cancelled", "expired"].includes(flow.status)) {
          clearInterval(state.flowTimer);
          state.flowTimer = null;
          const status = $("#flow-status");
          if (status) status.textContent = flow.error || `授权${flowStatusLabel(flow.status)}`;
          toast(flow.error || `授权${flowStatusLabel(flow.status)}`, "error");
        }
      } catch (error) {
        // Transient upstream failures are expected; keep polling until the flow
        // reports a terminal state. Only auth loss stops the loop.
        if (error.status === 401) {
          clearInterval(state.flowTimer);
          state.flowTimer = null;
        }
      }
    }, interval);
  }

  async function cancelFlowAndClose() {
    clearInterval(state.flowTimer);
    state.flowTimer = null;
    if (state.flowPopup && !state.flowPopup.closed) state.flowPopup.close();
    const flow = state.flow;
    const kind = state.flowKind;
    state.flow = null;
    state.flowKind = null;
    closeModal();
    if (flow && kind && ["pending", "exchanging"].includes(flow.status)) {
      try {
        await api(`/admin/api/auth/${kind}/${encodeURIComponent(flow.flow_id)}/cancel`, { method: "POST" });
      } catch (_) {
        // Flow may have completed or expired.
      }
    }
  }

  async function openAccountDetail(id) {
    let account;
    try {
      account = await api(`/admin/api/accounts/${encodeURIComponent(id)}`);
    } catch (error) {
      toast(error.message, "error");
      return;
    }
    const provider = PROVIDERS[account.kind] || PROVIDERS.codearts;
    const actions = [{ label: "关闭", onClick: closeModal }];
    if (supportsCheckin(provider, account.region)) {
      actions.push({ label: "执行签到", onClick: () => runCheckin(id) });
    }
    actions.push({ label: "检查认证", onClick: () => probeAccount(id) });
    actions.push({ label: "刷新额度", primary: true, onClick: () => refreshQuota(id) });
    const metadata = account.metadata || {};
    const details = [
      ["账号 ID", esc(account.id)],
      ["Provider", `${esc(provider.label)} · ${regionLabel(account.region)}`],
      ["认证状态", `${authBadge(account.auth_status)} ${account.auth_checked_at ? `<span class="tiny">${fmtDate(account.auth_checked_at)}</span>` : ""}`],
      ["启用状态", account.enabled ? "已启用" : "已禁用"],
      ["凭据", account.credential?.present ? `已加密保存 · revision ${esc(account.credential.revision ?? "—")}` : "未授权"],
      ["额度", quotaText(account.quota, { detail: true })],
      ...(supportsCheckin(provider, account.region)
        ? [["最近签到", account.last_checkin ? esc(checkinStatus(account.last_checkin.status).label) : "暂无"]]
        : []),
      ...(metadata.nickname ? [["昵称", esc(metadata.nickname)]] : []),
      ...(metadata.user_type ? [["账号类型", esc(metadata.user_type)]] : []),
      ...(metadata.organization_name ? [["组织", esc(metadata.organization_name)]] : []),
      ...(metadata.auth_source ? [["授权来源", esc(metadata.auth_source)]] : []),
      ["外部身份", esc(account.external_id || "—")],
      ["更新时间", fmtDate(account.updated_at)],
    ];
    openModal({
      title: account.name,
      body: `
        <dl class="kv">
          ${details.map(([key, value]) => `<dt>${esc(key)}</dt><dd>${value}</dd>`).join("")}
        </dl>
        <h3>非敏感元数据</h3>
        <pre class="json">${esc(JSON.stringify(account.metadata || {}, null, 2))}</pre>`,
      actions,
    });
  }

  async function runCheckin(id) {
    toast("正在执行今日签到…");
    try {
      const result = await api(`/admin/api/accounts/${encodeURIComponent(id)}/checkin`, {
        method: "POST",
      });
      toast(result.summary || checkinStatus(result.status).label, result.status === "failed" ? "error" : "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      toast(error.message, "error");
    }
  }

  async function probeAccount(id) {
    toast("正在请求上游检查认证状态…");
    try {
      const result = await api(`/admin/api/accounts/${encodeURIComponent(id)}/auth-status`, {
        method: "POST",
        body: JSON.stringify({ probe: true }),
      });
      toast(`认证状态：${authLabel(result.auth_status)}`, "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      toast(error.message, "error");
    }
  }

  async function refreshQuota(id) {
    toast("正在刷新额度…");
    try {
      const result = await api(`/admin/api/accounts/${encodeURIComponent(id)}/quota`, { method: "POST" });
      toast(result.unknown ? "上游未提供额度，保持未知" : "额度已刷新", "ok");
      closeModal();
      renderRoute();
    } catch (error) {
      toast(error.message, "error");
    }
  }

  async function refreshAllQuotas(button) {
    const label = button.textContent;
    button.disabled = true;
    button.textContent = "刷新中…";
    toast("正在刷新所有账号的额度…");
    try {
      const result = await api("/admin/api/quotas/refresh", { method: "POST" });
      toast(
        result.count
          ? `已刷新 ${result.count} 个账号：${result.refreshed} 个有额度 · ${result.failed} 个未知或失败`
          : "没有启用的账号",
        result.failed ? "error" : "ok",
      );
      renderRoute();
    } catch (error) {
      toast(error.message, "error");
      button.disabled = false;
      button.textContent = label;
    }
  }

  function openDeleteAccount(id) {
    openModal({
      title: "删除账号",
      body: `
        <p>删除后该账号的凭据、会话绑定、额度和签到记录会一并删除，无法撤销。</p>
        <p class="muted">请输入账号 ID 确认：<code>${esc(id)}</code></p>
        <label>账号 ID<input id="delete-confirm" autocomplete="off"></label>`,
      actions: [
        { label: "取消", onClick: closeModal },
        {
          label: "永久删除",
          danger: true,
          onClick: async () => {
            const value = $("#delete-confirm").value.trim();
            try {
              await api(`/admin/api/accounts/${encodeURIComponent(id)}?confirm=${encodeURIComponent(value)}`, {
                method: "DELETE",
              });
              closeModal();
              toast("账号已删除", "ok");
              renderRoute();
            } catch (error) {
              toast(error.message, "error");
            }
          },
        },
      ],
    });
  }

  // ---------------------------------------------------------------- read-only views

  async function renderModels(container) {
    const data = await api("/admin/api/model-routes");
    const aliases = data.aliases || [];
    const native = data.native || [];
    const providerIds = [...new Set(native.map((model) => model.provider))];

    container.innerHTML = `
      <div class="section-head">
        <h2>模型别名</h2>
        <div class="topbar-actions">
          <span class="muted">${data.discovered_at ? `目录发现于 ${fmtDate(data.discovered_at)}` : "尚未发现模型"}</span>
          <button class="btn ghost small" id="model-refresh">刷新模型</button>
          <button class="btn primary small" id="model-add" ${providerIds.length ? "" : "disabled"}>新建别名</button>
        </div>
      </div>
      <p class="muted">别名对客户端可见；同一别名可挂多个 Provider/上游模型目标。原生模型 ID 始终可用，别名不能与原生 ID 重名。同名上游模型来自多个 Provider 时需使用 <code>provider::model</code> 或建立别名。</p>
      ${aliases.length
        ? `<div class="table-wrap"><table><thead><tr><th>别名</th><th>目标</th><th>优先级 / 权重</th><th>能力</th><th>状态</th><th></th></tr></thead><tbody>
          ${aliases
            .map(
              (alias) => `<tr>
                <td><span class="strong">${esc(alias.alias)}</span><div class="tiny">${esc(alias.display_name || "")}</div></td>
                <td>
                  ${alias.targets
                    .map(
                      (target) => `<div class="tiny">
                        <span class="strong">${esc(target.provider)}</span> · ${esc(target.upstream_model)}
                        ${target.provider_enabled ? "" : '<span class="badge muted">Provider 禁用</span>'}
                        ${target.registered ? "" : '<span class="badge warn">未注册</span>'}
                      </div>`,
                    )
                    .join("")}
                </td>
                <td>${alias.targets
                  .map((target) => `<div class="tiny">P${target.priority} · W${target.weight}</div>`)
                  .join("")}</td>
                <td>${alias.targets
                  .map((target) => `<div class="tiny">${capabilityBadges(target.capabilities)}</div>`)
                  .join("")}</td>
                <td>${alias.enabled ? '<span class="badge ok">启用</span>' : '<span class="badge muted">全部禁用</span>'}</td>
                <td class="tiny">
                  ${alias.targets
                    .map(
                      (target) => `<div class="row-actions">
                        <button class="btn ghost small" data-edit="${esc(target.id)}">编辑</button>
                        <button class="btn ghost small" data-toggle="${esc(target.id)}" data-enabled="${target.enabled}">${target.enabled ? "禁用" : "启用"}</button>
                        <button class="btn ghost small danger" data-delete="${esc(target.id)}">删除</button>
                      </div>`,
                    )
                    .join("")}
                </td>
              </tr>`,
            )
            .join("")}
        </tbody></table></div>`
        : `<div class="empty"><strong>尚无别名</strong>建立别名后可以按优先级/权重在多个 Provider 之间路由。</div>`}
      <div class="section-head"><h2>原生模型</h2><span class="muted">从已启用 Provider 发现，可手动刷新</span></div>
      ${native.length
        ? `<div class="table-wrap"><table><thead><tr><th>模型 ID</th><th>上下文</th><th>可用</th></tr></thead><tbody>
          ${nativeGroups(native)
            .map(
              (group) => `<tr class="group-row"><td colspan="3">
                  <span class="strong">${esc(group.provider)}</span>
                  <span class="tiny">${esc(group.kind)} · ${esc(String(group.region || "").toUpperCase())} · ${group.models.length} 个模型</span>
                </td></tr>
                ${group.models
                  .map(
                    (model) => `<tr>
                      <td><span class="strong">${esc(model.id)}</span><div class="tiny">${esc(model.display_name || "")}</div></td>
                      <td>${model.context_window ? formatTokens(model.context_window) : "—"}</td>
                      <td>${model.available ? '<span class="badge ok">可用</span>' : '<span class="badge muted">不可用</span>'}</td>
                    </tr>`,
                  )
                  .join("")}`,
            )
            .join("")}
        </tbody></table></div>`
        : `<div class="empty"><strong>尚未发现模型</strong>模型目录从已启用且有可用账号的 Provider 读取；点击「刷新模型」可重新发现，无需重启。</div>`}`;

    const targets = aliases.flatMap((alias) =>
      alias.targets.map((target) => ({ ...target, alias: alias.alias })),
    );

    $("#model-add")?.addEventListener("click", () => {
      openModelCreate(native, providerIds);
    });
    $("#model-refresh")?.addEventListener("click", async (event) => {
      const button = event.currentTarget;
      button.disabled = true;
      button.textContent = "发现中…";
      try {
        const result = await api("/admin/api/models/refresh", { method: "POST" });
        const providers = (result.providers || []).length;
        toast(`已刷新：${result.total} 个模型 / ${providers} 个 Provider`, "ok");
        renderRoute();
      } catch (error) {
        toast(error.message, "error");
      } finally {
        button.disabled = false;
        button.textContent = "刷新模型";
      }
    });
    $$("[data-toggle]").forEach((button) =>
      button.addEventListener("click", async () => {
        const enabled = button.dataset.enabled !== "true";
        try {
          await api(`/admin/api/model-routes/${encodeURIComponent(button.dataset.toggle)}`, {
            method: "PATCH",
            body: JSON.stringify({ enabled }),
          });
          toast(enabled ? "目标已启用" : "目标已禁用", "ok");
          renderRoute();
        } catch (error) {
          toast(error.message, "error");
        }
      }),
    );
    $$("[data-delete]").forEach((button) =>
      button.addEventListener("click", async () => {
        if (!window.confirm("删除该路由目标？使用该别名的客户端会立即受影响。")) return;
        try {
          await api(`/admin/api/model-routes/${encodeURIComponent(button.dataset.delete)}`, {
            method: "DELETE",
          });
          toast("目标已删除", "ok");
          renderRoute();
        } catch (error) {
          toast(error.message, "error");
        }
      }),
    );
    $$("[data-edit]").forEach((button) =>
      button.addEventListener("click", () => {
        const target = targets.find((item) => item.id === button.dataset.edit);
        if (target) openModelEdit(target);
      }),
    );
  }

  // The API returns native models already sorted by provider; collapse
  // consecutive entries so the table shows one header per upstream.
  function nativeGroups(native) {
    const groups = [];
    for (const model of native) {
      const last = groups[groups.length - 1];
      if (last && last.provider === model.provider) {
        last.models.push(model);
      } else {
        groups.push({
          provider: model.provider,
          kind: model.kind,
          region: model.region,
          models: [model],
        });
      }
    }
    return groups;
  }

  function capabilityBadges(caps) {
    const source = caps && typeof caps === "object" ? caps : {};
    const labels = { streaming: "流式", tools: "工具", vision: "视觉", reasoning: "推理" };
    const parts = Object.entries(labels).map(([key, label]) => {
      const value = source[key];
      if (value === true) return `<span class="badge ok">${label}</span>`;
      if (value === false) return `<span class="badge muted">无${label}</span>`;
      return `<span class="badge muted">${label} 继承</span>`;
    });
    return parts.join(" ");
  }

  function capabilitySelects(prefix, caps = {}) {
    const labels = { streaming: "流式", tools: "工具调用", vision: "视觉输入", reasoning: "推理" };
    return `<div class="cap-grid">${Object.entries(labels)
      .map(
        ([key, label]) => `<label>${label}
          <select data-cap="${key}" id="${prefix}-${key}">
            <option value="" ${caps[key] === undefined || caps[key] === null ? "selected" : ""}>继承 Provider</option>
            <option value="true" ${caps[key] === true ? "selected" : ""}>强制支持</option>
            <option value="false" ${caps[key] === false ? "selected" : ""}>不支持</option>
          </select>
        </label>`,
      )
      .join("")}</div>`;
  }

  function readCapabilities(root) {
    const caps = {};
    $$("[data-cap]", root).forEach((select) => {
      if (select.value === "true") caps[select.dataset.cap] = true;
      if (select.value === "false") caps[select.dataset.cap] = false;
    });
    return caps;
  }

  function openModelCreate(native, providerIds) {
    // Suggestions follow the selected provider; the field still accepts any id.
    const byProvider = new Map();
    for (const model of native) {
      if (!byProvider.has(model.provider)) byProvider.set(model.provider, []);
      byProvider.get(model.provider).push(model.id);
    }
    const modal = openModal({
      title: "新建模型别名",
      body: `
        <label>别名<input id="model-alias" placeholder="例如 coding-fast" maxlength="64"></label>
        <label>目标 Provider
          <select id="model-provider">
            ${providerIds.map((id) => `<option value="${esc(id)}">${esc(id)}</option>`).join("")}
          </select>
        </label>
        <label>上游模型<input id="model-upstream" list="native-models" placeholder="上游模型 ID"></label>
        <datalist id="native-models"></datalist>
        <label>显示名（可选）<input id="model-display" maxlength="120"></label>
        <div class="grid two">
          <label>优先级（越大越先）<input id="model-priority" type="number" value="0" step="1"></label>
          <label>权重（≥1）<input id="model-weight" type="number" value="1" min="1" step="1"></label>
        </div>
        ${capabilitySelects("model-cap")}
        <p class="hint">不选择能力覆盖时沿用 Provider 声明；网关不会把工具/视觉请求路由到未声明的目标。</p>`,
      actions: [
        { label: "取消", onClick: closeModal },
        {
          label: "创建",
          primary: true,
          onClick: async () => {
            try {
              await api("/admin/api/model-routes", {
                method: "POST",
                body: JSON.stringify({
                  alias: $("#model-alias", modal).value.trim(),
                  provider: $("#model-provider", modal).value,
                  upstream_model: $("#model-upstream", modal).value.trim(),
                  display_name: $("#model-display", modal).value.trim() || null,
                  priority: Number($("#model-priority", modal).value || 0),
                  weight: Number($("#model-weight", modal).value || 1),
                  capabilities: readCapabilities(modal),
                }),
              });
              closeModal();
              toast("别名目标已创建", "ok");
              renderRoute();
            } catch (error) {
              toast(error.message, "error");
            }
          },
        },
      ],
    });

    const provider = $("#model-provider", modal);
    const suggestions = $("#native-models", modal);
    const syncSuggestions = () => {
      const ids = byProvider.get(provider.value) || [];
      suggestions.innerHTML = ids.map((id) => `<option value="${esc(id)}"></option>`).join("");
    };
    provider.addEventListener("change", syncSuggestions);
    syncSuggestions();
  }

  function openModelEdit(target) {
    const modal = openModal({
      title: `编辑目标 · ${target.alias}`,
      body: `
        <p class="muted">${esc(target.provider)} · ${esc(target.upstream_model)}</p>
        <label>显示名<input id="edit-display" maxlength="120" value="${esc(target.display_name || "")}"></label>
        <div class="grid two">
          <label>优先级<input id="edit-priority" type="number" step="1" value="${Number(target.priority || 0)}"></label>
          <label>权重（≥1）<input id="edit-weight" type="number" min="1" step="1" value="${Number(target.weight || 1)}"></label>
        </div>
        ${capabilitySelects("edit-cap", target.capabilities || {})}
        <label>状态
          <select id="edit-enabled">
            <option value="true" ${target.enabled ? "selected" : ""}>启用</option>
            <option value="false" ${target.enabled ? "" : "selected"}>禁用</option>
          </select>
        </label>`,
      actions: [
        { label: "取消", onClick: closeModal },
        {
          label: "保存",
          primary: true,
          onClick: async () => {
            try {
              await api(`/admin/api/model-routes/${encodeURIComponent(target.id)}`, {
                method: "PATCH",
                body: JSON.stringify({
                  display_name: $("#edit-display", modal).value.trim(),
                  priority: Number($("#edit-priority", modal).value || 0),
                  weight: Number($("#edit-weight", modal).value || 1),
                  enabled: $("#edit-enabled", modal).value === "true",
                  capabilities: readCapabilities(modal),
                }),
              });
              closeModal();
              toast("目标已更新", "ok");
              renderRoute();
            } catch (error) {
              toast(error.message, "error");
            }
          },
        },
      ],
    });
  }

  async function renderAlerts(container) {
    const data = await api("/admin/api/alerts");
    const alerts = data.alerts || [];
    const counts = data.counts || {};
    const windows = data.windows || {};
    const severityBadge = (severity) =>
      severity === "critical"
        ? '<span class="badge bad">严重</span>'
        : severity === "warning"
          ? '<span class="badge warn">警告</span>'
          : '<span class="badge muted">提示</span>';
    const ruleLabel = {
      points_expiring: "积分过期",
      token_expiring: "凭据过期",
      upstream_unstable: "上游稳定性",
    };
    const points = data.expiring_points || [];
    const credentials = data.expiring_credentials || [];
    const unstable = data.unstable_providers || [];
    container.innerHTML = `
      <div class="grid cards three">
        ${statCard("积分过期", `${counts.points_expiring || 0}`, `未来 ${windows.points_days || 7} 天内的未用积分`)}
        ${statCard("凭据过期", `${counts.token_expiring || 0}`, `未来 ${windows.token_days || 3} 天内到期`)}
        ${statCard("上游稳定性", `${counts.upstream_unstable || 0}`, `最近 ${windows.stability_hours || 24}h 错误率异常`)}
      </div>
      <div class="card">
        <div class="section-head"><h2>告警（${counts.total || 0}）</h2><span class="muted">严重 ${counts.critical || 0} 条 · 只读，不改变账号状态</span></div>
        ${alerts.length
          ? `<div class="table-wrap"><table><thead><tr><th>级别</th><th>规则</th><th>说明</th><th>对象</th></tr></thead><tbody>
            ${alerts
              .map(
                (alert) => `<tr>
                  <td>${severityBadge(alert.severity)}</td>
                  <td class="tiny">${esc(ruleLabel[alert.rule] || alert.rule)}</td>
                  <td class="tiny">${esc(alert.message)}</td>
                  <td class="tiny">${esc(alert.scope)}</td>
                </tr>`,
              )
              .join("")}
          </tbody></table></div>`
          : `<div class="empty"><strong>暂无告警</strong>积分、凭据与上游都在正常范围内。</div>`}
      </div>
      <div class="grid two">
        <div class="card">
          <h2>即将过期的积分</h2>
          ${points.length
            ? `<div class="table-wrap"><table><thead><tr><th>账号</th><th>项目</th><th>剩余</th><th>到期</th></tr></thead><tbody>
              ${points
                .map(
                  (point) => `<tr>
                    <td><span class="strong">${esc(point.account_name)}</span><div class="tiny">${esc(point.kind)}</div></td>
                    <td class="tiny">${esc(point.label)}</td>
                    <td class="tiny">${formatCredits(point.remaining)}</td>
                    <td class="tiny">${fmtDate(point.expires_at)}</td>
                  </tr>`,
                )
                .join("")}
            </tbody></table></div>`
            : `<div class="empty"><strong>没有即将过期的积分</strong>当前额度快照里没有 7 天内到期的余额。</div>`}
        </div>
        <div class="card">
          <h2>即将过期的登录凭据</h2>
          ${credentials.length
            ? `<div class="table-wrap"><table><thead><tr><th>账号</th><th>Provider</th><th>到期</th></tr></thead><tbody>
              ${credentials
                .map(
                  (item) => `<tr>
                    <td><span class="strong">${esc(item.account_name)}</span><div class="tiny">${esc(item.account_id.slice(0, 8))}</div></td>
                    <td class="tiny">${esc(item.kind)}${item.renewable ? ' · 自动续期' : ''}</td>
                    <td class="tiny">${fmtDate(item.expires_at)}</td>
                  </tr>`,
                )
                .join("")}
            </tbody></table></div>`
            : `<div class="empty"><strong>没有即将过期的凭据</strong>令牌要么没有到期时间，要么还在安全窗口内。</div>`}
        </div>
      </div>
      <div class="card">
        <div class="section-head"><h2>上游稳定性</h2><span class="muted">最近 ${windows.stability_hours || 24}h 请求日志</span></div>
        ${unstable.length
          ? `<div class="table-wrap"><table><thead><tr><th>Provider</th><th>请求</th><th>失败</th><th>错误率</th><th>平均延迟</th><th>最近成功</th></tr></thead><tbody>
            ${unstable
              .map(
                (stat) => `<tr>
                  <td class="tiny">${esc(stat.provider)}</td>
                  <td class="tiny">${stat.requests}</td>
                  <td class="tiny">${stat.failures}</td>
                  <td class="tiny">${stat.requests ? ((stat.failures / stat.requests) * 100).toFixed(0) + "%" : "—"}</td>
                  <td class="tiny">${Math.round(stat.avg_latency_ms || 0)} ms</td>
                  <td class="tiny">${stat.last_success_at ? fmtDate(stat.last_success_at) : "从未成功"}</td>
                </tr>`,
              )
              .join("")}
          </tbody></table></div>`
          : `<div class="empty"><strong>上游稳定</strong>窗口内没有错误率异常或零成功的渠道。</div>`}
      </div>`;
  }

  async function renderLogs(container) {
    const data = await api("/admin/api/logs?limit=200");
    const items = data.items || [];
    const retention = Number(data.retention_days) > 0 ? Number(data.retention_days) : null;
    container.innerHTML = `
      <div class="section-head">
        <h2>请求日志</h2>
        <span class="muted">仅记录路由元数据；不保存提示词、消息内容、工具参数或凭据</span>
      </div>
      <div class="card">
        <h2>清理策略</h2>
        <div class="inline-form">
          <label>保留天数<input id="log-days" type="number" min="1" value="${retention || 30}"></label>
          <button class="btn small" id="log-purge">清理更早记录</button>
          <button class="btn small danger" id="log-clear">清空全部</button>
        </div>
        <p class="hint">${retention
          ? `自动清理已开启：启动时和每 6 小时删除 ${retention} 天前的记录（配置项 metrics.log_retention_days）。`
          : "未开启自动清理：在 [metrics] 设置 log_retention_days 后重启生效；下方按钮按输入天数手动清理。"}</p>
      </div>
      ${items.length
        ? `<div class="table-wrap"><table><thead><tr><th>时间</th><th>Provider / 账号</th><th>模型</th><th>API</th><th>状态</th><th>错误</th><th>延迟</th><th>Tokens</th></tr></thead><tbody>
          ${items
            .map(
              (item) => `<tr>
                <td class="tiny">${fmtDate(item.created_at)}</td>
                <td>${esc(item.provider || item.provider_kind)}<div class="tiny">${esc(item.account_id ? item.account_id.slice(0, 8) : "—")} · ${regionLabel(item.region)}</div></td>
                <td>${esc(item.model || "—")}<div class="tiny">${esc(item.upstream_model || "")}</div></td>
                <td class="tiny">${esc(item.api)}${item.stream ? " · 流式" : ""}</td>
                <td>${item.http_status < 400 ? `<span class="badge ok">${item.http_status}</span>` : `<span class="badge bad">${item.http_status}</span>`}</td>
                <td class="tiny">${esc(item.error_category || "—")}</td>
                <td class="tiny">${item.latency_ms} ms</td>
                <td class="tiny">${formatTokens(item.input_tokens)} / ${formatTokens(item.output_tokens)}</td>
              </tr>`,
            )
            .join("")}
        </tbody></table></div>`
        : `<div class="empty"><strong>暂无请求日志</strong>通过 /v1 调用后会在这里出现（不含请求内容）。</div>`}`;

    $("#log-purge")?.addEventListener("click", async () => {
      const days = Number($("#log-days").value || 0);
      if (days <= 0) return toast("请输入大于 0 的天数", "error");
      try {
        const result = await api("/admin/api/logs/purge", {
          method: "POST",
          body: JSON.stringify({ older_than_days: days }),
        });
        toast(`已清理 ${result.deleted} 条记录`, "ok");
        renderRoute();
      } catch (error) {
        toast(error.message, "error");
      }
    });
    $("#log-clear")?.addEventListener("click", async () => {
      if (!window.confirm("清空全部请求日志？此操作不可恢复。")) return;
      try {
        const result = await api("/admin/api/logs/purge", {
          method: "POST",
          body: JSON.stringify({ all: true }),
        });
        toast(`已删除 ${result.deleted} 条记录`, "ok");
        renderRoute();
      } catch (error) {
        toast(error.message, "error");
      }
    });
  }


  async function renderCheckins(container) {
    const data = await api("/admin/api/checkins");
    container.innerHTML = `
      <div class="section-head">
        <div>
          <h2>签到记录</h2>
          <p class="muted">「一键签到」会为所有启用且已授权的账号各执行一次，当天已签到的按已签处理；
            单个账号也可以在「账号管理 → 详情 → 执行签到」中触发。结果为「结果未知」表示签到请求
            没有拿到上游回执，点「确认结果」只向上游查询状态，不会重复领取。</p>
        </div>
        <button class="btn primary" id="run-all-checkins">一键签到</button>
      </div>
      ${data.items.length
        ? `<div class="table-wrap"><table><thead><tr><th>账号</th><th>Provider</th><th>支持签到</th><th>最近签到</th><th>结果</th><th>时间</th><th></th></tr></thead><tbody>
          ${data.items
            .map(
              (item) => `<tr>
                <td><span class="strong">${esc(item.account_name)}</span><div class="tiny">${esc(item.account_id.slice(0, 8))}</div></td>
                <td>${esc(item.kind)} · ${regionLabel(item.region)}</td>
                <td>${item.supported ? "是" : "否"}</td>
                <td>${item.last ? checkinStatus(item.last.status).badge : '<span class="badge muted">暂无</span>'}</td>
                <td class="tiny">${esc(item.last?.summary || "—")}</td>
                <td class="tiny">${item.last ? fmtDate(item.last.completed_at) : "—"}</td>
                <td>${item.last?.status === "unknown"
                  ? `<button class="btn small" data-confirm-checkin="${esc(item.account_id)}">确认结果</button>`
                  : ""}</td>
              </tr>`,
            )
            .join("")}
        </tbody></table></div>`
        : `<div class="empty"><strong>暂无账号</strong>添加账号后才能展示签到记录。</div>`}`;

    $("#run-all-checkins")?.addEventListener("click", (event) => runAllCheckins(event.currentTarget));
    $$("[data-confirm-checkin]", container).forEach((button) =>
      button.addEventListener("click", () => confirmCheckin(button.dataset.confirmCheckin, button)),
    );
  }

  async function confirmCheckin(id, button) {
    button.disabled = true;
    button.textContent = "确认中…";
    toast("正在向上游确认今天的签到结果…");
    try {
      const result = await api(`/admin/api/accounts/${encodeURIComponent(id)}/checkin`, {
        method: "POST",
      });
      toast(result.summary || checkinStatus(result.status).label, result.status === "failed" ? "error" : "ok");
      renderRoute();
    } catch (error) {
      toast(error.message, "error");
      button.disabled = false;
      button.textContent = "确认结果";
    }
  }

  async function runAllCheckins(button) {
    button.disabled = true;
    button.textContent = "签到中…";
    toast("正在为所有已授权账号执行签到…");
    try {
      const result = await api("/admin/api/checkins", { method: "POST" });
      const counts = new Map();
      for (const item of result.items || []) {
        counts.set(item.status, (counts.get(item.status) || 0) + 1);
      }
      const parts = [...counts].map(([status, count]) => `${checkinStatus(status).label} ${count}`);
      toast(
        result.count ? `已处理 ${result.count} 个账号：${parts.join(" · ")}` : "没有可签到的账号",
        counts.has("failed") ? "error" : "ok",
      );
      renderRoute();
    } catch (error) {
      toast(error.message, "error");
      button.disabled = false;
      button.textContent = "一键签到";
    }
  }

  async function renderUsage(container) {
    const data = await api("/admin/api/usage");
    const summary = data.summary;
    container.innerHTML = `
      <div class="grid cards">
        ${statCard("请求数", String(summary.requests), "全部已记录请求")}
        ${statCard("输入 Tokens", formatTokens(summary.input_tokens), "来自上游 usage")}
        ${statCard("输出 Tokens", formatTokens(summary.output_tokens), "来自上游 usage")}
        ${statCard("记录条数", String(data.items.length), "最近 20 条")}
      </div>
      ${data.items.length
        ? `<div class="table-wrap"><table><thead><tr><th>时间</th><th>Provider</th><th>模型</th><th>状态</th><th>输入</th><th>输出</th></tr></thead><tbody>
          ${data.items
            .map(
              (item) => `<tr><td class="tiny">${fmtDate(item.created_at)}</td><td>${esc(item.provider_kind)}</td>
                <td>${esc(item.model || "—")}</td><td>${esc(item.status)}</td>
                <td>${formatTokens(item.input_tokens)}</td><td>${formatTokens(item.output_tokens)}</td></tr>`,
            )
            .join("")}
        </tbody></table></div>`
        : `<div class="empty"><strong>暂无用量</strong>通过 /v1/chat/completions 调用后会记录在这里。</div>`}`;
  }

  async function renderSettings(container) {
    const bootstrap = state.bootstrap || {};
    const providers = await api("/admin/api/providers")
      .then((data) => data.items || [])
      .catch(() => []);
    const keyData = await api("/admin/api/api-keys").catch(() => ({
      items: [],
      config: {},
      enabled_keys: 0,
    }));
    const configUsage = keyData.config || {};
    const keyRows = (keyData.items || [])
      .map(
        (item) => `<tr>
          <td><span class="strong">${esc(item.name)}</span><div class="tiny">${esc(item.prefix)}</div></td>
          <td>${item.enabled ? '<span class="badge ok">启用</span>' : '<span class="badge muted">停用</span>'}</td>
          <td>${Number(item.requests || 0)}</td>
          <td class="tiny">${formatTokens(item.input_tokens)} / ${formatTokens(item.output_tokens)}</td>
          <td class="tiny">${item.last_used_at ? fmtDate(item.last_used_at) : "—"}</td>
          <td class="tiny">${fmtDate(item.created_at)}</td>
          <td><button class="btn small" data-delete-key="${esc(item.id)}" data-key-name="${esc(item.name)}">删除</button></td>
        </tr>`,
      )
      .join("");
    container.innerHTML = `
      ${state.newApiKey
        ? `<div class="card">
            <h2>新密钥（只显示一次）</h2>
            <p class="hint">复制保存；刷新或离开页面后无法再次查看。客户端把这段填进 API Key。</p>
            <label>${esc(state.newApiKey.name)}<input id="new-api-key" readonly value="${esc(state.newApiKey.key)}"></label>
            <button class="btn" id="copy-new-key">复制</button>
            <button class="btn" id="dismiss-new-key">我已保存</button>
          </div>`
        : ""}
      <div class="grid two">
        <div class="card">
          <h2>实例</h2>
          <dl class="kv">
            <dt>版本</dt><dd>${esc(bootstrap.version || "—")}</dd>
            <dt>管理员</dt><dd>${esc(state.user || "admin")}</dd>
            <dt>CodeArts 回调</dt><dd>${esc(bootstrap.oauth_callback_url || "—")}</dd>
            <dt>初始化限制</dt><dd>${bootstrap.setup_local_only ? "仅本机 loopback" : "允许远程（需自行保证 HTTPS）"}</dd>
          </dl>
        </div>
        <div class="card">
          <h2>安全</h2>
          <p class="muted">管理员会话使用 HttpOnly + SameSite=Strict Cookie；修改请求校验 CSRF 与 Origin。管理 API 与 /v1 API Key 完全分离。</p>
          <p class="muted">凭据只经 SecretBox（AES-256-GCM）加密保存；浏览器不会收到已保存的完整凭据。</p>
        </div>
      </div>
      <div class="card">
        <div class="section-head">
          <h2>网关 API 密钥</h2>
          <span class="muted">${Number(keyData.enabled_keys || 0)} 个可用</span>
        </div>
        <p class="hint">给不同客户端分配独立 Key；只存 SHA-256，明文只在创建时显示一次。删除立即生效，无需重启。配置文件/环境变量里的 Key 不可在此删除，计入下方“配置文件 / 历史”。</p>
        <label>名称<input id="api-key-name" maxlength="64" placeholder="例如 qoder / zed / 手机"></label>
        <button class="btn primary" id="api-key-create">生成并添加</button>
        <div class="table-wrap"><table><thead><tr><th>名称</th><th>状态</th><th>调用次数</th><th>Tokens（入 / 出）</th><th>最近使用</th><th>创建</th><th></th></tr></thead><tbody>
          ${keyRows}
          <tr>
            <td><span class="strong">配置文件 / 历史</span><div class="tiny">不可在此删除</div></td>
            <td><span class="badge muted">bootstrap</span></td>
            <td>${Number(configUsage.requests || 0)}</td>
            <td class="tiny">${formatTokens(configUsage.input_tokens)} / ${formatTokens(configUsage.output_tokens)}</td>
            <td class="tiny">${configUsage.last_used_at ? fmtDate(configUsage.last_used_at) : "—"}</td>
            <td class="tiny">—</td>
            <td></td>
          </tr>
        </tbody></table></div>
      </div>
      <div class="card">
        <div class="section-head">
          <h2>接入状态</h2>
          <span class="muted">${providers.length} 个 Provider 已注册</span>
        </div>
        ${providers.length
          ? `<div class="table-wrap"><table><thead><tr><th>Provider</th><th>验证</th><th>能力</th><th>账号</th><th>状态</th></tr></thead><tbody>
            ${providers.map(providerRow).join("")}
          </tbody></table></div>
          <p class="hint">「已实测」= 用真实账号端到端验证过；「实验性」= 协议已实现，仅有 Mock 或部分实测；「未验证」= 无可用账号。额度未知时显示「未知」，不会写成 0。</p>`
          : `<div class="empty"><strong>没有已注册的 Provider</strong>在 config.toml 中添加并重启网关。</div>`}
      </div>`;

    $("#api-key-create")?.addEventListener("click", async (event) => {
      const button = event.currentTarget;
      const name = $("#api-key-name")?.value.trim() || "";
      if (!name) {
        toast("先填一个名称", "error");
        return;
      }
      button.disabled = true;
      try {
        const result = await api("/admin/api/api-keys", {
          method: "POST",
          body: JSON.stringify({ name }),
        });
        state.newApiKey = { name: result.item.name, key: result.key };
        toast("密钥已生成，只显示这一次", "ok");
        renderRoute();
      } catch (error) {
        toast(error.message, "error");
        button.disabled = false;
      }
    });
    $$("[data-delete-key]", container).forEach((button) =>
      button.addEventListener("click", async () => {
        if (!window.confirm(`删除密钥「${button.dataset.keyName}」？使用它的客户端会立即失败。`)) return;
        button.disabled = true;
        try {
          await api(`/admin/api/api-keys/${encodeURIComponent(button.dataset.deleteKey)}`, {
            method: "DELETE",
          });
          toast("密钥已删除", "ok");
          renderRoute();
        } catch (error) {
          toast(error.message, "error");
          button.disabled = false;
        }
      }),
    );
    $("#copy-new-key")?.addEventListener("click", async () => {
      if (!state.newApiKey) return;
      try {
        await navigator.clipboard.writeText(state.newApiKey.key);
        toast("已复制", "ok");
      } catch (_) {
        const input = $("#new-api-key");
        input?.select();
        document.execCommand("copy");
        toast("已选中，按 Ctrl+C 复制");
      }
    });
    $("#dismiss-new-key")?.addEventListener("click", () => {
      state.newApiKey = null;
      renderRoute();
    });
  }

  function providerRow(provider) {
    const region = String(provider.region || "").toUpperCase();
    return `<tr>
      <td><span class="strong">${esc(provider.display_name || provider.id)}</span>
        <div class="tiny">${esc(provider.kind || "")} · ${esc(region || "—")}</div></td>
      <td>${verificationBadge(provider.verification)}</td>
      <td>${capabilityChips(provider.capabilities)}</td>
      <td class="tiny">${provider.credential_count || 0} / ${provider.account_count || 0} 有凭据</td>
      <td>${provider.enabled ? '<span class="badge ok">启用</span>' : '<span class="badge muted">停用</span>'}</td>
    </tr>`;
  }

  function verificationBadge(verification) {
    const map = {
      verified: ["已实测", "ok"],
      experimental: ["实验性", "warn"],
      unavailable: ["未验证", "muted"],
      unsupported: ["不支持", "bad"],
      mock: ["Mock", "muted"],
    };
    const [label, tone] = map[verification] || [verification || "—", "muted"];
    return `<span class="badge ${tone}">${esc(label)}</span>`;
  }

  function capabilityChips(capabilities) {
    if (!capabilities) return `<span class="tiny">—</span>`;
    const labels = [
      ["authentication", "授权"],
      ["model_discovery", "模型"],
      ["quota", "额度"],
      ["chat", "对话"],
      ["streaming", "流式"],
      ["tool_calling", "工具"],
    ];
    return `<div class="caps">${labels
      .map(([key, label]) => `<span class="cap ${capabilities[key] ? "" : "off"}">${label}</span>`)
      .join("")}</div>`;
  }

  // ---------------------------------------------------------------- helpers

  const AUTH_LABELS = {
    valid: ["有效", "ok"],
    unknown: ["未探测", "muted"],
    expired: ["已过期", "warn"],
    refresh_required: ["需刷新", "warn"],
    invalid: ["无效", "bad"],
    restricted: ["受限", "bad"],
  };

  function authLabel(status) {
    return AUTH_LABELS[status]?.[0] || status || "未知";
  }

  function authBadge(status) {
    const [label, tone] = AUTH_LABELS[status] || [status || "未知", "muted"];
    return `<span class="badge ${tone}">${esc(label)}</span>`;
  }

  function regionLabel(region) {
    return region === "intl" ? "Intl" : region === "cn" ? "CN" : esc(region || "—");
  }

  function strategyLabel(strategy) {
    return (
      {
        round_robin: "轮询",
        smooth_weighted_round_robin: "加权轮询",
        least_connections: "最少连接",
      }[strategy] || esc(strategy || "—")
    );
  }

  // Remaining-vs-total as a bar: the number alone hid how close an account is
  // to exhausting its package. Unknown stays a badge, never 0%.
  function quotaText(quota, options) {
    if (!quota) return '<span class="badge muted">未知</span>';
    if (quota.status === "unknown" || quota.remaining === null || quota.remaining === undefined) {
      return '<span class="badge muted">未知</span>';
    }
    const unit = { credits: "积分", tokens: "tokens", requests: "次" }[quota.unit] || "";
    const total = typeof quota.total === "number" ? quota.total : null;
    const ratio = total && total > 0 ? Math.max(0, Math.min(1, quota.remaining / total)) : null;
    const tone = ratio === null ? "" : ratio >= 0.5 ? "" : ratio >= 0.2 ? " warn" : " bad";
    const head =
      `<div class="quota-head"><span class="strong">${esc(formatCredits(quota.remaining))}</span>` +
      (total !== null ? `<span class="tiny">/ ${esc(formatCredits(total))}</span>` : "") +
      (unit ? `<span class="tiny">${esc(unit)}</span>` : "") +
      (ratio !== null ? `<span class="tiny">${Math.round(ratio * 100)}%</span>` : "") +
      "</div>";
    const track =
      ratio !== null
        ? `<div class="quota-track"><div class="quota-fill${tone}" style="width:${(ratio * 100).toFixed(1)}%"></div></div>`
        : "";
    const packages = quota.raw && Array.isArray(quota.raw.packages) ? quota.raw.packages : [];
    const expire = options && options.detail && packages[0] && packages[0].expire
      ? `<div class="quota-note">${esc(packages[0].expire)}</div>`
      : "";
    return `<div class="quota">${head}${track}${expire}</div>`;
  }

  const CHECKIN_LABELS = {
    succeeded: ["已签到", "ok"],
    already_checked_in: ["今日已签", "ok"],
    failed: ["失败", "bad"],
    unknown: ["结果未知", "warn"],
    pending: ["等待中", "muted"],
    running: ["执行中", "warn"],
    unsupported: ["不支持", "muted"],
  };

  function checkinStatus(status) {
    const [label, tone] = CHECKIN_LABELS[status] || [status || "未知", "muted"];
    return { label, badge: `<span class="badge ${tone}">${esc(label)}</span>` };
  }

  function flowStatusLabel(status) {
    return { failed: "失败", cancelled: "已取消", expired: "已过期" }[status] || status;
  }

  // ---------------------------------------------------------------- modal

  function openModal({ title, body, actions = [], dismissible = true }) {
    closeModal();
    const root = $("#modal-root");
    const wrapper = document.createElement("div");
    wrapper.className = "modal-backdrop";
    wrapper.innerHTML = `
      <div class="modal" role="dialog" aria-modal="true">
        <h2>${esc(title)}</h2>
        <div class="modal-body">${body}</div>
        <div class="modal-actions"></div>
      </div>`;
    const actionsRoot = $(".modal-actions", wrapper);
    actions.forEach((action) => {
      const button = document.createElement("button");
      button.className = `btn ${action.primary ? "primary" : ""} ${action.danger ? "danger" : ""}`.trim();
      button.textContent = action.label;
      button.addEventListener("click", action.onClick);
      actionsRoot.appendChild(button);
    });
    if (dismissible) {
      wrapper.addEventListener("click", (event) => {
        if (event.target === wrapper) closeModal();
      });
    }
    root.appendChild(wrapper);
    const first = $("input, select, button.primary", wrapper);
    if (first) first.focus();
    return wrapper;
  }

  function closeModal() {
    $("#modal-root").innerHTML = "";
  }

  // ---------------------------------------------------------------- theme

  function applyTheme(theme) {
    const value = theme === "light" ? "light" : "dark";
    document.documentElement.dataset.theme = value;
    localStorage.setItem("polygate.theme", value);
  }

  function toggleTheme() {
    applyTheme(document.documentElement.dataset.theme === "light" ? "dark" : "light");
  }

  // ---------------------------------------------------------------- wiring

  document.addEventListener("DOMContentLoaded", () => {
    $("#setup-form").addEventListener("submit", submitSetup);
    $("#login-form").addEventListener("submit", submitLogin);
    $("#recover-form").addEventListener("submit", submitRecover);
    $("#show-recover").addEventListener("click", () => showAuth("recover"));
    $("#back-login").addEventListener("click", () => showAuth("login"));
    $("#logout").addEventListener("click", logout);
    $("#theme-toggle").addEventListener("click", toggleTheme);
    $$(".nav-item[data-view]").forEach((item) =>
      item.addEventListener("click", () => navigate(item.dataset.view)),
    );
    $$(".subnav-item[data-provider]").forEach((item) =>
      item.addEventListener("click", () => {
        state.provider = item.dataset.provider;
        navigate("accounts");
      }),
    );
    window.addEventListener("hashchange", () => {
      if (state.csrf) renderRoute();
    });
    window.addEventListener("message", (event) => {
      if (event.origin !== window.location.origin) return;
      const payload = event.data;
      if (!payload || payload.type !== "polygate:oauth" || !state.flow) return;
      if (payload.flowId && payload.flowId !== state.flow.flow_id) return;
      if (payload.success) {
        const provider = PROVIDERS[state.flowKind] || PROVIDERS.codearts;
        clearInterval(state.flowTimer);
        state.flowTimer = null;
        closeModal();
        toast(provider.successToast, "ok");
        renderRoute();
      }
    });
    boot();
  });
})();
