# firefly 适配层说明

上游是「会话式」网页对话接口：登录 → 模型列表 → 建会话 → SSE 对话。
所有路径都相对 `LUMEN_UPSTREAM_BASE`，登录路径相对 `LUMEN_PASSPORT_BASE`。

## 登录

```
POST {passport}/fanyalogin
Content-Type: application/x-www-form-urlencoded
```

- `uname` / `password` 用 AES-128-CBC + PKCS#7 加密后 base64；key/IV 是网页端公开常量。
- 成功：`{"status": true}` + `Set-Cookie`。
- 验证：`GET {upstream}/api/auth/me` 返回 `{"data": {...}}`。
- Cookie 落盘 `LUMEN_COOKIE_FILE`（0600），按 `Domain` 过滤发送；401 时自动重登一次。

## 模型

```
GET {upstream}/api/model/list
```

`{"data": [{"id": ..., "name": ...}]}`。对外 id 是 `name` 的 slug；
请求也接受原始 name / 上游 id。上游对非法 model 不报错（静默回退），
因此网关在入口处严格校验。

## 会话 / 对话

```
POST   {upstream}/api/sessions            {"title": "...", "mode": "chat"|"task"}
POST   {upstream}/api/chat/stream         SSE
DELETE {upstream}/api/sessions/chat/{id}
```

请求体：

```json
{
  "sessionId": "...",
  "content": "拍平后的历史 + 当前任务",
  "mode": "chat",
  "thinking": false,
  "model": "<上游 model id>",
  "files": [],
  "skillIds": [],
  "knowledgeBaseIds": [],
  "knowledgeBaseNames": []
}
```

每个用户请求新建/删除会话，客户端每轮自带完整 `messages`，因此不依赖
上游会话历史，也不会在账号里留下会话。

SSE `data:` 事件：

| type | 网关处理 |
|---|---|
| `delta` | 正文（`content`） |
| `reasoning*` | 思考（`reasoning_content`） |
| `done` | 收尾；必要时补发完整 content |
| `error` / `failed` | 502 / 错误帧 |
| `title/search_*/tool_*` | 忽略 |

## OpenAI 映射

| OpenAI | 上游 |
|---|---|
| `model` | slug / 显示名 / 上游 id → 上游 id |
| `messages` | 由参考实现的 prompt 层拍平并裁剪 |
| `stream` | SSE 直通 / 聚合 |
| `tools` | 标签协议 → 标准 `tool_calls` |
| `thinking` / `reasoning_effort` | `thinking` |
| `mode` / `skill_ids` | `mode` / `skillIds` |
