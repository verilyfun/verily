-- Lists an App's newest webhook calls without reading all of them. It also finds
-- every row of an App, so the narrower one isn't needed. The table is locked for
-- readers first, as for the confirmations.
DROP INDEX "verily_app_webhook_deliveries_app_id_idx";
CREATE INDEX "verily_app_webhook_deliveries_app_id_created_at_idx" ON "verily_app_webhook_deliveries" ("app_id", "created_at");
