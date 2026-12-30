-- What Verily's last call about a pull check was answered, so that the App's page
-- can list it. Checks from before this keep nothing.
ALTER TABLE "verily_app_pull_checks"
	ADD COLUMN "calls" bigint NOT NULL DEFAULT 0,
	ADD COLUMN "last_status_code" bigint,
	ADD COLUMN "failure" text,
	ADD COLUMN "answer" text,
	ADD CONSTRAINT "verily_app_pull_checks_failure_values" CHECK ("failure" IN ('timeout', 'connection_failed', 'tls_failure', 'host_not_public', 'invalid_url', 'no_secret', 'unavailable', 'withheld', 'other', 'too_large', 'invalid_answer')),
	ADD CONSTRAINT "verily_app_pull_checks_answer_values" CHECK ("answer" IN ('accepted', 'rejected', 'pending'));
CREATE INDEX "verily_app_pull_checks_app_id_created_at_idx" ON "verily_app_pull_checks" ("app_id", "created_at");
