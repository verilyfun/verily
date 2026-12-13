-- Confirmation deliveries are counted per App in a fixed one-minute window,
-- shared by every key it holds. Both columns are written together, and only
-- while they still hold the values they were read with.
ALTER TABLE "verily_apps" ADD COLUMN "rate_window_started_at" timestamptz;
ALTER TABLE "verily_apps" ADD COLUMN "rate_window_count" bigint NOT NULL DEFAULT 0;
