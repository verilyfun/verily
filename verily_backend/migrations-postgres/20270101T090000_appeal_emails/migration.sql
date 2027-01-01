-- Whether a creator wants an email when appeals wait for their answer, and when
-- they last got one. Everyone gets them until they turn them off.
ALTER TABLE "accounts"
	ADD COLUMN "emails_about_appeals" boolean NOT NULL DEFAULT true,
	ADD COLUMN "appeals_emailed_at" timestamptz;
