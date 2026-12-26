-- Finds an App's newest confirmations, accepted or refused, without reading all of
-- them.
CREATE INDEX "verily_app_confirmations_app_id_created_at_idx" ON "verily_app_confirmations" ("app_id", "created_at");
CREATE INDEX "verily_app_confirmation_receipts_app_id_created_at_idx" ON "verily_app_confirmation_receipts" ("app_id", "created_at");
