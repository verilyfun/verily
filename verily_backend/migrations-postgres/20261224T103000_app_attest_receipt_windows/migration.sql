-- Apple's own receipt window, read from a receipt that verified. The expiry
-- dates stored before this were guesses and those receipts were never checked,
-- so clear the dates: an empty refresh time asks Apple again straight away.
ALTER TABLE "app_attest_keys" ADD COLUMN "receipt_not_before" timestamptz;
ALTER TABLE "app_attest_keys" ADD COLUMN "receipt_refresh_after" timestamptz;
UPDATE "app_attest_keys" SET "receipt_expires_at" = NULL, "risk_metric" = NULL;
