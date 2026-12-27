# 上游协议笔记（脱敏）

网关依赖的上游行为都收敛在这里：只写接口形态，不写域名、账号或品牌。
所有路径都相对于 `LUMEN_UPSTREAM_BASE`，登录路径相对于 `LUMEN_PASSPORT_BASE`。

## 登录

```
POST {passport}/fanyalogin
Content-Type: application/x-www-form-urlencoded
```

- `uname` / `password` 用 AES-128-CBC + PKCS#7 加密后再 base64。
  key 与 IV 都是网页端公开的同一个 16 字节常量（见 `src/auth.rs`）。
- 成功响应：`{"status": true, ...}`，同时通过 `Set-Cookie` 下发登录态。
- `refer` 字段是「上游根地址」经过一次 URL 编码后的值；表单编码时会再编码一次
  （与网页端行为一致）。
- 验证登录态：`GET {upstream}/api/auth/me` 返回 `{"data": {...}}` 即有效。

网关会把 Cookie 缓存到本地文件（0600），并按 `Domain` 属性过滤后再发送；
缓存失效（401）时自动重新登录一次并重试原请求。

## 模型

```
GET {upstream}/api/model/list
```

响应：`{"data": [{"id": "...", "name": "..."}]}`。`name` 是展示名，
`id` 是请求时要回传的值。网关把 `name` slug 化成对外模型 id。

注意：上游对不存在的 `model` 通常**不报错**，可能静默回退；响应里也不回显
模型名。因此「是否真的切了模型」只能靠请求侧契约，网关在入口处严格校验。

## 会话

```
POST {upstream}/api/sessions          body: {"title": "...", "mode": "chat"|"task"}
GET  {upstream}/api/chat/history/titles?page=&pageSize=
GET  {upstream}/api/sessions/{id}/messages
DELETE {upstream}/api/sessions/chat/{session_id}   # 聊天会话
```

- 同一 `sessionId` 内上下文由上游持久保存；新会话互相隔离。
- 删除聊天会话必须用 `/api/sessions/chat/{session_id}`；
  用消息 id 或 `/api/sessions/{session_id}` 会失败。
- 任务模式（`mode=task`）的会话在 `/api/sessions` 下，删除方式不同。

网关只需要创建会话；删除/清理留给运营方在上游网页端操作。

## 对话（SSE）

```
POST {upstream}/api/chat/stream
Content-Type: application/json
Accept: text/event-stream
```

请求体：

```json
{
  "sessionId": "...",
  "content": "用户问题或拍平后的历史",
  "mode": "chat",
  "thinking": false,
  "model": "<model id>",
  "files": [],
  "skillIds": [],
  "knowledgeBaseIds": [],
  "knowledgeBaseNames": []
}
```

响应是 `text/event-stream`，每个事件一行 `data: <json>`：

| `type` | 含义 | 网关处理 |
|---|---|---|
| `title` | 自动生成会话标题 | 忽略 |
| `search_status` / `search_keywords` | 检索状态 | 忽略 |
| `turn_start` / `turn_end` | 轮次边界 | 忽略 |
| `delta` | 正文增量（`content`） | 转成 OpenAI `delta.content` |
| `reasoning*` | 思考增量（若出现） | 转成 `delta.reasoning_content` |
| `tool_calls` / `tool_progress` | 技能/工具链事件 | 忽略（不暴露给 OpenAI 客户端） |
| `done` | 结束，含完整 `content` / `reasoning` | 结束流，必要时补发正文 |
| `error` / `failed` | 上游错误（含意图路由失败） | 转成 `upstream_error` |

- 上游不返回 usage，`done` 里也没有 token 数。
- 输出是突发式的：`delta` 间隔可能 0ms，也可能 1–2 秒。
- 部分问题会被意图路由转到别的应用并直接报错，新会话也会复现；
  这不是上下文问题，网关按上游错误透出。
- 思考档位（`thinking=true`）对短问答也会多花约 5 秒。

## OpenAI 映射

| OpenAI | 上游 |
|---|---|
| `model` | 解析成上游 model id |
| `messages` | 首轮拍平成 `content`；复用会话时只取最后一条 user |
| `stream` | 有 SSE / 无则聚合后一次返回 |
| `reasoning_effort` / `thinking` | `thinking` |
| `mode` / `skill_ids` | `mode` / `skillIds` |
| `session_id` / `X-Lumen-Session` | `sessionId` |

拍平格式：system 指令在前，之后是 `### user` / `### assistant` / `### tool`
分段的历史，最后一段是当前 user 消息。这样无状态客户端也能正确带上下文。
