CREATE TABLE IF NOT EXISTS device_token_totals (
    device_id TEXT PRIMARY KEY NOT NULL,
    claude INTEGER NOT NULL CHECK (claude BETWEEN 0 AND 9007199254740991),
    codex INTEGER NOT NULL CHECK (codex BETWEEN 0 AND 9007199254740991),
    antigravity INTEGER NOT NULL CHECK (antigravity BETWEEN 0 AND 9007199254740991)
) STRICT;

CREATE TABLE IF NOT EXISTS token_sync_device_names (
    device_id TEXT PRIMARY KEY NOT NULL REFERENCES device_token_totals(device_id) ON DELETE CASCADE,
    device_name TEXT NOT NULL CHECK (length(device_name) BETWEEN 1 AND 64)
) STRICT;

CREATE TABLE IF NOT EXISTS token_sync_breakdowns (
    device_id TEXT NOT NULL REFERENCES device_token_totals(device_id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('claude', 'codex', 'antigravity')),
    input INTEGER NOT NULL CHECK (input >= 0),
    output INTEGER NOT NULL CHECK (output >= 0),
    cache_read INTEGER NOT NULL CHECK (cache_read >= 0),
    cache_write INTEGER NOT NULL CHECK (cache_write >= 0),
    CHECK (input + output + cache_read + cache_write <= 9007199254740991),
    PRIMARY KEY (device_id, provider)
) STRICT;

CREATE TABLE IF NOT EXISTS token_sync_costs (
    device_id TEXT NOT NULL REFERENCES device_token_totals(device_id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('claude', 'codex', 'antigravity')),
    covered_tokens INTEGER NOT NULL CHECK (covered_tokens BETWEEN 0 AND 9007199254740991),
    microusd INTEGER NOT NULL CHECK (microusd BETWEEN 0 AND 9007199254740991),
    PRIMARY KEY (device_id, provider)
) STRICT;
