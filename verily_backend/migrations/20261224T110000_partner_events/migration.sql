-- Each event names the fact it reports, so one fact is queued once. Delivery
-- times now belong to the job that calls the App.
ALTER TABLE "verily_app_webhook_deliveries" ADD COLUMN "dedupe_key" TEXT CHECK (length("dedupe_key") <= 160);
CREATE UNIQUE INDEX "verily_app_webhook_deliveries_app_id_dedupe_key_key" ON "verily_app_webhook_deliveries" ("app_id", "dedupe_key");
ALTER TABLE "verily_app_webhook_deliveries" DROP COLUMN "next_attempt_at";
-- Rows queued before this carry a body no App was told to expect.
UPDATE "verily_app_webhook_deliveries" SET "status" = 'failed' WHERE "status" = 'pending';

-- Payouts released before this are not news.
ALTER TABLE "reward_payouts" ADD COLUMN "reported_at" TEXT;
UPDATE "reward_payouts" SET "reported_at" = "updated_at" WHERE "status" = 'released';
CREATE INDEX "reward_payouts_status_reported_at_idx" ON "reward_payouts" ("status", "reported_at");
