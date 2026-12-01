/**
 * Durable webhook trigger queue in DeviceRoom (mirrors `device-nudges.ts`).
 *
 * Inbound webhook triggers are persisted in SQLite until the Agent's host
 * engine durably admits them into the coordinator chat and replies with
 * `webhookAck`. A sleeping Cloud device or offline laptop receives queued
 * triggers as soon as its host WebSocket reconnects.
 */

export const WEBHOOK_PAGE = 16;
export const WEBHOOK_CAP = 256;
/** Discard undelivered triggers older than 7 days so a long-dead device
 * doesn't replay ancient events if it ever returns. */
export const WEBHOOK_TTL_MS = 7 * 24 * 60 * 60 * 1000;

export interface PendingWebhook {
  delivery_id: string;
  payload: string;
  queued_at: number;
}

export function ensureWebhooks(sql: SqlStorage): void {
  sql.exec(
    "CREATE TABLE IF NOT EXISTS pending_webhooks (delivery_id TEXT PRIMARY KEY, payload TEXT NOT NULL, queued_at INTEGER NOT NULL)"
  );
}

export function pruneExpiredWebhooks(sql: SqlStorage, now = Date.now()): void {
  sql.exec("DELETE FROM pending_webhooks WHERE queued_at < ?", now - WEBHOOK_TTL_MS);
}

export function enqueueWebhook(
  sql: SqlStorage,
  deliveryId: string,
  payload: string,
  now = Date.now()
): boolean {
  pruneExpiredWebhooks(sql, now);
  const exists = [...sql.exec("SELECT 1 FROM pending_webhooks WHERE delivery_id = ?", deliveryId)].length > 0;
  if (!exists) {
    const count = [...sql.exec("SELECT count(*) AS n FROM pending_webhooks")][0]?.n as number;
    if (count >= WEBHOOK_CAP) return false;
  }
  sql.exec(
    "INSERT INTO pending_webhooks (delivery_id, payload, queued_at) VALUES (?, ?, ?) ON CONFLICT(delivery_id) DO UPDATE SET payload = excluded.payload, queued_at = excluded.queued_at",
    deliveryId,
    payload,
    now
  );
  return true;
}

export function pendingWebhooks(sql: SqlStorage, now = Date.now()): PendingWebhook[] {
  pruneExpiredWebhooks(sql, now);
  return [
    ...sql.exec(
      "SELECT delivery_id, payload, queued_at FROM pending_webhooks ORDER BY queued_at, delivery_id LIMIT ?",
      WEBHOOK_PAGE * 2
    )
  ] as unknown as PendingWebhook[];
}

export function acknowledgeWebhook(sql: SqlStorage, deliveryId: string): void {
  sql.exec("DELETE FROM pending_webhooks WHERE delivery_id = ?", deliveryId);
}
