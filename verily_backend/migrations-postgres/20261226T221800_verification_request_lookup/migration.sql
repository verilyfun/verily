-- Finds one person's answers to an App's verification requests without reading all
-- that the App ever asked.
CREATE INDEX "verification_requests_app_id_participant_id_accepted_at_idx" ON "verification_requests" ("app_id", "participant_id", "accepted_at");
