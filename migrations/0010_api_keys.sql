-- Gateway API keys managed from the admin panel.
--
-- Only the SHA-256 hash is stored; the plaintext is returned once at creation.
-- `prefix` is the masked preview shown in the panel. Keys configured in
-- `[auth] api_keys` / `POLYGATE_API_KEY` stay in config and are not rows here.
CREATE TABLE api_keys (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    key_hash     TEXT NOT NULL UNIQUE,
    prefix       TEXT NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at   TEXT NOT NULL,
    last_used_at TEXT
);

-- Which key produced a request. NULL means a config/env key or a row written
-- before this migration; the panel reports those together as "配置文件".
ALTER TABLE request_logs ADD COLUMN api_key_id TEXT;
CREATE INDEX idx_request_logs_api_key ON request_logs(api_key_id, created_at);

INSERT INTO schema_version(version, applied_at)
VALUES (10, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));