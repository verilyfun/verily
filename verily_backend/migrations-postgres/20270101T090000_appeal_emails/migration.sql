-- Whether a creator wants an email when appeals wait for their answer, and when
-- the last one goes or went out. Everyone gets them until they turn them off.
ALTER TABLE "accounts"
	ADD COLUMN "emails_about_appeals" boolean NOT NULL DEFAULT true,
	ADD COLUMN "appeals_email_at" timestamptz;
