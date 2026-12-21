# Comate CLI 逆向记录（`@comate/comatecli@2.0.0`）

证据：2026-12-06 本机解包 + 真实 license（llilybug）端到端实测 + `HTTP_HOST` 指向本地抓包 mock
取得的原始请求线。包内文件位置都按解包后的 `package/` 路径标注。

## 1. 包结构

| 文件 | 作用 |
| --- | --- |
| `bin/zulu-tui.mjs` | 入口；默认渲染 TUI，子命令解析在 `dist/index.js` |
| `dist/index.js`（2.0 MB） | 命令表、鉴权、`/api/v2/api/models/available`、serve |
| `dist/zulu/index.js`（524 KB） | CLI 的 serve HTTP 服务、会话/审批卡、模型解析 |
| `dist/zulu/chunk-riLt5CoU.js`（6.3 MB） | 真正的推理内核 `execute()` / `executeNonStream()` / SSE 解析 |
| `dist/zulu/chunk-BxSUiYhP.js`（2.4 MB） | 传输层（axios/SSE/证书） |
| `node_modules/` | 打包依赖（axios 1.16.1 等） |

`runtime-dependencies.json` 声明 Node ≥ 20.10。代码用 esbuild/rollup 风格压缩，单行巨型函数，
函数名还有保留（`getRequestUserHeader`、`getBaseUrl$1`、`createAgentTask`、`execute`），可直接搜。

## 2. 平台与地址

```js
SAAS_API_HOST     = "https://comate.baidu.com"       // 个人版 (SaaS)
INTERNAL_API_HOST = "https://comate.baidu-int.com"   // 内网版
SAAS_TEST_API_HOST= "https://comate-external-test.now.baidu.com"
INTERNAL_TEST_API_HOST = "https://comate-test.now.baidu-int.com"
```

选择逻辑：`PLATFORM` / `ENVIRONMENT` 环境变量覆盖；默认 INTERNAL+PRODUCTION。
`HTTP_HOST` 会**整体重写每个请求的 origin**（拦截器里做），是抓包/改向的开关。
`ZULU_SERVICE_HOST` 只重写 `getBaseUrl$1()` 的 autowork 前缀（默认 `/api/aidevops/autocomate`）。
实测把 `ZULU_SERVICE_HOST` 指向 PolyGate 会立刻报 `Model not found`，因为它先拿远端模型清单校验。

## 3. 鉴权

两条登录态（`dist/zulu/index.js` 的 `Ls` 单例）：

1. **SaaS license**：调用 `GET /api/key/valid/<license>`，返回 `data:true` 才算过。
   - 之后 `validatedAuthInfo = {platform:"SAAS", authType:"license", license:<...>}`；
   - 请求头 `login-name` / `Uuap-login-name` = **URL 编码**后的 license；`X-Source: COMATE`；
     `plugin-version: zulucli-4.13.0`；`x-skip-fcnap: yes`；
   - `uploadBaseInfo.license` 与 `uploadBaseInfo.username` 都填 license 值。
2. **内网 PToken**：`ZULU_PLATFORM_TOKEN` + `ZULU_USERNAME`，或本地 `~/.comate-engine/login*`。
   - 走 `ZULU_CLI_EMBEDDING_*` / `ZULU_BILLING_TOKEN` 计费头。

`comatecli serve -l/-t/--username` 是可选鉴权：`applyServeAuthEnv()` 先清掉
`ZULU_SERVE_LICENSE|PTOKEN|USERNAME|SESSION_AUTH_ENABLED`，只按你给的 flag 重建；
不给则 `/api/v1/conversations/*` 一律 403 `Session API is disabled without explicit zulu serve auth`。

## 4. 推理线（核心，实测请求体）

三步握手 + 一次流：

```text
POST {base}/rest/autowork/v2/conversation        -> {code, data:{id}}          // 新会话 id
POST {base}/rest/autowork/v1/title/generate      -> SSE（标题助手，可跳过）
POST {base}/rest/autowork/v2/task                -> {code, data:{taskId}}      // 新任务
GET  /api/v2/api/models/info/autoModelCheck?key=… &modelKey=…                     // 模型信息
POST {base}/rest/autowork/v2/execute             -> text/event-stream    // 主推理
POST {base}/rest/autowork/v2/execute-sync        -> JSON {frames:[...]}   // 非流式
POST {base}/rest/autowork/v2/tool/cache/keepalive
GET  {base}/rest/autowork/v1/token-usage?taskId=…
```

`{base}` = `ZULU_SERVICE_HOST` 或 `/api/aidevops/autocomate`。

`execute` 请求体（实测，字段顺序即真实结构）：

```json
{
  "username": "<license>", "ide": "zulucli", "ideVersion": "1.7.16",
  "pluginVersion": "4.13.0", "taskId": 77, "conversationId": 42, "agentId": 1,
  "uploadBaseInfo": {
    "os": "Windows 11", "osVersion": "Windows 11",
    "extName": "zulucli", "extVersion": "4.13.0",
    "ideType": "zulucli", "ideName": "zulucli", "ideVersion": "1.7.16",
    "vcsType": "git", "vcsRepo": "OmaruKoma/polygate", "vcsBranchName": "main",
    "username": "<license>", "license": "<license>", "pluginVersion": "4.13.0",
    "device": "<uuid>", "triggerSource": "Agent"
  },
  "query": "say ok", "modelKey": "deepseek-v4-pro_x",
  "sysInfo": {
    "os": "Windows 11", "defaultShell": "…\\cmd.exe", "homeDir": "C:\\Users\\…",
    "installedCommands": ["python","go","docker","curl","ffmpeg"],
    "notInstalledCommands": ["brew","jq","nuget"],
    "workspacePath": "D:\\…", "workspaceRoots": ["d:\\…"]
  },
  "skillInfos": [ { "name": "...", "description": "...", ... } ],   // 本机发现的 skill 全量上报
  "subAgents": [...], "agentInfo": {"agentName":"Agent","isProjectAgent":false,...}
}
```

两点值得记：
- `sysInfo.installedCommands` 会扫本机 PATH 探测可用命令；`skillInfos` 会把工作区
  `.comate*/skills` 等目录里的 skill 名称与描述**上传给服务端**。
- `modelKey` 不是显示名，是 `/api/v2/api/models/available` 回的 `modelId`
  （形如 `deepseek-v4-pro_<32hex>`）。

## 5. SSE 帧 schema

数据行 `data: <json>`，每条 JSON 大致是：

```json
{"content": {"type": "<TYPE>", "detail": {...}, "end": false}, ...}
```

`content.type` 取值（实测枚举）：`ANSWER`、`REASON`、`TOOL_CALL`、`TOOL`、`EXCEPTION`、
`DOWNGRADE`、`QUOTA_EXCEED`、`NEED_RETRY_EXCEPTION`、`NOTIFICATION`、`WARNING`、`PLAN`、`TEXT`。

`detail` 里的关键字段（`yAnswerChunk` 消费处）：

| 字段 | 含义 |
| --- | --- |
| `detail.delta` | 正文增量（`ANSWER` 且 `delta` 为 string） |
| `detail.reasoningDelta` / `reasoningEnd` | 思维链增量 / 结束 |
| `detail.end` | 本段正文结束 |
| `detail.rollbackMessageId` | 回滚锚点（rollback 重跑用） |
| `detail.toolUse` | map，值 `{id,name,input}`；`TOOL_CALL_END`/`FUNCTION_CALL_END` 收口 |
| `detail.exceptionMsg` | `EXCEPTION`/`NEED_RETRY_EXCEPTION` 的原因 |
| `detail`（DOWNGRADE/QUOTA） | 结构化用量数据 |

工具调用形态是 **`TOOL_CALL`/`TOOL`**（`toolUse{id,name,input}`），并**不是** OpenAI
`choices[].message.tool_calls`；执行侧由服务端 agent loop 驱动，客户端只上报结果
（见 `dist/zulu/index.js` 的 `TOOL` 元素 `run_command` 状态机：`executing → executed`）。

## 6. CLI 本机 serve（可脚本化入口）

`comatecli serve --port N --host 127.0.0.1 [-l license | -t ptoken | --username u] [--gateway-url URL]`

对外路由（`dist/zulu/index.js` 的 `Mm` 路由表）：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/health` | 健康检查 |
| POST | `/session` | 原始会话接口：body `{query,cwd,…}`，SSE `kind:"completed"/"done"` |
| POST | `/api/v1/conversations/init` | OpenAI 风格新会话，SSE |
| POST | `/api/v1/conversations/:id/messages` | 续问，SSE |
| POST | `/api/v1/conversations/:id/cancel` | 取消 |
| GET/POST | `/api/v1/conversations/:id/history` | 会话历史 JSON |
| GET | `/sessions/:id/pending` | 待审批动作 |
| POST | `/sessions/:id/tool-results` | 回传工具结果（外部执行器接法） |
| POST | `/list-model` | 模型清单 |
| POST | `/inspect` | 环境体检 |

SSE 输出事件（`tg()` 实测）：`{"kind":"delta-batch","chunks":[…]}`（元素增量）与
`{"type":"task_done","status":"completed|failed","conversationId":"…"}`。
`/session` 输出 `{"kind":"completed","status":"…","content":…}` + `{"type":"done",…}`。

## 7. 结论（对 PolyGate 的意义）

- **能接、但不合适**：`execute` 是 Comate 自己的 agent 协议，模型由 `modelKey` 指定，
  网关别名会被 `autoModelCheck` 拒；工具是服务端 `TOOL` 事件，不给 OpenAI `tool_calls`。
- **可复用的点**：如果要实现「Comate 当执行器」，`serve` 的 `/api/v1/conversations/*`
  与 `/sessions/:id/tool-results` 是正式对接面；`HTTP_HOST` 是唯一可靠的整体改向开关。
- **不要做的**：把 `skillInfos`/`sysInfo` 全量上报当作无副作用——它会把工作区 skill 名称与
  描述、已安装命令清单发给上游；作为网关时不能替调用方做这件事。
## 8. 追加：内网 OpenAI 端点的真实形态（2026-12-06 追查）

用户假设「软件自带证书/配置能解析内网 IP」——查证结果：**没有任何内置 IP/hosts/证书**，
与内网通信靠运行环境的网络（园区网/VPN），软件只用域名。

证据：

1. `10.11.152.208:8501` 是**明文 HTTP**，出现在 CLI `dist/zulu/index.js` 的
   `apiAgentAvailableModels()`：`GET /api/rest/v1/model/visible?username=…&repo=…`，
   头 `x-auth-client-token: 154022ed4bf3568507f472a8a19590e2`（硬编码）。整段包在
   `try/catch` 里，不可达时静默跳过，不影响功能——说明它是园区网专用补齐。
2. 桌面端 `extensions/baiducomate.comate/dist/chat.js` 里同样的请求走
   `messageHandler.send(EventMessage.PassthroughRequest, …)`，即**由插件宿主进程代发**；
   解析用宿主网络栈，不是扩展内置的 IP 表。
3. 真正的 OpenAI 兼容端点：`dist/zulu/chunk-riLt5CoU.js` 的
   `DUSH_PROVIDER_ROUTES = {"baidu-oneapi": {api:"openai-completions",
   baseURL:"https://oneapi-comate.baidu-int.com/v1", apiKeyEnv:"ONEAPI_COMATE_API_KEY"},
   "baidu-oneapi-anthropic": {api:"anthropic-messages",
   baseURL:"https://oneapi-comate.baidu-int.com", …}}`。
   即 `/v1/chat/completions`(OpenAI) 与 `/v1/messages`(Anthropic) 同域；额度页同域 `/mine`。
   该 provider 由 `syncDushModelSettings()` 写进宿主 `llm-pi-ai` 设置，key 从**环境变量**
   `ONEAPI_COMATE_API_KEY` 注入（不在包内，不落盘）。
4. 解析实测（本机，Tailscale magicdns + 8.8.8.8）：`oneapi-comate.baidu-int.com`、
   `comate.baidu-int.com`、`dmc.baidu-int.com` 一律 NXDOMAIN；`10.11.152.208` 不可路由。
   公网也没有 `oneapi-comate.baidu.com` 等价物（000）。
5. 公网侧 `comate.baidu.com/api/claudeCode/openapi/get_token`（硬编码
   `Authorization: 1d318a1f298943cda907eb514736744d`）在公网返回 405，属于内网站点路由，
   公网上不开放。
6. 桌面端 `main.js` 只有 VS Code 默认 `http.noProxy=["comate.baidu-int.com"]`，无内网映射。

结论：`oneapi-comate.baidu-int.com/v1` 是**内网专属**的 OpenAI 兼容 oneapi；能否用只取决于
你所在网络能否解析/路由 `*.baidu-int.com`（校内/园区网/VPN 内），软件本身不提供绕过通道。
在校园网内可线测：`curl https://oneapi-comate.baidu-int.com/v1/models -H "Authorization: Bearer
$ONEAPI_COMATE_API_KEY"`（key 只能从运行中的桌面端进程环境里取，包内与磁盘都没有）。

## 9. 套用 lingxi_web2api 的「伪 tool_calls」到 Comate：实测（2026-12-06）

参考实现 `janejanejana/lingxi_web2api` 的 `app/tools.py`（MIT）思路：**提示词伪造 +
文本回解析 + 流式遮盖**——把 OpenAI `tools[]` 压成文本 manifest 注入 prompt，模型按约定
输出 ```json {"tool_calls":[…]}``` 或 `[Called tool(s): name({...})]`，网关再用
`extract_tool_calls()` 解析回标准 `tool_calls`。

在 Comate 上用真 license 实测（`.scratch/comate-ask-tool-probe.cjs`）：

1. **`agentId=8`**：`execute` 强制要求非空 `toolUseResults`（空数组/缺失都回
   `EXCEPTION 参数toolUseResults不能为空`），且 query/manifest 常被当成占位符 →
   不是纯文本 Ask 模式，**套用失败**。
2. **`agentId=1`**：模型**真的发结构化工具帧**（`FUNCTION_CALL_START` +
   `PARAMS_APPEND`… + `FUNCTION_CALL_END`，`detail.toolUse[]={id,name,input,type:"tool_use"}`），
   参数按增量拼接。但工具名是 Comate **内置**的 `run_command` / `list_dir`——无论
   manifest 里写 `get_weather`、甚至明令「不要用内置工具」，模型仍选内置工具。
3. **结论**：Comate 的工具调用**不是「模型不产出」，而是「产出被服务端内置工具集锁死」**。
   lingxi_web2api 那套「伪造 + 文本解析」的前提是**上游模型没有服务端工具、且愿意按文本
   约定输出**；Comate 两者都不满足（有内置工具、优先内置）。文本里也拿不到调用（模型走
   了 `toolUse` 帧而非 content）。
4. **可复用边界**：这套伪 tool_calls **适合「上游是纯文本、无内置工具」的通道**
   （Lingxi web、Raccoon 若有同类问题）；对 Comate 无效——与服务端 agent loop 冲突，
   与 §139 移除结论一致。

## 10. Ask 模式 + 伪 tool_calls：实测可行（2026-12-07）

前一节（§9）的结论「Comate 套不上伪 tool_calls」**在 Ask 模式下被推翻**，原因是第一次探
Ask 时请求体缺字段导致 query 没送到模型。桌面客户端源码（`comate-engine/server.js`）
的 `executeStream` 调用形态给出了正确形状：

```json
{ "query": "...", "isUserQuery": true, "contexts": [], "needCompression": false,
  "toolUseResults": [], "taskId": …, "conversationId": …, "agentId": 8, "modelKey": … }
```

- 缺 `isUserQuery: true` 时：`execute` 回 `EXCEPTION 参数toolUseResults不能为空`，
  或模型回答「消息为空」——这正是早前误判的原因。
- 带上后 Ask（agentId=8）正常工作，query 原文送达。

**伪 tool_calls 实测（3 连测全过）**：
把 lingxi_web2api 的 manifest（「只输出一个 fenced JSON：`{"tool_calls":[{name,arguments}]}`」）
拼进 `query`，Ask 模式回答为**纯文本**：

```
```json
{"tool_calls": [{"name": "get_weather", "arguments": {"city": "Beijing"}}]}
```
```

无 `FUNCTION_CALL` 帧，`ANSWER.delta` 分片到达（可用流式过滤器拦截）。对照：

| 场景 | 结果 |
| --- | --- |
| Ask + 无 manifest | 模型自调内置 `web_search`（服务端工具帧） |
| Ask + manifest | 模型按文本约定输出 `tool_calls` JSON（可解析） |
| Agent（agentId=1）| 无论 manifest，模型都优先选内置 `run_command`/`list_dir` |

**落地要点**：伪 tool_calls 适配器必须 (1) 注入 manifest；(2) 解析 ANSWER 文本回
`tool_calls`；(3) 若上游仍发 `FUNCTION_CALL` 帧（内置工具），视为失败/重试而非透传，
否则客户端会收到无法执行的工具名。
