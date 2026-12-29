-- Why a call to an App got no answer, or why Verily made none. Rows from before
-- this keep no reason.
ALTER TABLE "verily_app_webhook_deliveries"
	ADD COLUMN "failure" text,
	ADD CONSTRAINT "verily_app_webhook_deliveries_failure_values" CHECK ("failure" IN ('timeout', 'connection_failed', 'tls_failure', 'host_not_public', 'invalid_url', 'no_secret', 'unavailable', 'withheld', 'other'));
