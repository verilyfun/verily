-- A place check that didn't count leaves its attempt open, and its window keeps
-- the verifier's reason. Every check's window keeps the position for the travel
-- check, which reads one person's windows by time.
ALTER TABLE "capture_windows" ADD COLUMN "place_observation" TEXT CHECK (length("place_observation") <= 1024);
ALTER TABLE "capture_windows" ADD COLUMN "place_reason" TEXT CHECK (length("place_reason") <= 64);
CREATE INDEX "capture_windows_participant_id_consumed_at_idx" ON "capture_windows" ("participant_id", "consumed_at");
