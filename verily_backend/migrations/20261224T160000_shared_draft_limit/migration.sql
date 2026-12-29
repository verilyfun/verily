-- Counts the drafts that all accounts asked for since midnight.
CREATE INDEX "ai_usage_requests_created_at_idx" ON "ai_usage_requests" ("created_at");
