-- Finds an App's event, its user and one person's answers to it, and lists its
-- newest calls, without reading everything the App ever did. No index is unique:
-- old rows can share an event id or a user id, and the code tells them apart.
CREATE INDEX "verily_app_confirmations_app_id_idempotency_key_idx" ON "verily_app_confirmations" ("app_id", "idempotency_key");
CREATE INDEX "verily_app_links_app_id_external_user_id_idx" ON "verily_app_links" ("app_id", "external_user_id");
CREATE INDEX "verily_app_webhook_deliveries_app_id_created_at_idx" ON "verily_app_webhook_deliveries" ("app_id", "created_at");
CREATE INDEX "verification_requests_app_id_participant_id_accepted_at_idx" ON "verification_requests" ("app_id", "participant_id", "accepted_at");

-- The indexes above also find every row of an App, for example to delete them
-- with it. These come last, because dropping an index stops readers too.
DROP INDEX "verily_app_confirmations_app_id_idx";
DROP INDEX "verily_app_links_app_id_idx";
DROP INDEX "verily_app_webhook_deliveries_app_id_idx";
