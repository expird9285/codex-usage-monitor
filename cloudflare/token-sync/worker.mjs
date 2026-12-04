const MAX_BODY_BYTES = 1024;
const DEVICE_ID = /^[A-Za-z0-9_-]{1,64}$/u;
const TOKEN = /^[A-Za-z0-9_-]{32,128}$/u;
const ENCODER = new TextEncoder();

// Snapshots can be resent or arrive late without adding the same usage again.
const UPSERT = `
    INSERT INTO device_token_totals (device_id, claude, codex, antigravity)
    VALUES (?1, ?2, ?3, ?4)
    ON CONFLICT (device_id) DO UPDATE SET
        claude = MAX(device_token_totals.claude, excluded.claude),
        codex = MAX(device_token_totals.codex, excluded.codex),
        antigravity = MAX(device_token_totals.antigravity, excluded.antigravity)
    WHERE excluded.claude > device_token_totals.claude
        OR excluded.codex > device_token_totals.codex
        OR excluded.antigravity > device_token_totals.antigravity
`;

// Strings preserve SQLite integer precision across the JavaScript boundary.
const TOTALS = `
    SELECT CAST(SUM(claude) AS TEXT) AS claude,
           CAST(SUM(codex) AS TEXT) AS codex,
           CAST(SUM(antigravity) AS TEXT) AS antigravity
    FROM device_token_totals
`;

const UPSERT_NAME = `
    INSERT INTO token_sync_device_names (device_id, device_name) VALUES (?1, ?2)
    ON CONFLICT (device_id) DO UPDATE SET device_name = excluded.device_name
    WHERE token_sync_device_names.device_name <> excluded.device_name
`;

const DEVICES = `
    SELECT totals.device_id, names.device_name
    FROM device_token_totals AS totals
    LEFT JOIN token_sync_device_names AS names USING (device_id)
    ORDER BY COALESCE(names.device_name, totals.device_id) COLLATE NOCASE, totals.device_id
`;

function json(body, status = 200) {
    return Response.json(body, { status, headers: { "Cache-Control": "no-store" } });
}

async function authorized(request, token) {
    const header = request.headers.get("Authorization");
    if (!header?.startsWith("Bearer ")) return false;
    const supplied = header.slice(7);
    if (!TOKEN.test(supplied)) return false;
    const [actual, expected] = await Promise.all([supplied, token].map((value) =>
        crypto.subtle.digest("SHA-256", ENCODER.encode(value)),
    ));
    return crypto.subtle.timingSafeEqual(actual, expected);
}

async function readSnapshot(request) {
    if (!request.body) return null;
    const reader = request.body.getReader();
    const bytes = new Uint8Array(MAX_BODY_BYTES);
    let length = 0;
    while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (length + value.byteLength > bytes.length) {
            await reader.cancel();
            return null;
        }
        bytes.set(value, length);
        length += value.byteLength;
    }
    return JSON.parse(new TextDecoder().decode(bytes.subarray(0, length)));
}

function validSnapshot(value) {
    return value !== null && typeof value === "object"
        && typeof value.device_id === "string" && DEVICE_ID.test(value.device_id)
        && (value.device_name === undefined || (typeof value.device_name === "string"
            && /^\P{C}{1,64}$/u.test(value.device_name) && value.device_name.trim().length > 0))
        && [value.claude, value.codex, value.antigravity].every(
            (count) => Number.isSafeInteger(count) && count >= 0,
        );
}

export default {
    async fetch(request, env) {
        if (new URL(request.url).pathname !== "/v1/token-totals") {
            return json({ error: "not_found" }, 404);
        }
        if (request.method !== "PUT") {
            return json({ error: "method_not_allowed" }, 405);
        }
        if (!env.DB || typeof env.SYNC_TOKEN !== "string" || !TOKEN.test(env.SYNC_TOKEN)) {
            return json({ error: "sync_unavailable" }, 503);
        }
        if (!await authorized(request, env.SYNC_TOKEN)) {
            return json({ error: "unauthorized" }, 401);
        }
        const snapshot = await readSnapshot(request).catch(() => null);
        if (!validSnapshot(snapshot)) {
            return json({ error: "invalid_snapshot" }, 400);
        }
        const { device_id, device_name, claude, codex, antigravity } = snapshot;
        try {
            const upsert = env.DB.prepare(UPSERT).bind(device_id, claude, codex, antigravity);
            const totals = env.DB.prepare(TOTALS);
            // Keep old clients' small response and leave any registered name intact.
            if (device_name === undefined) {
                const [, result] = await env.DB.batch([upsert, totals]);
                return json(result.results[0]);
            }
            const [, , result, devices] = await env.DB.batch([
                upsert,
                env.DB.prepare(UPSERT_NAME).bind(device_id, device_name.trim()),
                totals,
                env.DB.prepare(DEVICES),
            ]);
            return json({ ...result.results[0], devices: devices.results });
        } catch {
            return json({ error: "sync_unavailable" }, 503);
        }
    },
};
