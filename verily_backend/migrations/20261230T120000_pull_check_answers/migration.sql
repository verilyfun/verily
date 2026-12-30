-- What Verily's last call about a pull check was answered, so that the App's page
-- can list it. Checks from before this keep nothing.
ALTER TABLE "verily_app_pull_checks" ADD COLUMN "calls" INTEGER NOT NULL DEFAULT 0;
ALTER TABLE "verily_app_pull_checks" ADD COLUMN "last_status_code" INTEGER;
ALTER TABLE "verily_app_pull_checks" ADD COLUMN "failure" TEXT CHECK ("failure" IN ('timeout', 'connection_failed', 'tls_failure', 'host_not_public', 'invalid_url', 'no_secret', 'unavailable', 'withheld', 'other', 'too_large', 'invalid_answer'));
ALTER TABLE "verily_app_pull_checks" ADD COLUMN "answer" TEXT CHECK ("answer" IN ('accepted', 'rejected', 'pending'));
CREATE INDEX "verily_app_pull_checks_app_id_created_at_idx" ON "verily_app_pull_checks" ("app_id", "created_at");
