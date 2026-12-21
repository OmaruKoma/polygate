<p align="center"><img src="web/logo.png" width="96" alt="PolyGate"></p>

<h1 align="center">PolyGate</h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-5bc4b5" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-1.85%2B-000?logo=rust&logoColor=white" alt="Rust">
  <img src="https://img.shields.io/badge/version-0.2.121-5bc4b5" alt="Version">
  <img src="https://img.shields.io/badge/tests-1244%20passing-59bd91" alt="Tests">
  <img src="https://img.shields.io/badge/providers-14-5bc4b5" alt="Providers">
</p>

<p align="center">
你代不过我你信吗 🤣<br>
<sub>多 Provider 账号池 + Coding Agent API 网关 —— 一个 10 MB 的 Rust 二进制，把 14 个上游的账号池变成三个标准接口。</sub>
</p>

---

PolyGate 用一套加密保存的本地凭据池，向 Claude Code、Codex、Cursor、Cline、Continue 等客户端
提供 **OpenAI Chat Completions**、**OpenAI Responses** 与 **Anthropic Messages** 三种兼容接口。

它解决的是同一个账号被多个客户端反复挤占的问题：账号按 `(Provider, Region)` 隔离，请求按额度、
健康度和会话粘性分派，额度未知就保持未知，失败只在客户端还没看到输出之前切换。

纯 Rust 单二进制（无 Node、无 Python 运行时），默认只监听 `127.0.0.1`，内置 Web 管理台、
SQLite 持久化、账号调度、模型别名、请求日志与签到管理。凭据只以 AES-256-GCM 加密落盘。

选纯 Rust 是为了**能在低内存设备上长期跑**：软路由、NAS、1 GB 内存的小 VPS。没有 JIT、
没有 V8 堆、没有进程外运行时；在 IPQ6000 软路由上实测常驻 18 MB（见[运行时占用](#运行时占用)）。

## 目录

- [截图](#截图)
- [特性](#特性)
- [支持的 Provider](#支持的-provider)
- [快速开始](#快速开始)
- [客户端接入](#客户端接入)
- [架构](#架构)
- [运行时占用](#运行时占用)
- [部署](#部署)
- [配置速查](#配置速查)
- [安全默认值](#安全默认值)
- [已知限制](#已知限制)
- [文档](#文档)
- [开发](#开发)
- [致谢](#致谢)
- [许可证](#许可证)

## 截图

部署在软路由上的实际控制台（14 个 Provider、26 个账号，真实上游流量，累计约 46 亿 token）：

<p align="center"><img src="docs/images/dashboard.png" width="900" alt="仪表盘"></p>

| | |
| :---: | :---: |
| <img src="docs/images/models.png" width="440" alt="模型管理"> | <img src="docs/images/accounts.png" width="440" alt="账号管理"> |
| 模型别名与按 Provider 分组的原生模型 | 账号凭据状态与额度（账号名已打码） |
| <img src="docs/images/checkins.png" width="440" alt="签到管理"> | <img src="docs/images/logs.png" width="440" alt="请求日志"> |
| 每日签到：成功 / 今日已签 / 失败原因 | 请求日志只存元数据，不含提示词与凭据 |
| <img src="docs/images/usage.png" width="440" alt="用量统计"> | <img src="docs/images/login.png" width="440" alt="登录页"> |
| 用量统计：请求数、输入/输出 tokens | 管理员登录（Argon2id + HttpOnly 会话） |

## 特性

**协议层**

- `POST /v1/chat/completions` — JSON 与 SSE，tools / tool_choice、`reasoning_content`、`stream_options.include_usage`
- `POST /v1/responses` — 文本、多轮、function call，完整 SSE 事件生命周期（`response.*`）
- `POST /v1/messages` — Anthropic Messages：system / messages / tool_use / tool_result / SSE
- `GET /v1/models`、`GET /health`；错误体按接口分别遵循 OpenAI / Anthropic 形状
- 三种接口共用一份内部 `ChatRequest`，转换层只在上游边界存在

**账号池与调度**

- 多账号、按 `(Provider, Region)` 隔离，CN 与 Intl 账号永不串号
- 三种策略：轮询、平滑加权轮询、最少连接
- 额度感知：只排除**已知**耗尽账号，未知额度保持 `unknown`，不臆测成 0 或无限
- 失败冷却、并发许可、健康度轮换；403/429 单独处理，客户端错误不冷却账号
- 会话粘性只给真正续接上游会话的 Provider（CodeArts）；其余 Provider 每请求轮转账号，
  同一段多轮对话也能均摊到号池，租约结束自动归还槽位
- 只在可见输出之前故障切换；流式中途失败以 in-stream error 帧结束，绝不静默重放

**模型注册表**

- 别名 → 多目标（provider + upstream model），支持优先级、权重与能力覆盖
- 能力校验（tools / vision / reasoning / context），`provider::model` 消除同名歧义
- 原生模型 ID 始终可用，别名不能遮蔽同名原生模型；控制台按 Provider 分组展示

**运维**

- Web 管理台：授权、账号、额度、签到、告警中心、模型/别名、用量、请求日志、Provider 状态
- 请求日志只记元数据（Provider、账号内部 ID、模型、状态、延迟、token 数），不存内容
- SQLite 迁移内嵌于二进制，启动自动执行；systemd 加固单元、Dockerfile、OpenWrt procd 脚本
- 深色控制台（细边框、小圆角、青绿强调），跟随系统深浅色，移动端可用

## 支持的 Provider

| Provider | Region | 认证方式 | 状态 |
| --- | --- | --- | --- |
| CodeArts（华为云） | CN | 浏览器 OAuth + STS / DPoP 续期 | **LiveVerified** |
| CodeArts（华为云） | Intl | 同上 | **LiveVerified** |
| Qoder（阿里） | CN | OAuth + COSY 网关 | **LiveVerified** |
| Qoder（阿里） | Intl | 同上 | **LiveVerified** |
| WorkBuddy（腾讯） | CN | 设备码 / 登录态 | **LiveVerified** |
| WorkBuddy（腾讯） | Intl | 同上 | **LiveVerified** |
| Loomy（讯飞） | CN | 浏览器授权（回贴 `loomy-desktop://` 深链，cookie→session）或导入会话（14 天） | **LiveVerified** |
| OfficeAce（华为 AgentArts） | CN | 华为云授权（PKCE + DPoP + STS） | **LiveVerified** |
| Doubao（字节，含豆包工作） | CN | 导入桌面端登录态 + 设备三件套（device_id / web_id / fp） | experimental（**豆包工作 5 个第三方模型为实验性**） |
| TeleAgent（中国电信星辰） | CN | `import-teleagent` 导入 tenant:JWT（约 7 天）；模型仅暴露官方 6 个 | **LiveVerified** |
| QwenWork（千问办公） | CN | 浏览器授权（PKCE 回贴回调）或导入 OAuth 对 | **LiveVerified** |
| JoyCode（京东科技） | CN | 浏览器授权（回贴 `pt_key`）或导入 `~/.joycode/auth.json` | **LiveVerified** |
| DuMate（百度） | CN | 导入 personal gateway bearer + 控制台 Cookie（带 cookie 时网关自动重换，不用每天重导） | **LiveVerified** |
| Raccoon（商汤小浣熊） | CN | 浏览器授权（回贴 `office-raccoon://` 深链，保存 access/refresh 配对并自动续期）或导入会话 JWT `xhx_token`（约 30 天） | **LiveVerified**（真实账号 §13.4 七项全测） |
| TRAE（字节） | CN | 导入客户端登录态（refresh JWT，14 天） | **LiveVerified** |
| Mock | — | 无 | 仅测试与本地演示 |

在软路由上的实际部署里，每个 Provider 都有真实账号完成授权：

| 已用真实账号确认的项 | Provider |
| --- | --- |
| 授权 | CodeArts CN/Intl、Qoder CN/Intl、WorkBuddy CN/Intl、Loomy、OfficeAce、Doubao、TeleAgent、QwenWork、JoyCode、TRAE、DuMate、Raccoon |
| 模型目录 | CodeArts CN（10）/Intl（2）、Qoder CN/Intl（11/15）、WorkBuddy CN/Intl（15/23）、Loomy（10）、OfficeAce（24）、Doubao（3 档对话 + 5 个工作模型，工作模型实验性）、TeleAgent（3）、QwenWork（14）、JoyCode（5）、TRAE（35）、DuMate（55）、Raccoon（7 个：sn-glm-5-3 / sn-kimi-k3-1-pro / sn-qwen4-max / sn-sensenova-* / sn-deepseek-v4-1-flash-1017） |
| 对话（网关日志 200） | CodeArts CN、WorkBuddy CN（含 SSE）、Loomy、Doubao CN、TeleAgent CN（含 SSE）、QwenWork CN（两种方言，含 SSE 与工具调用）、JoyCode CN（含 SSE、工具调用与视觉）、TRAE CN（含 SSE 与视觉）、DuMate CN（含 SSE、真实工具调用与视觉）、Raccoon CN（真实账号：普通 200、SSE、工具调用 `get_weather`、断开即取消均通过网关） |
| 额度 | CodeArts CN、Qoder CN、Loomy、OfficeAce、Doubao CN（免费账号为 unknown，不写 0）、TeleAgent CN、QwenWork CN（credits，无总额字段）、JoyCode CN（套餐积分 remaining/total）、DuMate CN（Baidu points，需导入控制台 Cookie；无 Cookie 为 unknown）、Raccoon CN（available_points，每请求 1 分；实测 6299） |
| 签到（每日自动 + 管理台手动） | CodeArts CN、Qoder CN/Intl（+100 credits）、WorkBuddy CN（+100 credits）、TeleAgent CN（每日 100 积分）、TRAE CN（每日签到）、DuMate CN（每日 +500 积分，需导入控制台 Cookie）、Raccoon CN（默认只读对账 `daily_grant`；`checkin.claim_enabled` 开启后可调桌面领取接口，默认关闭） |

签到默认不执行：provider 选项 `checkin.claim_enabled = "true"` 是显式授权，开启后网关为这些
Provider 的每个账号建立每日计划（Asia/Shanghai 00:05 起、每个账号每天最多 5 分钟抖动、1 小时补跑），
由后台调度自动领取；关闭后只做只读探测。管理台仍可随时手动触发单个账号。
表中 +100 credits 是上游回执。

CodeArts Intl 只暴露 `GLM-5.1`、`GLM-5.2` 两个模型（CN 同账号有 10 个），对话与 SSE 均已实测；
签到被上游额度策略拒绝（`TM.00001005`），额度接口不返回 credit 总量，属于账号权益问题，
不是协议问题。

状态含义：

| 状态 | 含义 |
| --- | --- |
| **LiveVerified** | 该 Provider 已用真实账号完成授权，并至少验证了模型目录、对话、额度、签到中的一项 |
| MockVerified | 协议已实现，只用本地确定性 Mock 服务器验证过，未向真实上游发过请求 |
| Unsupported | 上游不提供该能力，明确不实现 |
| CompatibilityGap | 上游接口存在但行为不兼容，已在文档中记录 |

> **MockVerified ≠ LiveVerified**。逐项能力与未验证项见 [`PROGRESS.md`](PROGRESS.md)：
> TRAE Intl 的额度、部分签到与工具调用仍可能返回 unknown/Unsupported；DuMate 的额度与签到需要导入控制台 Cookie，否则显示 unknown。
>
> Comate provider 已于 2026-12-05 移除（autowork 协议没有 tools 字段，客户端工具会被上游忽略），由 DuMate 取代。
>
> 明确不支持，也不会加入：CodeBuddy、ZCode、OpenCode Zen。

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

打开 <http://127.0.0.1:8787/> 完成首次初始化：设置管理员密码（Argon2id），拿到一次性恢复码
并离线保存。之后在「账号管理」完成上游授权，在「模型管理」确认模型目录与别名。

第一次调用：

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer $POLYGATE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "coding",
    "messages": [{"role": "user", "content": "用一句话解释 Rc<RefCell<T>>"}]
  }'
```

流式与工具调用：

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer $POLYGATE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "coding",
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
model = "coding"

[model_providers.polygate]
name = "PolyGate"
base_url = "http://127.0.0.1:8787/v1"
env_key = "POLYGATE_API_KEY"
wire_api = "chat"
```

**Cursor / Cline / Continue**：OpenAI 兼容模式，Base URL 填 `http://127.0.0.1:8787/v1`，
API Key 填 `POLYGATE_API_KEY`，模型名填别名或 `provider::model`。

管理台「系统设置 → 网关 API 密钥」可以给不同客户端单独发 Key、看调用次数与
Token 用量、随时删除；明文只在创建时显示一次。这里管理的 Key 存在 SQLite（只存
SHA-256），增删即时生效，不需要重启。配置文件/环境变量里的 Key 作为 bootstrap
兜底，不在页面里删除。

模型名可以是别名（可挂多个上游目标），也可以是 `provider::model` 形式的原生模型；
同名模型来自多个 Provider 时必须用后一种写法。

### 选模型：别名与直呼

模型名按「先别名、后原生」解析。原生模型有两种写法：

```
coding                                   # 别名：可挂多个 Provider 目标，带优先级/权重
deepseek-v4.1-flash                      # 原生 ID：只有唯一 Provider 提供时可用
codearts-cn::deepseek-v4.1-flash         # 直呼：provider::model，跳过歧义
workbuddy-cn::glm-5.3
qoder-intl::auto
```

`::` 左边是配置里的 Provider **实例 id**（`codearts-cn`、`workbuddy-intl`、`officeace-cn` …），
不是 kind。不同上游经常代理同一批模型（`deepseek-v4.1-flash` 同时出现在 CodeArts、WorkBuddy、
OfficeAce 的目录里），裸 ID 遇到重名会直接返回 400 并列出候选，不会随机挑一个：

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer $POLYGATE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model": "codearts-cn::deepseek-v4.1-flash",
       "messages": [{"role": "user", "content": "hi"}]}'
```

想跨 Provider 自动换号，就建别名，把多个 `provider::model` 挂到同一个名字下
（管理台「模型管理 → 新建别名」，或 `POST /admin/api/model-routes`）。

## 架构

```
                   ┌──────────────────────────────────────────┐
  OpenAI / Anthropic│  api/  chat.completions · responses · messages
  兼容客户端 ───────▶│        │  WireRequest → 统一内部 ChatRequest
                   │        ▼
                   │  model_service  别名解析 / 能力校验 / 目标排序
                   │        ▼
                   │  session_service 会话粘性 + 租约；scheduler 选号/冷却/额度
                   │        ▼
                   │  providers/  codearts · qoder · workbuddy · trae
                   │              loomy · officeace · mock
                   └────────┬─────────────────────────────────┘
                            ▼                    storage/  SQLite(WAL) + 迁移
                     上游 Provider 账号池        security/ SecretBox(AES-256-GCM)
```

依赖方向单向：`providers` 不依赖 `scheduler` / `storage`；`api` 不直接接触具体 Provider；
`storage` 不依赖 `api` / `providers`。详见 [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)。

## 运行时占用

**这个实例实际吃掉的 token**（线上网关 `request_logs` 汇总，2026-11-09 至 2026-12-09）：

| 指标 | 数值 |
| --- | --- |
| 累计请求 | 23,079 次 |
| 累计输入 token | 4,600,910,228（约 46 亿） |
| 累计输出 token | 14,297,620（约 1430 万） |
| **累计总计** | **4,615,207,848（约 46.2 亿 token）** |
| 平均每次 | 约 20 万 token（典型 agent 长上下文会话） |

> 一个普通账号池一个月跑出约 46 亿 token——这就是"免费额度"的真实水位。
> 数字随每次请求增长，`GET /admin/api/usage` 或管理台「用量」页随时可查现值。

**软路由实测**（Kwrt / IPQ6000，4×Cortex-A53，928 MB RAM，aarch64-musl 静态产物）：

| 指标 | 数值 |
| --- | --- |
| 二进制 | 10.8 MiB（11,369,896 B，strip + LTO） |
| 常驻 RSS | 18.2 MB（启动约 21 分钟后采样，9 Provider / 10 账号） |
| 峰值 RSS（VmHWM） | 34.2 MB（含启动期模型目录发现） |
| 线程数 | 8 |
| 虚拟内存 | 36.6 MB |

**Windows 基准**（同机 Mock 上游，16 条 keep-alive 连接、1600 次请求）：

| 指标 | 数值 |
| --- | --- |
| 总耗时 | 0.852 s |
| 吞吐 | ≈ 1878 req/s |
| 平均 / p50 / p95 | 7.27 ms / 4.13 ms / 21.06 ms |
| 常驻内存（空闲 → 满载） | 14.6 MB → 16.7 MB |

内存不随请求量单调增长：请求路径上的分配都是短命的，会持续增长的只有磁盘上的 SQLite 文件；
调度器与会话租约是有界结构。并发流式连接数是唯一的上限来源，每条约几十 KB。
`cargo build` 的 debug 构建会到 60 MB 上下，部署请一律用 `--release`。

## 部署

- 配置：`data/config.toml`（或 `POLYGATE_CONFIG`），完整示例见 [`config.example.toml`](config.example.toml)
- 环境变量：`POLYGATE_API_KEY`、`POLYGATE_MASTER_KEY`、`POLYGATE_LISTEN`、
  `POLYGATE_DATABASE_URL`、`POLYGATE_LOG_LEVEL`、`POLYGATE_TRUST_PROXY`、
  `POLYGATE_SCHEDULER_STRATEGY`
- 密钥不入配置文件；主密钥只来自 `POLYGATE_MASTER_KEY` 或 `data/master.key`（0600，自动生成）

Linux 部署（systemd / Docker / 反代 / 备份 / 升级）见 [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md)；
现成单元文件与镜像定义在 [`deploy/`](deploy/)。

**软路由 / ARM 盒子**：提供 `aarch64-unknown-linux-musl` 静态产物，不依赖路由器 libc，
IPQ6000 / MT7986 / IPQ807x 等 Cortex-A53 平台可直接运行。procd 启动脚本与
环境变量模板在 [`deploy/openwrt/`](deploy/openwrt/)，步骤见
[`docs/DEPLOYMENT.md` §12](docs/DEPLOYMENT.md#12-openwrt--kwrtaarch64-软路由)。

**普通服务器（x86_64）**：Releases 里提供四个产物，按目标平台选一个即可：

| 文件 | 平台 | 链接方式 |
| --- | --- | --- |
| `polygate-<版本>-x86_64-linux-musl` | x86_64 服务器 / VPS / 容器 | 静态，无 libc 依赖 |
| `polygate-<版本>-aarch64-linux-musl` | 软路由 / ARM 盒子 | 静态 |
| `polygate-<版本>-x86_64-linux-gnu` | 常见 x86_64 发行版 | glibc ≥ 2.17 |
| `polygate-<版本>-aarch64-linux-gnu` | ARM64 云主机 / 树莓派 64 位 | glibc ≥ 2.17 |

不确定就用 musl 静态版：拷进 `/usr/local/bin/polygate`，`chmod +x` 后配好
`POLYGATE_API_KEY` 与 `config.toml` 直接运行。

跨架构构建：

```bash
cargo install cargo-zigbuild --locked
cargo zigbuild --release --target aarch64-unknown-linux-musl
cargo zigbuild --release --target x86_64-unknown-linux-musl
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.17
```

## 配置速查

几个常用的开关，完整注释见 [`config.example.toml`](config.example.toml)。

| 配置项 | 默认值 | 作用 |
| --- | --- | --- |
| `server.listen` | `127.0.0.1:8787` | 监听地址；公网部署请保持回环，交给反代 |
| `server.public_url` | 空 | 反代后的公网地址；决定管理台 Origin 校验与 Cookie 的 `Secure` |
| `server.trust_proxy` | `false` | 是否信任 `X-Forwarded-For` / `X-Forwarded-Proto`（只在反代同机时开） |
| `server.max_body_bytes` | 16 MiB | 请求体上限 |
| `server.request_timeout_secs` | 600 | 单次请求超时（含长输出） |
| `server.cors_origins` | 空 | 浏览器跨域白名单；空 = 仅同源 |
| `server.model_list` | `all` | `/v1/models` 广告面：`all` = 别名 + 原生；`aliases` = 只列别名（原生仍可 `provider::model` 调用） |
| `auth.api_keys` / `POLYGATE_API_KEY` | 必填 | 数据面网关 key，≥16 字符，可多把 |
| `admin.setup_local_only` | `true` | 首次初始化只允许 loopback（服务器上用 SSH 隧道做） |
| `admin.secure_cookie` | 跟随 `public_url` | 强制会话 Cookie 带 `Secure` |
| `admin.allowed_origins` | 空 | 额外允许的管理台 Origin |
| `metrics.request_logs` | `false` | 是否把每次请求写进 `request_logs` |
| `metrics.log_retention_days` | 空 | 日志自动保留天数；启动时与每 6 小时清理，空 = 不自动清理 |
| `scheduler.strategy` | `smooth_weighted_round_robin` | `round_robin` / `smooth_weighted_round_robin` / `least_connections` |
| `scheduler.quota_min_ratio` | `0.0` | 已知额度低于该比例时排除账号；`unknown` 永不排除 |
| `scheduler.cooldown_base_secs` / `cooldown_max_secs` | 30 / 600 | 失败冷却的起点与上限 |
| `scheduler.session_ttl_secs` | 86400 | 会话粘性 TTL |
| `database.max_connections` | 4 | SQLite 连接池（上限 8） |

Provider 级开关写在对应 `[[providers]]` 下：

```toml
[[providers]]
kind = "codearts"
region = "cn"
name = "CodeArts CN"
verification = "verified"          # 控制台徽标：verified / experimental / unsupported / unavailable / mock

  [providers.options]
  "checkin.claim_enabled" = "true" # 允许每日签到（默认关闭，写入型操作需显式开启）
```

- `checkin.claim_enabled`：只对支持签到的 Provider 生效；关闭时签到返回 `Unsupported`。
- WorkBuddy 的 `"client.identity" = "impersonate"`：Intl 门户会拒绝缺少官方客户端头族的请求。
- `verification` 只是展示标记，不会改变调度行为；是否真的实测过由你自己负责。

改配置需要重启进程生效（没有热加载），`polygate doctor --config <path>` 可以先做一次离线校验。

## 安全默认值

- 只监听 `127.0.0.1`；公网部署必须置于 TLS 反向代理之后
- 管理面与数据面凭据分离；管理台用 HttpOnly + SameSite Cookie + CSRF + Origin 校验
- 凭据只经 `SecretBox` 加解密；日志、错误、管理 API 不回显 token / cookie / Authorization
- 请求日志不含提示词、消息内容、工具参数
- 未知额度保持 `unknown`（`null`），不当成 0 或无限
- 不生成设备指纹，不实现验证码破解、批量注册、封禁换号续跑、额度与风控绕过

## 已知限制

- **模型目录在启动时发现**：新增账号或 Provider 后需要重启网关，`/v1/models` 才会出现新模型。
  管理台会提示 `restart_required`。
- **Loomy 2.0**：签到属于免费积分领取，上游风险命中会要求 GT4 人机验证，只能在
  Loomy 窗口里人工完成；`tools/polygate-checkin.cmd` 遇到该响应会打印原因并停止。
  模型对话在 2.0 上暂不可用：客户端先用 `auth/model-session` 换取短期凭证，而该接口
  对导入的会话返回 401，需客户端完成一次网页登录后另取凭证（见
  `docs/LOOMY_MIGRATION.md` §3.1）。
- **命令行签到**：`tools/polygate-checkin.cmd` 登录管理 API 后逐个账号签到
  （`--list` 只看状态、`--dry-run` 不写、`--provider` / `--account` 过滤）。
  密码用 `POLYGATE_ADMIN_PASSWORD` 或 `--password-file`，不要放在命令行里。
- **会话亲和**：同一个任务（会话）在别名上只认一个 Provider + 一个账号，TTL 默认 24 h。
  会话 id 依次取自 `X-Session-Id` / `X-Polygate-Session-Id` / OpenAI `user` /
  Anthropic `metadata.user_id`，都没有时用**第一条 user 消息的哈希**——**不含模型名**，
  所以中途换模型不会把任务挪到别的上游（否则 prompt cache 全废、人设会变）。
  账号也一并钉住：经别名解析的请求走亲和绑定，失败重试才允许换账号。
  代价是极长对话可能一直压在一个账号上，换账号需等 TTL 过期或让该账号失败。
- **`provider is not registered`**：管理台探测登录态/刷新额度时出现这句，表示账号的
  (kind, region) 在运行中的 registry 里没有对应的已启用 Provider。管理台导入账号只写
  账号库，**不会**注册 Provider；必须在 `config.toml` 里有对应块并重启：

  ```toml
  [[providers]]
  kind = "workbuddy"
  region = "intl"        # 必须与账号区域一致：intl / cn 是两个独立注册项
  enabled = true
  ```

  常见诱因：配置里没有这个块、`enabled = false`、region 与账号不一致、改完配置没重启。
- **单实例**：调度器状态与 SQLite 写锁都在进程内，不支持多实例共享同一个数据库。
- **图片输入**：上游目录声明 `vision` 的模型（CodeArts 2 个、Loomy 6 个）加上实测确认可读图的
  15 个未声明模型（Qoder / WorkBuddy / OfficeAce），共 23 个模型已用 64×64 纯色 PNG 实测；
  其余模型带图仍返回 400。`GET /v1/models` 的 `polygate.capabilities.vision` 是权威列表。
- **签到需要显式开启**：`checkin.claim_enabled` 默认关闭；是否允许自动化由操作者对该上游负责。
- **DuMate 额度显示 unknown**：账号没有控制台 Cookie 或 Cookie 已失效；网关只读百度 points 账，不猜测数值。
- **Intl 的部分能力受上游影响**：CodeArts Intl 的签到会被上游额度策略拒绝，Qoder Intl 的额度
  可能仍是 `unknown`，WorkBuddy Intl 的签到为 `Unsupported`。
- **Qoder Intl 签到需要原生设备身份**：上游只向携带 Qoder 客户端设备身份的请求下发每日
  100 credits 活动。把安装目录里 `resources/umid/runtime-info.exe` 输出的 `machineToken` /
  `machineType` 写进 `qoder.machine_token` / `qoder.machine_type`；网关不生成这两项。

## 文档

| 文档 | 内容 |
| --- | --- |
| [`docs/TUTORIAL.md`](docs/TUTORIAL.md) | **详细教程**：部署、接入各 Provider、别名、签到、排障 |
| [`docs/API.md`](docs/API.md) | 三种 API 的请求 / 响应 / SSE / 错误格式与示例 |
| [`docs/ROUTING.md`](docs/ROUTING.md) | 模型别名、能力校验、账号调度与故障切换规则 |
| [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md) | Linux 构建、systemd、Docker、反代、备份、升级 |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | 模块职责、依赖方向与技术决策 |
| [`docs/PROVIDERS.md`](docs/PROVIDERS.md) | Provider 能力矩阵与协议差异 |
| [`docs/WEB_ADMIN.md`](docs/WEB_ADMIN.md) | 管理台使用说明 |
| [`docs/LOOMY_MIGRATION.md`](docs/LOOMY_MIGRATION.md) | Loomy 接入：会话导入、协议头、能力与限制 |
| [`docs/OFFICEACE_MIGRATION.md`](docs/OFFICEACE_MIGRATION.md) | OfficeAce 接入：双签名、积分签到、云端授权 |
| [`docs/QWENWORK_MIGRATION.md`](docs/QWENWORK_MIGRATION.md) | QwenWork 接入：OAuth 导入、MaaS 换票、双方言推理 |
| [`PROGRESS.md`](PROGRESS.md) | 里程碑、实测结果、未完成项与已知问题 |
| [`AGENTS.md`](AGENTS.md) | 开发规范与安全红线 |

## 开发

```bash
cargo build
cargo test                                        # 901 passed
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

测试不依赖真实网络与真实凭据，Mock 上游全部确定性。

## 致谢

PolyGate 的协议事实来自这些项目的一手实践。没有它们，每个 Provider 都要从零逆向一遍：

| 项目 | 作者 | 参考内容 |
| --- | --- | --- |
| [RobbsLuo/Coding2API](https://github.com/RobbsLuo/Coding2API) | RobbsLuo | 各 Provider 的协议事实：CodeArts 会话槽位与 `TM.00001041` 并发错误、签到端点与额度字段、WorkBuddy / TRAE / OfficeAce 的请求头族、签名派生与事件格式 |
| [Patrick130306/loomy2api](https://github.com/Patrick130306/loomy2api) | Patrick130306 | 讯飞 Loomy 桌面端协议：14 天会话结构、`traceparent` 头族、模型目录、points 账本与 SSE 事件 |
| [chengzhi-c/dsh-wtq-pool](https://github.com/chengzhi-c/dsh-wtq-pool) | chengzhi-c | 账号池设计：槽位持久化、延迟开放重试、额度分组；Web UI 的视觉语言（深灰分层、青绿强调、细边框、胶囊按钮） |

参考的细节值得单独说一句：Coding2API 把 CodeArts 的槽位并发错误、签到端点与 OfficeAce
的双签名链路讲清楚了；loomy2api 从官方 Electron 客户端 0.9.38 里整理出了 Loomy 的完整
协议文档；dsh-wtq-pool 给出了账号池该有的样子。PolyGate 只吸收协议事实与设计结论，
**没有复制它们的代码**，路由、调度、存储、三种 wire API 与前端均为独立实现。

审计过程与逐条结论见 [`docs/RESEARCH.md`](docs/RESEARCH.md)、[`docs/CHECKIN_RESEARCH.md`](docs/CHECKIN_RESEARCH.md)、
[`docs/CODEARTS_SESSION.md`](docs/CODEARTS_SESSION.md)、[`docs/LOOMY_MIGRATION.md`](docs/LOOMY_MIGRATION.md)。

## 许可证

[MIT](LICENSE)。依赖均为 MIT / Apache-2.0 / BSD / Zlib / ISC 等宽松许可（含多许可选项）。
Coding2API、loomy2api、dsh-wtq-pool 均为 MIT（Copyright 2026 各自作者）；本项目只吸收协议
事实与设计结论，未包含其代码，因此不附带其版权声明。

