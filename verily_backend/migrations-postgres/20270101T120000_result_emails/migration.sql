-- Whether somebody wants an email when a result comes later, when the next one
-- is due, and when the last one went out. Everyone gets them until they turn
-- them off.
ALTER TABLE "accounts"
	ADD COLUMN "emails_about_results" boolean NOT NULL DEFAULT true,
	ADD COLUMN "results_email_at" timestamptz,
	ADD COLUMN "results_emailed_at" timestamptz;
CREATE INDEX "accounts_results_email_at_idx" ON "accounts" ("results_email_at");
