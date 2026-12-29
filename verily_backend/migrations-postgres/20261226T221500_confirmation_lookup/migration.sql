-- Finds an App's event without reading everything that the App ever confirmed. The
-- index isn't unique: old rows can share an event id, and the code tells them
-- apart. It also finds every row of an App, so the narrower one isn't needed.
--
-- The table is locked for readers first. Building the index first would let them
-- in and then wait for them, while they wait to write: a deadlock.
DROP INDEX "verily_app_confirmations_app_id_idx";
CREATE INDEX "verily_app_confirmations_app_id_idempotency_key_idx" ON "verily_app_confirmations" ("app_id", "idempotency_key");
