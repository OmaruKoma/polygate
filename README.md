<p align="center"><img src="web/logo.png" width="96" alt="PolyGate"></p>

<h1 align="center">PolyGate</h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MITNC--1.0-5bc4b5" alt="License: MITNC-1.0"></a>
  <img src="https://img.shields.io/badge/rust-1.85%2B-000?logo=rust&logoColor=white" alt="Rust">
  <img src="https://img.shields.io/badge/version-0.2.124-5bc4b5" alt="Version">
  <img src="https://img.shields.io/badge/tests-1252%20passing-59bd91" alt="Tests">
  <img src="https://img.shields.io/badge/providers-14-5bc4b5" alt="Providers">
</p>

<p align="center">
你代不过我你信吗 🤣<br>
<sub>纯 Rust 多 Provider 账号池 + Coding Agent API 网关 —— 一个 ~11 MB 的静态二进制，把 14 个上游的账号池统一成三个标准接口。</sub>
</p>

---

PolyGate 用一套 AES-256-GCM 加密落盘的本地凭据池，向 Claude Code、Codex CLI、Cursor、Cline、Continue、OpenCode 等客户端提供 **OpenAI Chat Completions**、**OpenAI Responses** 与 **Anthropic Messages** 三种标准兼容接口。

它解决的是多个客户端反复挤占同一个账号、免费额度分散难管、上游偶发风控/限流导致长对话中断的问题：账号按 `(Provider, Region)` 严格隔离，请求按额度、健康度、窗口上限与会话粘性分派，未知额度永远保持 `unknown`，单模型报错只隔离 `(账号, 模型)` 而不连坐整号，流式故障只在客户端看到首字节之前切换。

纯 Rust 单二进制（无 Node、无 Python 运行时），默认只监听 `127.0.0.1`，内嵌 Web 管理台（`rust-embed`），自带 SQLite（WAL）持久化、多目标模型别名、请求元数据日志、告警中心与可选每日签到调度。在 IPQ6000 软路由上实测常驻 **18.2 MB RSS**（见[运行时占用](#运行时占用)）。

## 目录

- [控制台预览](#控制台预览)
- [核心特性](#核心特性)
- [支持的 Provider](#支持的-provider)
- [快速开始](#快速开始)
- [客户端接入](#客户端接入)
- [架构](#架构)
- [运行时占用](#运行时占用)
- [部署与运维](#部署与运维)
- [配置速查](#配置速查)
- [安全默认值](#安全默认值)
- [常见排障与已知限制](#常见排障与已知限制)
- [文档索引](#文档索引)
- [开发](#开发)
- [致谢](#致谢)
- [许可证](#许可证)

## 控制台预览

部署在软路由上的真实控制台（`v0.2.124`，18 个已启用 Provider 实例 / 23 个账号，真实上游流量，截止 2026-12-24 累计 **42,365 次请求、约 144 亿 token**；截图中的个人账号名、UUID 与密钥前缀已做模糊脱敏）：

<p align="center"><img src="docs/images/dashboard.png" width="900" alt="仪表盘"></p>

| | |
| :---: | :---: |
| <img src="docs/images/accounts.png" width="440" alt="账号管理"> | <img src="docs/images/models.png" width="440" alt="模型管理"> |
| 账号管理：凭据状态、额度进度条与签到状态 | 模型管理：多目标别名路由（优先级 / 权重 / 能力覆盖） |
| <img src="docs/images/checkins.png" width="440" alt="签到管理"> | <img src="docs/images/usage.png" width="440" alt="用量统计"> |
| 签到管理：已签到 / 今日已签 / 不支持原因 | 用量统计：42,365 次请求、14,376.4M 输入 / 27.4M 输出 |
| <img src="docs/images/alerts.png" width="440" alt="告警中心"> | <img src="docs/images/logs.png" width="440" alt="请求日志"> |
| 告警中心：积分过期、凭据过期与上游稳定性 | 请求日志：只存元数据（含 `real_model`）与 30 天自动清理 |
| <img src="docs/images/settings.png" width="440" alt="系统设置"> | <img src="docs/images/login.png" width="440" alt="登录页"> |
| 系统设置：安全状态、多客户端 API Key 与 Provider 接入 | 管理员登录（Argon2id + HttpOnly + SameSite=Strict） |

## 核心特性

**协议兼容层**

- `POST /v1/chat/completions` — JSON 与 SSE，`tools` / `tool_choice`、`reasoning_content`、`stream_options.include_usage`、图片输入（含 tool result 内图片）
- `POST /v1/responses` — 完整 agent SDK 请求信封：`reasoning`、`prompt_cache_key`、`include`、`service_tier`、`text.format`、`strict` 工具定义、reasoning 回放及完整 `response.*` SSE 生命周期
- `POST /v1/messages` — Anthropic Messages：`system` / `messages` / `tool_use` / `tool_result` / SSE
- 统一思考档位透传（`reasoning_effort` / `enable_thinking`），日志可记录上游回传的 `real_model`（如 DuMate `X-Dumate-Gw-Realmodel`）
- **SSE 心跳保活**（长思考 / 大上下文静默期防止反代断连）与**客户端主动断连 499 可见化日志**
- `GET /v1/models`、`GET /health`；错误体按接口分别遵循 OpenAI / Anthropic 规范；三种接口共享同一份内部 `ChatRequest`

**账号池与智能调度**

- 按 `(Provider, Region)` 严格隔离，CN 与 Intl 账号、额度、目录永不串号
- 三种策略：轮询（`round_robin`）、平滑加权轮询（`smooth_weighted_round_robin`，默认）、最少连接（`least_connections`）
- 额度感知：只排除**已知**耗尽账号，未知额度保持 `unknown`（绝不当成 0 或无限）
- **按 `(账号, 模型)` 自动隔离**（`scheduler.model_quarantine_secs`，默认 3600 s）：单模型 403/404 无权访问只隔离该 `(账号, 模型)` 对，不连坐整号；DuMate 模型级 429 同样按模型冷却
- 会话亲和与上游原生会话粘性（CodeArts）；失败只在可见输出之前切换，流式中途失败以 in-stream error 帧结束，绝不静默重放
- 周期健康扫描（每 10 分钟扫描 Raccoon / DuMate 过期或临时受限账号，自动重探与续期）

**模型路由与能力治理**

- 多目标别名 → 多个 `provider::model`（优先级、权重、能力覆盖）
- **`/v1/models` 广告面可收窄为 `aliases`**（`server.model_list = "aliases"`），避免客户端下拉框出现几十个重名裸 ID；原生模型仍可随时通过 `provider::model` 直呼
- 别名自动汇总 `context_window`（各目标最大值）与 `max_output`（各目标最小值），派发期自动跳过声明窗口不足的目标
- 支持在 Web 管理台**在线刷新模型目录**（`POST /admin/api/models/refresh`），无需重启

**Web 控制台与运维**

- `rust-embed` 内嵌单页控制台（无 Node、无 CDN），深浅色主题，移动端可用
- 多数 Provider 支持浏览器 OAuth / 深链回调回贴 / 网页扫码授权；同时提供无头 CLI 导入子命令
- 可选每日自动签到调度（默认关闭，需 `checkin.claim_enabled = "true"` 显式授权）、告警中心、SQLite 多客户端 API Key 管理（仅存 SHA-256，即时生效）、仅存元数据的请求日志与自动保留策略

## 支持的 Provider

| Provider | Region | 认证与续期方式 | 额度 / 签到 | 状态 |
| --- | --- | --- | --- | --- |
| CodeArts（华为云） | CN / Intl | 浏览器 OAuth（PKCE + DPoP + STS 自动刷新） | 付费积分 & 体验版 token 套餐额度；CN 每日签到（Intl 被上游策略拒绝） | **LiveVerified** |
| Qoder（阿里） | CN / Intl | 设备码 / 浏览器授权 + COSY 网关；CN 支持移动联名 (`cmcc`) | 额度与每日签到（+100 credits；Intl 需原生 `machineToken`） | **LiveVerified** |
| WorkBuddy（腾讯） | CN / Intl | 设备码授权 + 自动刷新 | 额度；CN 每日签到（+100 credits；Intl 需 `client.identity = "impersonate"`） | **LiveVerified** |
| TRAE（字节） | CN / Intl | 3.4.x 浏览器授权（PKCE + ES256 DeviceProof 自动刷新；设备 ID 可选，留空按单登录随机生成） | CN 额度与每日签到 | **LiveVerified** |
| Loomy（讯飞） | CN | 浏览器授权（回贴 `loomy-desktop://` 深链，cookie→session）或导入会话（14 天） | 积分额度；签到默认受上游风控/人工验证约束 | **LiveVerified** |
| OfficeAce（华为 AgentArts） | CN | 华为云授权（PKCE + DPoP + STS） | 积分额度与每日签到 | **LiveVerified** |
| Doubao（字节，含豆包工作） | CN | 导入桌面登录态 Cookie + 设备三件套（`device_id` / `web_id` / `fp`） | 免费号为 `unknown`；豆包工作 5 个第三方模型为实验性 | experimental |
| TeleAgent（中国电信星辰） | CN | 面板或 `import-teleagent` 导入 `tenant:JWT`（~7 天）；会话/轮次 ID 分层签名 | 积分余额与每日签到（+100 积分） | **LiveVerified** |
| QwenWork（千问办公） | CN | 浏览器 PKCE 授权或导入 OAuth 对（refresh ~25 天）；按模型自动切换 Anthropic / OpenAI 双方言 | credits 余额（无总额字段） | **LiveVerified** |
| JoyCode（京东科技） | CN | 浏览器授权（回贴 `pt_key`）或导入 `~/.joycode/auth.json` | 套餐积分 `remaining/total` | **LiveVerified** |
| Lingxi（中国移动灵犀 AI 助手） | CN | 网页扫码（推荐）/ 短信授权或 `import-lingxi`；单链自动轮换（与桌面互斥） | 算力豆余额与每日签到（+200） | **LiveVerified** |
| DuMate（百度） | CN | 导入 personal gateway bearer + 控制台 Cookie（带 Cookie 时自动重换续期）；真实 `tool_calls` 与视觉 | 百度积分与每日签到（+500，需 Cookie） | **LiveVerified** |
| Raccoon（商汤小浣熊） | CN | 浏览器授权（回贴 `office-raccoon://`，access/refresh 自动续期）或导入 `xhx_token`；`200108/200109` 长冷却自愈 | 可用积分；默认只读对账 `daily_grant`（开启 claim 后可调桌面领取） | **LiveVerified** |
| Comate（百度文心快码） | CN | `import-comate` 或面板导入 license；Ask 模式 + 伪 `tool_calls` 投影 + 双向工具名别名 + 流式/非流式自动重试 | 额度 `unknown`（模型列表实时发现） | experimental |
| Mock | — | 无 | 无 | 仅测试与本地演示 |

> **说明**
> - **签到默认关闭**：`checkin.claim_enabled = "true"` 是显式写入授权；开启后后台按 Asia/Shanghai 00:05 起（每账号最多 5 分钟抖动、1 小时补跑）每日自动执行一次，管理台仍可随时手动触发。
> - **状态含义**：`LiveVerified` 表示已用真实账号完成授权并至少验证了目录 / 对话 / 额度 / 签到之一；`experimental` 表示协议研究或部分实测（例如豆包工作泳道、Comate Ask 模式工具投影）；`MockVerified` 表示仅本地确定性 Mock 验证。逐项细节与未测项见 [`PROGRESS.md`](PROGRESS.md) 与 [`docs/PROVIDERS.md`](docs/PROVIDERS.md)。
> - **明确排除**：**CodeBuddy**、**ZCode**、**OpenCode Zen** 不实现、不注册、不出现在界面与模型列表中。

## 快速开始

```bash
# 1. 构建（工具链固定 Rust 1.98.1，MSRV 1.85）
cargo build --release

# 2. 生成配置
./target/release/polygate config-example > data/config.toml

# 3. 设置密钥：网关 API Key ≥ 16 位；主密钥丢失后已存凭据不可恢复
export POLYGATE_API_KEY="pg-$(openssl rand -hex 16)"
export POLYGATE_MASTER_KEY="$(openssl rand -hex 32)"

# 4. 自检并启动
./target/release/polygate --config data/config.toml --data-dir data doctor
./target/release/polygate --config data/config.toml --data-dir data serve
```

打开 <http://127.0.0.1:8787/> 完成首次初始化：设置管理员密码（Argon2id，至少 12 位），离线保存一次性恢复码。之后在「账号管理」完成上游授权，在「模型管理」确认模型目录与别名。

第一次调用：

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer $POLYGATE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek-v4.1.new-mix",
    "messages": [{"role": "user", "content": "用一句话解释 Rc<RefCell<T>>"}]
  }'
```

流式与工具调用：

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer $POLYGATE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek-v4.1.new-mix",
    "stream": true,
    "messages": [{"role": "user", "content": "列一下当前目录"}],
    "tools": [{"type": "function", "function": {"name": "ls", "parameters": {"type": "object"}}}]
  }'
```

## 客户端接入

**Claude Code**（Anthropic Messages）：

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export ANTHROPIC_AUTH_TOKEN=$POLYGATE_API_KEY
```

**Codex CLI**（OpenAI Chat Completions），`~/.codex/config.toml`：

```toml
model_provider = "polygate"
model = "deepseek-v4.1.new-mix"

[model_providers.polygate]
name = "PolyGate"
base_url = "http://127.0.0.1:8787/v1"
env_key = "POLYGATE_API_KEY"
wire_api = "chat"
```

**Cursor / Cline / Continue / OpenCode**：选择 OpenAI 兼容模式，Base URL 填 `http://127.0.0.1:8787/v1`，API Key 填 `POLYGATE_API_KEY`，模型名填别名或 `provider::model`。

可在管理台「系统设置 → 网关 API 密钥」给不同客户端单独签发 Key、统计各自调用次数与 Token 用量并随时删除（明文只在创建时显示一次，库内仅存 SHA-256，增删即时生效）；配置或环境变量里的 Key 作为 bootstrap 兜底保留。

### 选模型：别名、原生 ID 与直呼

解析顺序为「先别名、后原生」：

```text
deepseek-v4.1.new-mix                    # 多目标别名：带优先级、权重与窗口校验
GLM-5.3-Flash                            # 原生 ID：仅当唯一 Provider 提供时可用
codearts-cn::deepseek-v4.1-flash-1017    # 直呼：provider::model，消除同名歧义
workbuddy-cn::glm-5.3
dumate-cn::gpt-6-astra
```

- `::` 左边是配置里的 Provider **实例 id**（`codearts-cn`、`workbuddy-intl`、`officeace-cn`…）。遇到多个 Provider 提供同一裸模型名时返回 400 并列出候选，不会随机挑选。
- 设置 `[server] model_list = "aliases"` 后，`GET /v1/models` 只向客户端广告别名列表（例如从 251+ 行缩减到 10 行），避免下拉框塞满重复条目；所有原生模型依然可用 `provider::model` 直呼。

## 架构

```text
                     ┌──────────────────────────────────────────────────────────┐
  OpenAI Chat /      │  api/            chat.completions · responses · messages │
  Responses /        │                  WireRequest → 统一内部 ChatRequest       │
  Anthropic ────────▶│        │         SSE 心跳保活 · 断连 499 日志              │
  客户端             │        ▼                                                 │
                     │  model_service/  别名解析 · 窗口校验 · 能力覆盖 · 目标排序  │
                     │        ▼                                                 │
                     │  session_service/ 会话亲和与租约 · scheduler/ 选号/隔离/冷却 │
                     │        ▼                                                 │
                     │  providers/      codearts · qoder · workbuddy · trae     │
                     │                  loomy · officeace · doubao · teleagent  │
                     │                  qwenwork · joycode · lingxi · dumate    │
                     │                  raccoon · comate · mock                 │
                     └────────┬─────────────────────────────────────────────────┘
                              ▼                   checkin/  可选每日签到调度
                       14 个上游 Provider          admin/    内嵌 Web UI (web/)
                                                  storage/  SQLite(WAL) + 迁移
                                                  security/ SecretBox(AES-256-GCM)
```

依赖方向严格单向：`providers` 不依赖 `scheduler` / `storage`；`api` 不直接接触具体 Provider；`storage` 不依赖 `api` / `providers`；`security` 为纯工具模块；全局 `#![forbid(unsafe_code)]`。详见 [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)。

## 运行时占用

**线上实例实际流量**（软路由 `request_logs` 汇总，截止 2026-12-24）：

| 指标 | 数值 |
| --- | --- |
| 在线实例 | 18 个启用 Provider 实例 · 23 个账号（21 可用 / 0 异常） |
| 累计请求 | **42,365 次** |
| 累计输入 token | **14,376.4M**（约 143.8 亿） |
| 累计输出 token | **27.4M**（约 2,740 万） |
| 累计总计 | 约 **144 亿 token**（平均约 34 万 token / 次） |
| 近 24h 成功率 / 平均延迟 | **98.9%**（187 请求 · 2 失败） / 13,484 ms |

**软路由实测**（Kwrt / IPQ6000，4×Cortex-A53，928 MB RAM，`aarch64-musl` 静态产物）：

| 指标 | 数值 |
| --- | --- |
| 二进制大小 | 10.8 MiB（11,369,896 B，strip + thin LTO） |
| 常驻 RSS | 18.2 MB（启动约 21 分钟后采样） |
| 峰值 RSS（VmHWM） | 34.2 MB（含启动期模型目录发现） |
| 线程数 / 虚拟内存 | 8 / 36.6 MB |

**Windows 本机基准**（Mock 上游，16 条 keep-alive 连接，1,600 次请求）：

| 指标 | 数值 |
| --- | --- |
| 总耗时 / 吞吐 | 0.852 s / ≈ 1,878 req/s |
| 平均 / p50 / p95 延迟 | 7.27 ms / 4.13 ms / 21.06 ms |
| 常驻内存（空闲 → 满载） | 14.6 MB → 16.7 MB |

请求路径分配全部短命，常驻内存不随请求量单调增长，唯一持续增长的只有磁盘上的 SQLite 文件。部署请一律使用 `--release`。

## 部署与运维

完整步骤见 [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md)，现成配置模板位于 [`deploy/`](deploy/)：

- **普通服务器 / VPS**：优先使用 `musl` 静态二进制（`x86_64-unknown-linux-musl` / `aarch64-unknown-linux-musl`），也提供 `gnu` 版本（glibc ≥ 2.17）。
- **OpenWrt / Kwrt 软路由**：procd 脚本与环境变量模板见 [`deploy/openwrt/`](deploy/openwrt/)，步骤见 [`docs/DEPLOYMENT.md` §12](docs/DEPLOYMENT.md#12-openwrt--kwrtaarch64-软路由)。
- **Docker / systemd**：见 [`deploy/Dockerfile`](deploy/Dockerfile)、[`deploy/container-config.toml`](deploy/container-config.toml) 与 [`deploy/polygate.service`](deploy/polygate.service)。

跨架构静态构建：

```bash
cargo install cargo-zigbuild --locked
cargo zigbuild --release --target aarch64-unknown-linux-musl
cargo zigbuild --release --target x86_64-unknown-linux-musl
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.17
```

### CLI 子命令

| 命令 | 用途 |
| --- | --- |
| `polygate serve` | 启动 HTTP 网关与内嵌管理台 |
| `polygate doctor` | 离线校验配置、主密钥、数据库与监听端口 |
| `polygate config-example` | 输出完整示例配置（`config.example.toml`） |
| `polygate import-lingxi --seed-file <PATH>` | 无头导入灵犀 SSO `access/refresh` 链 |
| `polygate import-raccoon --seed-file <PATH>` | 无头导入小浣熊会话（JSON / `xhx_token` / Cookie） |
| `polygate import-teleagent --seed-file <PATH>` | 无头导入 TeleAgent `<tenant>:<JWT>` 种子 |
| `polygate import-dumate --seed-file <PATH>` | 无头导入 DuMate bearer 与可选控制台 Cookie |
| `polygate import-comate --seed-file <PATH>` | 无头导入 Comate `license` 种子 |

另提供命令行签到脚本 `tools/polygate-checkin.cmd`（支持 `--list`、`--dry-run`、`--provider`、`--account`；密码走 `POLYGATE_ADMIN_PASSWORD` 或 `--password-file`）。

## 配置速查

完整注释见 [`config.example.toml`](config.example.toml)。常用环境变量：`POLYGATE_CONFIG`、`POLYGATE_API_KEY`、`POLYGATE_MASTER_KEY`、`POLYGATE_LISTEN`、`POLYGATE_DATABASE_URL`、`POLYGATE_LOG_LEVEL`、`POLYGATE_TRUST_PROXY`、`POLYGATE_SCHEDULER_STRATEGY`、`POLYGATE_MODEL_LIST`。

| 配置项 | 默认值 | 作用 |
| --- | --- | --- |
| `server.listen` | `127.0.0.1:8787` | 监听地址；公网部署请保持回环并交给 TLS 反代 |
| `server.public_url` | 空 | 反代公网地址；影响 Origin 校验与 Cookie `Secure` |
| `server.trust_proxy` | `false` | 仅同机反代时开启，信任 `X-Forwarded-*` |
| `server.max_body_bytes` | 16 MiB | 请求体上限 |
| `server.request_timeout_secs` | 600 | 单次请求超时（含长输出） |
| `server.cors_origins` | 空 | 跨域白名单；空 = 仅同源 |
| `server.model_list` | `all` | `/v1/models` 广告面：`all` 或 `aliases`（原生仍可 `provider::model` 直呼） |
| `auth.api_keys` / `POLYGATE_API_KEY` | 必填 | 数据面网关 key（≥16 字符），可多把 |
| `admin.setup_local_only` | `true` | 首次初始化仅允许 loopback 访问 |
| `admin.secure_cookie` | 跟随 `public_url` | 强制会话 Cookie 带 `Secure` |
| `metrics.request_logs` | `false` | 是否记录请求元数据到 `request_logs` |
| `metrics.log_retention_days` | 空 | 自动清理 N 天前的请求日志（启动时与每 6 小时执行） |
| `scheduler.strategy` | `smooth_weighted_round_robin` | `round_robin` / `smooth_weighted_round_robin` / `least_connections` |
| `scheduler.quota_min_ratio` | `0.0` | 已知额度低于该比例时排除；`unknown` 永不排除 |
| `scheduler.model_quarantine_secs` | `3600` | 单 `(账号, 模型)` 403/404 自动隔离秒数（`0` 禁用） |
| `scheduler.cooldown_base_secs` / `cooldown_max_secs` | 30 / 600 | 失败冷却起点与上限 |
| `scheduler.session_ttl_secs` | 86400 | 会话粘性 TTL |
| `database.max_connections` | 4 | SQLite 连接池（硬上限 8） |

Provider 级开关写在对应 `[[providers]]` 下的 `[providers.options]` 中（含点号的键必须加引号）：

```toml
[[providers]]
kind = "codearts"
region = "cn"
enabled = true
verification = "verified"

  [providers.options]
  "checkin.claim_enabled" = "true" # 显式开启每日签到（默认 false）
```

常用项：`checkin.claim_enabled`（签到开关，默认关）、`client.identity = "impersonate"`（WorkBuddy Intl 等需要）、`qoder.machine_token` / `qoder.machine_type`（Qoder Intl 签到）、`model.context` / `model.max_output` / `model.extra`（TeleAgent 等声明窗口或隐藏模型）。

## 安全默认值

- 默认仅监听 `127.0.0.1`；公网部署必须置于 TLS 反向代理之后
- 管理面与数据面凭据完全分离；管理台采用 `Argon2id` + `HttpOnly` + `SameSite=Strict` + CSRF + Origin 校验
- 凭据与授权流程秘密均经 `SecretBox`（AES-256-GCM + AAD 绑定）加密落盘；日志、错误、管理 API 不输出 token / cookie / Authorization
- 请求日志仅保存元数据（时间、Provider、内部账号 ID、模型 / `real_model`、状态、延迟、token），绝不含提示词与工具参数
- 未知额度保持 `unknown`（`null`），绝不当成 0 或无限
- 不实现验证码破解、批量注册、封禁后自动换号续跑、额度与风控绕过（TRAE 设备标识例外范围见 [`AGENTS.md`](AGENTS.md) §2）

## 常见排障与已知限制

- **模型刷新 vs 配置重载**：新增账号后可在管理台「模型管理 → 刷新模型」在线重新发现；但修改 `config.toml`（增删 `[[providers]]`、改监听/策略等）仍需重启进程生效。
- **`provider is not registered`**：账号导入只写入账号库，不会动态注册 Provider。请确保 `config.toml` 中存在对应 `(kind, region)` 的 `[[providers]]` 且 `enabled = true`，然后重启网关。
- **单实例限制**：调度器状态与 SQLite 写锁位于进程内，不支持多实例共享同一个数据库文件。
- **会话亲和语义**：同一会话在别名上会绑定一个 Provider 与账号（TTL 默认 24 h），会话 ID 依次取自 `X-Session-Id` / `X-Polygate-Session-Id` / `prompt_cache_key` / OpenAI `user` / Anthropic `metadata.user_id`，缺省时取首条 user 消息哈希（不含模型名，避免中途换模型导致 prompt cache 失效）。失败重试才允许切换目标。
- **Provider 特定限制**：
  - **Loomy 2.0**：签到触发上游风险校验时需在客户端人工完成验证；旧导入会话在 2.0 上可能受 `auth/model-session` 限制（见 [`docs/LOOMY_MIGRATION.md`](docs/LOOMY_MIGRATION.md)）。
  - **DuMate**：额度与签到依赖控制台 Cookie；无 Cookie 时额度保持 `unknown` 且 bearer 到期后需重导。
  - **Lingxi**：`access/refresh` 为单链，桌面客户端重新登录会顶掉网关持有的令牌链；需重新导入。
  - **Qoder Intl**：每日签到活动需要原生客户端的 `machineToken` / `machineType`（网关不生成）。
  - **Comate**：Ask 模式工具调用基于提示词投影与双向别名，复杂/重名工具偶发撞内置工具时网关会自动重试或交由别名换源。
  - **视觉输入**：是否支持读图以 `GET /v1/models` 返回的 `polygate.capabilities.vision` 为准。

## 文档索引

| 文档 | 内容 |
| --- | --- |
| [`docs/TUTORIAL.md`](docs/TUTORIAL.md) | 详细教程：部署、接入各 Provider、别名、签到、排障 |
| [`docs/API.md`](docs/API.md) | 三种兼容 API 的请求 / 响应 / SSE / 错误格式与示例 |
| [`docs/ROUTING.md`](docs/ROUTING.md) | 模型别名、窗口校验、账号调度与故障切换规则 |
| [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md) | Linux 构建、systemd、Docker、OpenWrt、反代、备份与升级 |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | 模块职责、依赖方向与架构决策 |
| [`docs/PROVIDERS.md`](docs/PROVIDERS.md) | 14 个 Provider 的协议细节、能力矩阵与实测结论 |
| [`docs/WEB_ADMIN.md`](docs/WEB_ADMIN.md) | 内嵌 Web 管理台说明与安全边界 |
| [`docs/LOOMY_MIGRATION.md`](docs/LOOMY_MIGRATION.md) | Loomy 接入与 cookie→session 链路 |
| [`docs/OFFICEACE_MIGRATION.md`](docs/OFFICEACE_MIGRATION.md) | OfficeAce 双签名与云端授权 |
| [`docs/QWENWORK_MIGRATION.md`](docs/QWENWORK_MIGRATION.md) | QwenWork OAuth、MaaS 换票与双方言 |
| [`docs/TELEAGENT_MIGRATION.md`](docs/TELEAGENT_MIGRATION.md) | TeleAgent 签名、会话/轮次 ID 分层 |
| [`docs/TRAE_MIGRATION.md`](docs/TRAE_MIGRATION.md) | TRAE 3.4.x 登录与 ES256 DeviceProof 刷新 |
| [`docs/DOUBAO_MIGRATION.md`](docs/DOUBAO_MIGRATION.md) | Doubao 登录态导入与工作泳道 |
| [`docs/WORKBUDDY_MIGRATION.md`](docs/WORKBUDDY_MIGRATION.md) | WorkBuddy CN/Intl 差异与思考开关 |
| [`docs/COMATE_CLI_REVERSED.md`](docs/COMATE_CLI_REVERSED.md) | Comate Ask 模式与工具投影记录 |
| [`PROGRESS.md`](PROGRESS.md) | 里程碑、实测记录、剩余问题与版本变更 |
| [`AGENTS.md`](AGENTS.md) | 开发规范与安全红线 |

## 开发

```bash
cargo build
cargo test                                        # 1252 passed
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

测试不依赖真实网络与真实凭据，Mock 上游全部确定性。

## 致谢

PolyGate 的协议事实吸收自下列项目的一手实践（只吸收协议事实与设计结论，未复制其代码）：

| 项目 | 作者 | 参考内容 |
| --- | --- | --- |
| [RobbsLuo/Coding2API](https://github.com/RobbsLuo/Coding2API) | RobbsLuo | 多 Provider 协议事实：CodeArts 会话槽位、签到与额度字段、WorkBuddy / TRAE / OfficeAce / Raccoon 请求头族与签名链路 |
| [Patrick130306/loomy2api](https://github.com/Patrick130306/loomy2api) | Patrick130306 | 讯飞 Loomy 桌面端协议、模型目录、points 账本与 SSE 事件 |
| [chengzhi-c/dsh-wtq-pool](https://github.com/chengzhi-c/dsh-wtq-pool) | chengzhi-c | 账号池设计思路与深色控制台视觉语言（细边框、青绿强调、小圆角） |

## 许可证

本项目采用 [MIT + NO CLAUDE (MITNC-1.0)](LICENSE) 源码可见许可。第 2 条排除了 Anthropic 及该条定义的其他主体。再分发时须保留许可声明及排除条款。

第三方依赖沿用各自的许可证，包括 MIT / Apache-2.0 / BSD / Zlib / ISC 等宽松许可（含多许可选项）。
