# TeleAgent 反代技术说明

> 面向运维/开发：把 TeleAgent（中国电信星辰超级智能体）的上游接进自己的反向代理、
> 网关或账号池时需要知道的全部协议细节。所有结论来自 2026-11-18 对桌面客户端
> 3.1.0（Go 引擎 `super-agent-code`）的逆向，以及 2026-11-19 的实时实测，
> 证据以 `src/providers/teleagent/*` 与 `docs/TELEAGENT_MIGRATION.md` 为准。

## 1. 目标与定位

- **唯一部署**：`https://agent.teleai.com.cn`。CN 登录态在任何其它区域都无效，
  反代侧不要设计多区域容灾。
- **协议**：上游完全 OpenAI 兼容（`chat/completions` 非流式 + SSE 流式），
  反代只需做"转发 + 鉴权头 + 签名"，不需要理解模型语义。
- **鉴权是两层**：
  - 产品常量 `Authorization: Bearer sk-qvp4m6h9g20uM6PgYP7E`（标识"这是 TeleAgent 客户端"）；
  - 账号令牌 `X-Token: <tenant>:<JWT>`（真正绑定账号，约 7 天有效，**没有 refresh token**）。

## 2. 端点

| 用途 | 方法与路径 | 是否签名 |
| --- | --- | --- |
| 模型目录 | `GET /superCowork/sapi/api/v1/model-options?language=zh-CN` | 否（仅需 X-Token/nonce/timestamp） |
| 对话 | `POST /superCowork/sapi/api/v1/chat/completions` | **是**（`X-SA-*` 签名集） |
| 用户中心/额度 | `GET /superCowork/sapi/user/portal/companyStore/userCenter` | 否 |
| 每日任务卡片 | `GET .../companyStore/v3/checkDayTask` | 否 |
| 一次性任务列表 | `GET .../companyStore/checkTask` | 否 |
| 每日签到 | `GET .../companyStore/checkTask?type=daily_login` | 否 |

**反代关键点**：只有 `POST /chat/completions` 需要签名。其余只读 GET 只需原样带
`X-Token`、`X-Nonce`、`X-Timestamp`、`X-App-Version`、`X-Route-Target` 即可通过，
所以**只读端点可以透明转发**，不必实现签名。

## 3. 请求头

所有请求都带：

```
Authorization:  Bearer sk-qvp4m6h9g20uM6PgYP7E
X-Token:        <tenant>:<JWT>
X-Nonce:        <uuid v4>
X-Timestamp:    <unix 秒>
X-App-Version:  3.1.0
X-Route-Target: ops-gateway
Accept:         application/json | text/event-stream
User-Agent:     polygate/<version>   # 上游不校验 UA，无需伪装客户端
```

`POST /chat/completions` 额外带 `X-SA-*`：

```
X-Superagent-Timestamp:   <同 X-Timestamp>
X-Superagent-Nonce:       <同 X-Nonce>
X-Superagent-Signature:   <见 §4>
X-Superagent-Sign-Version: v1            # 注意：必须是 "v1"，不是 magic 串
X-Superagent-Install-Id:  <installId>
X-Superagent-Device-Id:   <deviceId>
```

> **坑**：`X-Superagent-Sign-Version` 填 `superagent-auth-v1`（HMAC 里的 magic 串）
> 会被上游以 `40104 unsupported sign version` 拒绝。`superagent-auth-v1` 只出现在
> HMAC 消息体里，不作为版本号。

## 4. 签名算法（两步 HMAC-SHA256）

从客户端 Go 引擎 `(*GatewaySigner).Sign` 逆向，经独立实现（Node）验证过的黄金向量：

```
k1 = HMAC_SHA256(key = jwt3,
                  "superagent-auth-v1"/token/installId/ts/nonce)
sig = HMAC_SHA256(key = hex(k1),
                  "superagent-auth-v1\n" + METHOD + "\n" + uri + "\n" + ts + "\n"
                  + nonce + "\n" + appVersion + "\n" + hex(sha256(body)))
```

- `jwt3` = JWT 第三段（签名段），是外层 HMAC 的 key。
- `uri` = **路径 + 查询**（`/superCowork/sapi/api/v1/chat/completions`），**不含 host**。
- `body` = **实际发送的原始字节**，签名和发送必须用同一份字节。
- 两个 HMAC 的 key 都是 **ASCII 十六进制字符串**，不是原始摘要。

**黄金向量**（`token=Em9xR4:aaa.bbb.ccc, install=install-123, ts=1700000000,
nonce=nonce-1, body={"model":"chat-pro"}`，方法 `POST`，uri 为 chat 路径）：

```
k1 = 3e4177afadff64ea32c64ffafbe403e167220915a0b4677ec1795c8abf7ebd39
sig = 05b80e74f58afad1e438a4102408a2fc6ebb33c05a02cc094cbffc36305b07cd
sha256(body) = 51c7c91721a45b24be9f1e000006da7d3be4294b24434207b2cce64a47d74ff0
```

**反代实现注意**：
- body 必须先序列化成 `Vec<u8>`/`Buffer`，签名和发送引用同一份字节。
  任何"解析 JSON → 重新序列化"的中间层都会改变字节、破坏签名
  （实测：拿抓包里 Go 重新序列化后的 JSON 重放，必然 MISMATCH）。
- 时间戳、nonce 每次请求现生成，不需要和服务端做时间同步（窗口较宽）。

## 5. 身份与凭据

- 令牌形如 `<tenantId>:<JWT>`，JWT 三段用 `.` 分隔，约 **7 天** 过期，**无 refresh token**。
  上游返回 `40108` 时，需要用户重新导出/导入新令牌。
- `deviceId` / `installId` 上游**不校验**（实测任意 UUID 都通过），但客户端恒发送，
  反代应原样透传以保持行为一致。
- 令牌是密钥：`X-Token` 参与签名，必须按敏感凭据处理，落盘加密、日志脱敏。
- 令牌有效期可本地预估：解析 JWT payload 的 `exp`，仅作提示，**以服务端为准**。

## 6. 模型目录与隐藏模型

- `GET /model-options` 返回 `{"code":0,"data":{"models":[{"model":…}]}}`，
  每项含 `display_name`、`description`、`points_multiplier`，**`context_limit` 恒为 `null`**。
- 公开目录只有 3 个：`chat-pro` / `chat-flagship` / `chat-flash`。
- **`chat-lite` 是隐藏模型**：`/model-options` 不列，但 `POST /chat/completions`
  带 `{"model":"chat-lite"}` 直接返回 200。要暴露它，反代侧需自行声明
  （PolyGate 用 `model.extra` 选项把隐藏 id 补进目录，不重复已列项）。
- 上下文长度上游不回报，只能由操作者声明（PolyGate 用 `model.context` /
  `model.max_output` 承接，上游给真值时不覆盖）。

## 7. 分词器指纹（判断后端的旁证）

模型自述不可靠（上游会套 persona，`chat-pro` 会自称 GLM）。可作为旁证的客观指纹：

- **停止 token**：`chat-pro` / `chat-flagship` / `chat-flash` 的 `matched_stop`
  都是 `154827`；`chat-lite` 是 `1`（不同 tokenizer 家族）。
- **tokenizer 增量**：对固定探针测 `prompt_tokens` 增量，与已知分词器比对。
  实测 `chat-lite` 与 `officeace` 的 `deepseek-v4.1-flash-1017` 对 DeepSeek-V3
  官方 tokenizer **22/22 探针增量完全一致（差 0）**，GLM-4.6/Qwen2.5/Llama-3.1 均有偏差。
  说明 chat-lite 与该 1017 走的是 DeepSeek-V3 分词体系。
- 用 `max_tokens: 1` 单条消息即可取 `prompt_tokens`，不产生输出开销。

## 8. 响应与流式

- 非流式：OpenAI `chat.completion`，含 `choices[].message.content` 与
  `reasoning_content`（思考内容）、`usage`（含 `reasoning_tokens`）。
- 流式：`text/event-stream`，OpenAI chunk + `data: [DONE]`。
- `metadata.weight_version` 等字段各模型不同（如 `chat-lite` 带 `weight_versions` 区间）。

## 9. 错误码

上游错误信封 `{"code":…,"message":…}`（`code` 0/200 为成功）。关键码：

| code / 状态 | 含义 | 反代处理 |
| --- | --- | --- |
| `4001` | 令牌缺失/被拒 | 视为鉴权无效 |
| `40108` | 令牌失效 | 提示重新导入新令牌 |
| `40101` | 安全头（签名）被拒 | 检查签名是否对得上原始字节 |
| `40107` | 用户身份丢失 | 检查 X-Token |
| `40104` | sign version 不支持 | 检查 `X-Superagent-Sign-Version` 是否为 `v1` |
| HTTP 402 | 积分耗尽 | 额度耗尽 |
| HTTP 429 | 限流 | 退避/换账号 |
| HTTP 404 | 资源不存在 | 模型不可用（如未声明的隐藏 id） |
| HTTP 5xx | 上游异常 | 不可重试为确定结果，避免重复执行 |

**重试语义**：`401`/`403`/`402`/`429`/模型不匹配属于安全重试；传输失败、超时、5xx
属"不确定"，上游可能已执行，**不要自动重复**，应原样返回。

## 10. 额度与签到

- 额度：`userCenter` 返回字符串 `current_points_balance`，换算为 credits，
  **无总额**（`total = null`，保持 unknown，不写 0 或无限）。
- 签到：需显式开启（PolyGate 用 `checkin.claim_enabled = true`）。
  每日 +100 积分（实测 9096.17 → 9196.15）。签到是**写入型操作**，默认关闭，
  是否允许自动化由操作者对该上游负责。

## 11. 反代落地方式

### 11.1 透明转发（nginx / OpenResty / Caddy）

适合**只读端点**（model-options、userCenter、签到）和**不改动 body 的 POST**。

```nginx
location /superCowork/ {
    proxy_pass https://agent.teleai.com.cn;
    proxy_http_version 1.1;
    proxy_set_header Host agent.teleai.com.cn;
    proxy_set_header X-Real-IP $remote_addr;
    # 保留客户端的 X-Token / X-Nonce / X-Timestamp / X-SA-* 原样透传
    proxy_pass_request_headers on;
    proxy_buffering off;            # SSE 必须关闭缓冲，否则看不到逐 token
    proxy_read_timeout 900s;        # 与上游 900s 请求超时对齐
}
```

**注意**：透明转发依赖"body 字节不变"。若中间层做了 JSON 重序列化、
压缩改写或注入字段，签名会失效。nginx 默认不改写 body，可安全透传。

### 11.2 自签名的中继网关（PolyGate 的做法）

当需要在上游前做账号池、并发控制、额度/签到、模型别名时，网关自行持有
`<tenant>:<JWT>`，对每次请求**现算签名**（§4），并用同一份 body 字节发送。

- 签名与发送共用同一 `Vec<u8>`，杜绝字节漂移。
- 客户端只对网关发起一次调用，网关再对上游发起真实请求；网关侧再叠加
  API key、CORS、会话亲和等能力。
- 不伪装客户端：`User-Agent` 保持 `polygate/<version>`，上游不校验 UA。

### 11.3 必做的安全项

- 令牌只经加密存储（如 `SecretBox`）落盘，日志/错误/管理 API 不输出
  token、cookie、`Authorization`。
- 网关 `/v1` 若面向浏览器，配置 CORS 源，否则浏览器端工具会回退到海外代理，
  把请求绕一圈（实测显著变慢）。
- 上游是 CN 部署，反代侧的出站保持直连，不要过境外代理（会引入 RTT 与限速）。

## 12. 已验证 / 未验证

- 已实时验证：模型目录、非流式与流式对话、额度、每日签到、签名黄金向量、
  chat-lite 隐藏模型、各模型 `matched_stop`、chat-lite 的 DeepSeek-V3 分词指纹。
- 未验证：`deviceId`/`installId` 被上游真实校验的场景（当前不校验）、
  工具调用（`tools`）透传的上游实际接受度、多账号并发上限的上游侧精确数值
  （上游 `userCenter` 报告 `max_concurrent_tasks: 3`，据此实测约 3 并发后开始排队）。
