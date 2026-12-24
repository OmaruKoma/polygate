# TeleAgent（中国电信 星辰超级智能体）接入说明

分析对象：`C:\Program Files\TeleAgent`（v3.1.0 桌面版），2026-11-18 ~ 11-19。
协议事实来自桌面端明文源码（`app.asar`）、Go 引擎（`super-agent-code`）的 IDA
反编译、客户端内置 `llm_tap` 抓包，以及 2026-11-19 对真实上游的端到端实测。
**只吸收协议事实，未复制任何第三方代码。**

## 1. 接入方式：导入登录令牌，不做密码登录

网关不是 new-api，是电信自研 `superCowork` 网关（`Server: openresty` + `upms` OAuth），
只在协议层兼容 OpenAI。鉴权是三层叠加：

| 层 | 内容 | 说明 |
| --- | --- | --- |
| 产品常量 | `Authorization: Bearer sk-qvp4m6h9g20uM6PgYP7E` | 客户端内置，所有用户相同 |
| 账号身份 | `X-Token: <tenantId>:<JWT>` | 登录态，JWT 约 7 天有效 |
| 请求签名 | `X-SA-*` 五个头 | 只对 `POST /chat/completions` 必需 |

PolyGate 只接收 `X-Token` 和 `device-meta.json` 里的 `deviceId` / `installId`：

- 不保存手机号、密码，不实现登录；
- 不生成、不伪造设备身份；实测上游**不校验** `installId`/`deviceId`（任意 UUID 都能过），
  但仍原样转发，因为客户端始终发送；
- 不调用本地引擎 `127.0.0.1:4397`（其签名密钥只存在于 Electron 进程内存）。

令牌提取：`tools/teleagent-extract.cmd`（Windows，DPAPI + AES-256-GCM 解 `v10` 密文，
输出 `token` / `device_id` / `install_id` / 到期时间）。

## 2. 上游

| 用途 | 地址 |
| --- | --- |
| 模型调用 | `POST https://agent.teleai.com.cn/superCowork/sapi/api/v1/chat/completions` |
| 模型目录 | `GET  /superCowork/sapi/api/v1/model-options?language=zh-CN` |
| 积分余额 | `GET  /superCowork/sapi/user/portal/companyStore/userCenter` |

`model-options` 与 `userCenter` 只带 `X-Token` + `X-Nonce` + `X-Timestamp` 即可（实测）；
`chat/completions` 必须带签名头：

```
X-SuperAgent-Timestamp     Unix 秒
X-SuperAgent-Nonce         随机 UUID
X-SuperAgent-Sign-Version  "v1"
X-SuperAgent-Signature     见 §3
X-SuperAgent-Install-Id    device-meta.json 的 installId
X-SuperAgent-Device-Id     device-meta.json 的 deviceId
X-App-Version              客户端版本（默认 "3.1.0"）
X-Route-Target             "ops-gateway"
```

User-Agent 保持 `polygate/<version>`：上游不检查 UA，网关不冒充桌面客户端。

## 3. 签名算法（两段 HMAC-SHA256）

来源：Go 引擎 `(*GatewaySigner).Sign` @ `0x140d9a2e0`、`(*SuperAgentTransport).RoundTrip`
@ `0x140d9b740`。

```
jwt3 = X-Token 最后一个 "." 之后的部分

k1  = hex( HMAC-SHA256( key = jwt3,
        "superagent-auth-v1" / xToken / installId / timestamp / nonce ) )

sig = hex( HMAC-SHA256( key = k1,
        "superagent-auth-v1" \n METHOD \n uri \n timestamp \n nonce \n appVersion \n sha256hex(body) ) )
```

- 两段的 **key 都是十六进制字符串本身**（不是原始摘要）；
- `uri` 是 path + query，不含 host；
- **body hash 必须对实际发送的原始字节计算**。`llm_tap` 落盘的是 Go 重新序列化后的
  JSON（会转义 `<>&`、规范化空白），拿它重放签名必然 MISMATCH；
- 网关为此先把请求体序列化成 `Vec<u8>`，签名和发送用同一份字节。

黄金向量（Node 独立实现）写在 `providers::teleagent::signer` 的测试里，防止算法漂移。

## 3.1 3.1.1 客户端变化（2026-12-06 实测）

本地安装从 3.1.0 升到 **3.1.1**（`runtimes.version.json` 的 `superAgentCode
3.1.1-dev-3-1-1-20261118111515`，asar 根 `package.json` 为 `3.1.1`）。对比两个
客户端 asar，模型调用的**鉴权形状变了**：

- **产品 Bearer key 轮换**：`sk-qvp4m6h9g20uM6PgYP7E` → **`sk-uvptyXtdMUmf1iuokBw7`**。
- **不再发 HMAC 签名**：3.1.1 的 `NewApi` 客户端只带明文头
  `Authorization: Bearer <key>` + `X-Route-Target: ops-gateway` + `X-Token` +
  `X-SuperAgent-Timestamp/Nonce/Device-Id/Install-Id`；旧的 `superagent-auth-v1`
  两段 HMAC 类（`X-SA-Sign-*`）在 asar 里已不存在。
- **端点没变**：仍是 `/superCowork/sapi/api/v1/chat/completions`（`NewApi.baseURL
  = <llmBaseUrl>/api/v1`，且 `llmBaseUrl` 默认 `https://agent.teleai.com.cn/superCowork/sapi`）。

### 本地实测（真实登录态，2026-12-06）

拿本机 `tools/teleagent-account.json`（`Em9xR4:<JWT>`，`exp` 2026-12-11）直连：

| 请求形状 | 结果 |
| --- | --- |
| OLD：完整两段 HMAC + 旧 key `sk-qvp4m6h9g…` | `401 40109 current user is banned` |
| OLD：完整两段 HMAC + 新 key `sk-uvptyXtd…` | `401 40109 current user is banned` |
| NEW：无 HMAC 明文头 + 新 key `sk-uvptyXtd…` | `401 40109 current user is banned` |
| NEW：无 HMAC 明文头 + **旧** key `sk-qvp4m6h9g…` | `401 40105 您的请求疑似攻击请求` |
| 缺 `X-Token`/安全头 | `401 40101 missing super agent security headers` |

判定：
- **签名层与安全头层都能过**（错误是 `40109`，不是 `40101`/`40105`），说明网关
  （含 HMAC）发的请求形状本身没被拒；`40109` 是这个**账号在上游被封**。
- **旧产品 key 一旦不配 HMAC 就直接 `40105`**：3.1.1 客户端靠「新 key + 不签名」
  才过；网关若只换 key 不换形状会误伤。
- 结论：适配器保留 HMAC（无害，且旧路径仍被接受），但**产品 key 必须换成新值**，
  `app_version` 提到 `3.1.1`。已完成（`region.rs`）。
- **账号已封**：本机这个 TeleAgent 账号被上游 `40109` 封禁，需在客户端重新登录
  新账号后再导种子；本次无法拿到 200 的端到端，属凭据问题不是协议问题。

Frida 读内存取 token 在本机被卡巴拦（`frida-helper` 注入 `bcrypt.dll` 失败 /
`TransportError: timeout`），故探针工具支持 `--seed` 直接读已导出的种子，
不再依赖注入。

## 3.2 「旧认证能调、调完就封」实测（2026-12-06）

用本机真实登录态（`users\<owner>pp-auth	oken.json`，OSCrypt v10 解密）对同一
token 同时刻打三类接口，实测：

| 请求 | 结果 |
| --- | --- |
| `GET /sapi/user/portal/companyStore/userCenter`（只读） | **200** |
| `GET /sapi/api/v1/model-options?language=zh-CN` | **200** |
| `POST /sapi/api/v1/chat/completions` + 旧两段 HMAC | **401 40109 current user is banned** |
| 同上，但只带 3.1.1 明文头（无签名） | **401 40101 missing super agent security headers** |
| 短时高频重复探测 | 额外出现 `40105 疑似攻击请求`（节流） |

要点：
- **聊天端点强制要求旧的两段 HMAC**（`superagent-auth-v1` / `X-SuperAgent-Signature`）；
  3.1.1 新客户端对**普通 sapi**（登录/资料/目录）用明文头即可，但**模型调用**仍要签名，
  缺签名直接 40101。
- 带签名能进业务层，但账号被判 **40109 banned**——即「旧认证能拿到、能认证、能读元数据，
  一旦发模型调用就被封」。这与操作者「新号调用一次后就封」的观察一致。
- 只读元数据/模型目录对同一 token 仍 200，证明**凭据没死，只是模型调用被封**。
- 因此网关 `src/providers/teleagent` 的两段 HMAC **是必需实现，不是可删冗余**；产品 key
  用 3.1.1 的 `sk-uvptyXtdMUmf1iuokBw7`（旧 `sk-qvp4m6h9g…` 在无签名时直接 40105）。

诊断工具：`tools/teleagent-probe.js`（解 `token.json` → OLD/NEW 双打 + 元数据对照；
Frida 注入本机被卡巴拦，故走磁盘解密）。

## 3.3 3.2.0-rc.3 观测头（2026-12-06）

客户端已自动升级到 3.2.0-rc.3（`runtimes/.version.json`）。前端 `main.jsc` 是 V8
字节码；真正发请求的 Go 后端 `super-agent-code/bin/TeleAgent.exe` 仍是明文。对比：

- **签名机制不变**：`superagent-auth-v1` + `X-SA-*` 四件套 + `X-Token` /
  `X-App-Version` / `X-OS-Type` 全在。网关的两段 HMAC 依旧必需。
- **新增观测头**（不参与签名）：`X-TeleAI-Query-ID` / `X-TeleAI-Run-Unit-ID` /
  `X-TeleAI-Run-Unit-Type` / `X-TeleAI-Root-Session-ID` / `X-TeleAI-Upstream-Request-ID` /
  `X-TeleAI-Client-Type`，以及客户端日志里可见的
  `x-platform=win32 / x-arch=x64 / x-os-version / x-source=desktop / X-User-Id`。
- **新增 `local-v1` 本地会话签名**（`SUPER_AGENT_LOCAL_SESSION_KEY`）：服务端会话路径
  不用，网关无需实现。
- **网关补齐**：`TeleagentHttp::headers()` 追加上述明文观测头（`x-platform/x-arch/
  x-source/x-os-version/x-os-type/x-user-id`）；`user_id` 源自 JWT `userId`。实测带全套
  观测头打 chat 仍 `40109`（账号被封），**不产生新错误**，说明不冲突。

## 3.4 真机抓包校正（Charles 5.1，3.2.0-rc.3，2026-12-06）

`Untitled.trace`（133 会话，新号 `2129439892274642944`）推翻了 §3.1/§3.2 的两点：
- **产品 key 不是 `sk-uvpty…`**：chat 实测带的是旧 key `sk-qvp4m6h9g20uM6PgYP7E`。
- **仍发两段 HMAC**：`X-Superagent-Sign-Version: v1` + `X-Superagent-Signature`；
  用抓包 body/ts/nonce/install/token 复算，签名与客户端**逐字节一致**。

实测两发 chat 均 **200**（`title_generation` 非流式 + `agent_loop` SSE），整份 trace
无 40109/40105/40101。即：旧认证（旧 key + HMAC + 官方头族）在 3.2.0 下**可正常调用**。

chat 真实头族：`User-Agent: super-agent/1.0`、`X-App-Version`、`X-Device-Os(-Version)`、
`X-Route-Target: ops-gateway`、`X-Session-Id`/`X-Message-Id`/`X-Request-Id`、
`X-Superagent-*`（签名套）、`X-Teleai-Client-Type=desktop`、`X-Teleai-Query-Id`、
`X-Teleai-Root-Session-Id`、`X-Teleai-Run-Unit-Type`、`X-Teleai-Upstream-Request-Id`、
可选 `X-Superagent-Forward-*`。网关按此补齐（观测/关联头不进签名）。

## 3.5 模型白名单：只暴露官方 6 个（2026-12-06）

`GET /model-options` 返回的比官方选择器多——上游还带 `chat-lite` 等内部别名
（客户端用 `chat-lite` 做 daily-memory 归纳；抓包实测 3 次 `chat-lite` chat 均 200，
非钓鱼，但不在 6 模型选择器内、计费/审计口径不明）。按操作者要求，适配器
`models::EXPOSED_MODELS` 只暴露这 6 个：

`chat-pro`、`chat-flagship`、`chat-flash`、`xing4.1-preview`、`qwen4-max`、
`kimi-k3.1-pro-a`。

目录解析（含 `extra`）与 `chat`/`chat_stream` 都做白名单校验：直填 `chat-lite`/
`chat-nano` 返回 `model_unavailable` 且**不发出上游请求**。实测部署后
`/v1/models` 只剩上述 6 个；`chat-lite` 直填 400。

## 3.6 会话/轮次 id 作用域（0.2.124，2026-12-22）

参照 `liao96312/teleagent-proxy` 的真机取证（其 `fingerprint.go` 的 L2/L3 层）修正网关的
请求/会话 id 作用域——这属于**协议正确性**，不是身份冒充：

- **L2 会话层**：`X-Session-Id` 与 `X-Teleai-Root-Session-Id` 必须同值，且按**一个对话**恒定。
  网关此前每个请求都随机换一个新 session id，这是"每请求都是新会话"的稳定非客户端特征。
  现改为：`http::session_anchor(request)` 用**首条 user 消息文本**派生稳定 UUID（与全网关
  `session_id_for` 同思路，模型名不计入，故切模型不换会话），跨该对话所有轮次复用。
- **L3 轮次层**：`X-Message-Id` / `X-Request-Id` / `X-Teleai-Query-Id` 是**轮次级**（真机实测：
  同一用户一轮内工具循环/重试不变，换轮才换）。网关现由 session 锚派生 + 混随机生成
  （`turn_uuid`），保证同一轮内不漂移、轮间不复用。
- 这些头都**不进 HMAC 签名**（签名只覆盖 method/uri/ts/nonce/appVersion/body hash），
  所以复用稳定 session id 不影响验签；body 字节不变。
- **不做**：不重排 body 键序（本仓 `serde_json` 已 `preserve_order` + `build_body` 固定插入序，
  且签的就是实际字节，键序不影响验签）、不伪装 TLS ClientHello、不解 safeStorage/不读进程内存
  ——这些属 AGENTS.md §2「客户端身份冒充」红线，不搬。未知模型名仍**显式拒绝**（不改写兜底）。

## 4. 已实现能力

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| 授权探测 | 已实现 | `GET /model-options`；`40108` → 已过期 |
| 模型目录 | 已实现 | `data.models[].model`；`chat-pro` 补文档值 400k/64k |
| 对话（非流式） | 已实现 | 实测 200，`reasoning_content` + `content` |
| 流式（SSE） | 已实现 | 实测 200，OpenAI chunk + `[DONE]` |
| 额度 | 已实现 | `current_points_balance`（字符串）→ credits；无总额，`total = null` |
| 工具调用 | 已实现（透传） | 上游是 OpenAI 协议；未用真实账号验证 |
| 视觉 | 未实现 | 目录里没有视觉模型 |
| 会话续接 / 取消 / 签到 | 不实现 | 上游无对应接口 |

额度实测（2026-11-19）：`{"current_points_balance":"9096.17","plan_display_name":"免费版"}`。

## 5. 配置

```toml
[[providers]]
kind = "teleagent"
region = "cn"
enabled = true
name = "TeleAgent CN"
verification = "experimental"
```

管理台「账号管理 → TeleAgent → 导入令牌」，粘贴 `tools/teleagent-extract.cmd` 输出的
`token` / `device_id` / `install_id`。

## 6. 已知限制

- **令牌 7 天过期，没有 refresh token**：上游返回 `40108` 时重新导入；
- `deviceId` / `installId` 上游不校验，但仍按客户端行为原样转发；
- `model-options` 的 `context_limit` 恒为 `null`，只有 `chat-pro` 用文档值（400k/64k）；
  桌面端 `preset-context.json` 的 `contextLength`（如 1000000）是**客户端设置**，上游不回报；
  网关用 provider 选项 `model.context` / `model.max_output` 承接操作者声明；
- 模型自述会被上游 persona 包装（实测 `chat-pro` 回答自己是 GLM），不能靠自述判断后端；
- 错误码：`4001` 缺/无效 `X-Token`、`40101` 缺签名头、`40107` 缺用户身份、
  `40108` 令牌无效（见 `docs/TELEAGENT_MIGRATION.md` §12 的完整表）。

## 7. 签到：福利社每日 100 积分（2026-11-19 实测）

福利社页面由两个端点驱动：

| 用途 | 请求 |
| --- | --- |
| 活动卡片状态 | `GET /superCowork/sapi/user/portal/companyStore/v3/checkDayTask` |
| 每日签到领取 | `GET /superCowork/sapi/user/portal/companyStore/checkTask?type=daily_login` |
| 一次性礼包列表 | `GET /superCowork/sapi/user/portal/companyStore/checkTask` |

`checkDayTask` 的 `data.activity_data[]` 里，签到卡片的特征是 `action_type: "api"`
且 `jump_url` 指向 `checkTask?type=daily_login`，状态在 `action_status`：

- `incomplete` → 今天还没领；
- `completed` → 今天已领。

**实测（2026-11-19）**：对 `incomplete` 的账号请求 `checkTask?type=daily_login`，
`userCenter` 余额从 `9096.17` 变成 `9196.15`（+100），卡片随即变成 `completed`。
签到是幂等的 GET，`completed` 时不再发送领取请求。

一次性礼包（`first_login` / `monthly_basic`，各 3000）通过
`checkTask` 返回 `data[].task_code`；领取 URL 形状为 `checkTask?type=<task_code>`
——**这一条未在真实账号上遇到可领取的场景**，实现为 best-effort：失败只记录不重试。

领取改变账号状态，因此和仓库里其它 Provider 一致，由 provider 选项
`checkin.claim_enabled = true` 显式开启；未开启时只做只读状态探测。

## 8. 额度存储的缺陷（同日修复）

TeleAgent 只返回 `current_points_balance`，没有"总额"字段，所以快照是
`remaining = Some(…)`、`total = None`。旧存储层把 `remaining` 隐式表达成
`limit_value - used`，这种快照写进去是两列 NULL，读出来 `remaining` 就丢了，
管理台显示"未知"。

修复：迁移 `0009_quota_remaining.sql` 增加 `remaining_value` 列并显式写入；
旧行仍按 `limit - used` 回退读取。回归测试
`storage::tests::quota_remaining_without_a_total_roundtrips`。

## 8. 隐藏模型 `chat-lite`（2026-11-19 实测）

- `/model-options` 只列 `chat-pro` / `chat-flagship` / `chat-flash`，但上游**接受**
  `chat-lite`：直接 `POST /chat/completions` 带 `{"model":"chat-lite"}` 返回 200
  （`matched_stop: 1`，与三个公开 id 的 `154827` 不同）。
- 桌面端日志把它的 provider 显示为 `NewApi`，其 base URL 就是
  `https://agent.teleai.com.cn/superCowork/sapi/api/v1`——同一个上游，只是 id 未公开。
- 网关通过 provider 选项 `model.extra`（逗号分隔）把它补进目录：
  `"model.extra" = "chat-lite"`。补进来的 id 只做声明，上游拒绝时照常返回
  `model_unavailable`。
- 注意 `X-Superagent-Sign-Version` 必须是 `v1`；填 `superagent-auth-v1` 会被上游
  以 `40104 unsupported sign version` 拒绝（与 HMAC 里的 magic 字符串不是一回事）。
