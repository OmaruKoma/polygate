# PolyGate 详细教程：从零部署到多 Provider 接入

本文是操作手册，按"拿到二进制 → 起服务 → 进管理台 → 接入上游账号 → 配模型 →
客户端调用 → 签到与额度 → 升级排障"的顺序走一遍。协议细节见 `docs/PROVIDERS.md`
和各 Provider 的迁移笔记，架构见 `docs/ARCHITECTURE.md`。

---

## 1. 它是什么、怎么跑

PolyGate 是一个单二进制网关：把多个上游 AI 平台（CodeArts、Qoder、WorkBuddy、
Loomy、OfficeAce、Doubao、TeleAgent、QwenWork、TRAE）的账号聚成一个池，
对下游同时提供 OpenAI、Anthropic、Responses 三种 API。

- 纯 Rust，单 crate，单进程；SQLite 存账号/凭据/日志；凭据用主密钥加密。
- 默认只监听 `127.0.0.1:8787`；公网部署必须放在 TLS 反代之后。
- 调度：账号轮询/加权、失败冷却、会话亲和（一个任务固定在一个目标上）。
- 测试不需要真实网络；真实能力是否验证过，看 `/v1/models` 里的 `verification`。

## 2. 获取二进制

发布页按平台提供静态二进制：

| 平台 | 文件 |
| --- | --- |
| Linux x86_64 | `polygate-<ver>-x86_64-linux-musl`（或 `-gnu`） |
| Linux aarch64（路由器/ARM 服务器） | `polygate-<ver>-aarch64-linux-musl` |

```bash
# 校验后安装
sha256sum -c SHA256SUMS --ignore-missing
chmod +x polygate-0.2.24-aarch64-linux-musl
mv polygate-0.2.24-aarch64-linux-musl /usr/bin/polygate
```

musl 版是静态链接，OpenWrt / 老 glibc 上直接用；gnu 版依赖系统 glibc。

## 3. 最小可用配置

```toml
[server]
listen = "127.0.0.1:8787"          # 反代后面再改成 0.0.0.0 也行
cors_origins = []                  # 浏览器跨域白名单；"*" 放开

[database]
url = "sqlite:///etc/polygate/polygate.db?mode=rwc"

[auth]
api_keys = ["pg-至少16字符的随机串"]   # 也可用 POLYGATE_API_KEY 环境变量

[admin]
enabled = true
setup_local_only = true            # 首次设置只接受 loopback

[logging]
level = "info"

[[providers]]
kind = "codearts"
region = "cn"
enabled = true
  [providers.options]
  sts_url = "https://sts.cn-north-4.myhuaweicloud.com"
  "checkin.claim_enabled" = "true"
```

完整字段（每个 Provider 的选项、CORS、调度参数）见 `config.example.toml`；
`polygate config-example` 会打印同一份。

关键约定：

- `auth.api_keys` 是数据面 key（客户端调用 `/v1/*` 用），至少 16 字符。
- 主密钥（加密凭据）首次 `serve` 时自动生成在数据目录，或用
  `POLYGATE_MASTER_KEY` 显式提供；**丢了主密钥等于丢了所有已存凭据**。
- `checkin.claim_enabled = "true"` 同时是"每日签到计划"的开关，见第 9 节。

## 4. 启动与自检

```bash
polygate doctor --config /etc/polygate/config.toml   # 离线检查配置/密钥/DB/端口
polygate serve --config /etc/polygate/config.toml    # 前台跑
```

`doctor` 在服务已运行时报告 `listen: Address in use` 是正常的（端口被占用）。

开机自启参考：

- systemd：`ExecStart=/usr/bin/polygate serve --config /etc/polygate/config.toml`，
  `EnvironmentFile=/etc/polygate/polygate.env`（放 `POLYGATE_API_KEY` / `POLYGATE_MASTER_KEY`）。
- OpenWrt：`/etc/init.d/polygate`（procd），`procd_set_param env` 读 `polygate.env`。

健康检查：`curl http://127.0.0.1:8787/health` → `{"status":"ok","version":"..."}`。
注意：启动时会做模型发现，若上游慢，`listen` 日志可能晚 20–50 秒，期间 `/health` 不响应，
**不要据此判定启动失败**。

## 5. 首次进入管理台

浏览器打开 `http://<host>:8787/admin`：

1. 设置管理员密码（≥12 字符，拒绝常见弱密码），记录一次性恢复码 `pgrec-…`。
2. 之后 `/admin` 用密码登录；所有修改类请求带 CSRF 头，会话 Cookie 是 HttpOnly。
3. 忘记密码用恢复码重置（会吊销全部会话）。公网暴露 `/admin` 前务必放在反代鉴权后。

管理台分区：账号管理（按 Provider 子页签）、模型管理、签到管理、用量、请求日志。

## 6. 逐个接入上游账号

所有 Provider 的账号都在「账号管理 → 对应子页签 → 添加」里导入。原则：**网关只保存
上游自己下发的凭据，不保存账号密码，不伪造设备指纹**。

### 6.1 CodeArts（华为云）

- 入口：`CodeArts → 打开授权页面`，浏览器完成华为云登录/同意后自动回跳。
- 需要：能访问 `codearts.huaweicloud.com`（CN）或 `codearts.ap-southeast-1.huaweicloud.com`（Intl）。
- 注意：授权回调绑定 loopback（`127.0.0.1:8787/oauth/callback`），远程机器上用管理台的
  "粘贴回调链接"；同一账号重复授权会轮换同一行凭据。

### 6.2 Qoder（阿里）

- 入口：`Qoder → 打开授权页面`。CN 域 `qoder.com.cn`，Intl 域 `qoder.com`。
- Intl 授权流程未用真实账号充分验证；失败时先用 CN。

### 6.3 WorkBuddy（腾讯）

- 入口：`WorkBuddy → 打开授权页面`。
- Intl 门户要求官方客户端头族：provider 选项 `"client.identity" = "impersonate"`；
  否则首条消息可能被拒（业务码 11128）。

### 6.4 Loomy（讯飞）

- 入口：`Loomy → 导入会话`，粘贴桌面客户端 `userData/auth-session.json` 里的 `session`
  （14 天、无刷新令牌，过期需重导）。
- 可选填 userid，把新会话绑到同一账号行。

### 6.5 OfficeAce（华为 AgentArts）

- 入口：`OfficeAce → 打开授权页面`（PKCE + DPoP，云端承接回调）。
- 添加第二个账号时勾选"先退出当前华为云会话"，否则会复用浏览器里的登录。

### 6.6 Doubao（字节，含豆包工作）

- 入口：`Doubao → 导入登录态`：Cookie 串 + `device_id` / `web_id` / `fp` 三件套。
- 这三个参数必须来自你自己的桌面客户端；上游会校验陌生设备（`710022004`）。
- 豆包工作的第三方模型是否可用取决于账号菜单是否下发，属于账号权益。

### 6.7 TeleAgent（中国电信星辰）

- 在本机（登录过 TeleAgent 桌面端的 Windows）运行：

  ```bat
  tools\teleagent-extract.cmd
  ```

  生成 `teleagent-account.json`，包含 `token`（`<租户>:<JWT>`，约 7 天）、
  `device_id`、`install_id`。
- 管理台 `TeleAgent → 导入令牌`，把 token 贴进去；设备标识可一并填（实测上游不校验，
  但客户端会带）。
- **常见错误 4001 `UserInfo JWT 解析失败`**：贴的是过期令牌。桌面端会自己刷新，重新跑
  一次提取脚本、用最新 `token` 再导一次即可；导入成功后模型目录会自动刷新。

### 6.8 QwenWork（千问办公，本次新增）

- 在本机（登录过千问办公 2.3.3）运行：

  ```bat
  tools\qwenwork-extract.cmd
  ```

  生成 `qwenwork-account.json`：`access_token`（约 7 天）、`refresh_token`（约 25 天）、
  `expires_at`、用户与套餐信息。脚本只读解密 `auth-v2.dat`（Electron safeStorage
  v10 + DPAPI），不生成任何身份。
- 管理台 `QwenWork → 导入 OAuth 令牌`：填 access token、refresh token、到期时间
  （可留空，留空时从 JWT 读）；导入前会先 `chat-modes` 只读探测，失败不落库。
- 之后网关自动处理：access 过期在内存里用 refresh token 续期；每次推理前换一个
  短时 MaaS 令牌（`/api/desktop-sessions`，缓存到到期前 5 分钟）。
- **额度**：点账号行的「刷新额度」读取 `/api/v1/adapter/user/balance`（credits，
  钱包合计；无总额字段，只显示余额）。
- refresh token 约 25 天过期，之后需在客户端重新登录并重导；重新导入会更新同一账号行
  （外部 id 用 refresh token 哈希）。
- 模型按上游 `format` 自动分流：前沿模型走 Anthropic Messages，快速模型走 OpenAI
  Chat Completions；两种方言都支持流式、思维链与工具调用。

### 6.9 TRAE（字节）

- 入口：`TRAE → 打开授权页面`，需要填入与登录浏览器一致的 machineId / deviceId
  （32 位十六进制）；授权完成后把地址栏链接粘贴回管理台。

## 7. 模型目录与别名

- 启动时用每个 Provider 的第一个可用账号做发现；`模型管理`页有「刷新目录」按钮
  （`POST /admin/api/models/refresh`），导入新账号后点一下，不必重启。
- `/v1/models` 返回 `id`、`context_window`、`display_name` 和 `polygate`
  （provider/kind/region/verification/capabilities）。
- 直接透传上游模型：客户端请求里写上游 id 即可（如 `chat-pro`、`qwen4-max`）。
- 指定 Provider：`provider::model` 三冒号语法，如 `qwenwork-cn::qwen4-max`。
- 别名（一个名字对多个目标、带权重/优先级/能力过滤）：在管理台「模型管理」里建，
  存 `model_routes` 表；别名请求按会话亲和固定在同一个目标上。

## 8. 下游 API 与调用示例

同一把 `api_keys`，三套协议：

```bash
# OpenAI
curl -s http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer $PG_KEY" -H 'content-type: application/json' \
  -d '{"model":"qwen4-max","stream":true,
       "messages":[{"role":"user","content":"hi"}]}'

# Anthropic
curl -s http://127.0.0.1:8787/v1/messages \
  -H "x-api-key: $PG_KEY" -H 'anthropic-version: 2023-06-01' \
  -H 'content-type: application/json' \
  -d '{"model":"qwen4-max","max_tokens":64,
       "messages":[{"role":"user","content":"hi"}]}'

# Responses
curl -s http://127.0.0.1:8787/v1/responses \
  -H "Authorization: Bearer $PG_KEY" -H 'content-type: application/json' \
  -d '{"model":"qwen4-max","input":"hi"}'
```

SSE 是逐块转发的；如果你的反代（nginx）缓冲了响应，客户端会看到"整段一次性返回"，
需要在反代上关掉缓冲（`proxy_buffering off;`），或直接用 Tailscale/Funnel 这类直通隧道。

会话亲和：请求头 `X-Session-Id`（或 OpenAI `user`、Anthropic `metadata.user_id`、
首条 user 文本）决定会话 id；同一会话固定在同一 Provider+账号上，换模型也不换目标。

## 9. 签到自动化

- Provider 选项 `"checkin.claim_enabled" = "true"` 是显式授权。开启后网关为这些
  Provider 的每个账号自动建一份每日计划：
  - 时间：CN `00:05`（`Asia/Shanghai`），Intl `00:05 UTC`；
  - 抖动：每个账号每天最多 5 分钟（稳定，重启不重排）；
  - 补跑：错过时间后 1 小时内仍会执行；
  - 重试：仅"限流"类失败自动重试，最多 2 次；超时/网络类记为 `unknown` 不盲目重试。
- 计划存数据库；操作者手动禁用的计划不会被自动重建。关闭 `claim_enabled` 后只做只读探测。
- 管理台「签到管理」可手动触发单账号；签到成功后会顺带刷新该账号额度。

## 10. 额度语义

- `known`：上游给了数值；`unknown`：上游没给，**永远显示未知，不写 0、不写 ∞**。
- 只有余额没有总额时（TeleAgent、QwenWork），`total = null`，只显示剩余。
- 额度组（`quota_group`）用于多账号共享一个池；未知成员不参与求和。

## 11. 反向代理与公网访问

- 反代到 `127.0.0.1:8787`，保留 `Host`，关闭响应缓冲（SSE）。
- 配 `server.public_url`（如 `https://pg.example.com`）：管理台 Origin 校验和 Secure Cookie 用。
- 浏览器直连 `/v1` 时把来源加进 `server.cors_origins`；`/admin` 建议加反代鉴权。
- Tailscale Funnel 也可直接暴露（仅 443/8443/10000），流式可用，冷启动 TLS 较慢。

## 12. 升级与备份

```bash
# 路由器/主机上的稳妥做法
scp polygate-new /tmp/polygate-new
cp /usr/bin/polygate /usr/bin/polygate.bak-$(date +%Y%m%d-%H%M)
/etc/init.d/polygate stop        # 或 systemctl stop polygate
mv /tmp/polygate-new /usr/bin/polygate && chmod +x /usr/bin/polygate
/etc/init.d/polygate start
curl -s http://127.0.0.1:8787/health
```

- 直接 scp 覆盖正在运行的二进制会 `Text file busy`，必须先 stop。
- 改配置前备份 `config.toml`；数据库是 SQLite（WAL），备份 `polygate.db` 时连同
  `-wal`/`-shm` 一起拷，或先停服务。
- 主密钥在数据目录（或环境变量），**单独保管**；换主密钥需要重新导入全部凭据。

## 13. 故障排查

| 现象 | 原因与处理 |
| --- | --- |
| `provider is not registered` | 配置里没有该 `(kind, region)` 或 `enabled=false`；加 `[[providers]]` 并重启 |
| 导入时报 401/403 | 上游凭据过期或被撤；重新提取/授权 |
| TeleAgent `4001 UserInfo JWT 解析失败` | 贴了旧令牌；重新跑 `teleagent-extract.cmd` 用最新 token |
| `/v1/models` 为空 | 没有可用账号，或导入后没刷新目录；点「刷新目录」 |
| 额度一直"未知" | 该 Provider 不支持额度，或还没点「刷新额度」 |
| OfficeAce 突然全部失败，日志 `refresh token can no longer be used` | 华为云 refresh token 约 30 天到期，需在管理台重新授权该账号（临时 AK/SK 无法自行续期） |
| SSE 变成一次性返回 | 反代缓冲；关 `proxy_buffering` 或换直通隧道 |
| 别名请求偶发很慢 | 目标里有 CodeArts：它限制每 60 秒最多 3 次起播，排队是预期行为 |
| 启动后 `/health` 长时间不响应 | 模型发现在等慢上游，等 20–50 秒再看 |
| 签到没跑 | 该 Provider 没开 `checkin.claim_enabled`，或账号被禁用/计划被手动关闭 |

---

更多细节：`docs/API.md`（三套协议字段）、`docs/ROUTING.md`（别名与调度）、
`docs/DEPLOYMENT.md`（systemd/Docker/反代）、`docs/PROVIDERS.md`（能力矩阵）、
`docs/QWENWORK_MIGRATION.md`、`docs/TELEAGENT_MIGRATION.md`（逆向记录）。