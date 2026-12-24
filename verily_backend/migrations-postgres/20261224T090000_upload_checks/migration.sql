-- Uploads are bounded per proof, and one check reads the stored bytes at a
-- time.
ALTER TABLE "evidence_upload_reservations" ADD COLUMN "url_count" bigint NOT NULL DEFAULT 1;
ALTER TABLE "evidence_upload_reservations" ADD COLUMN "check_count" bigint NOT NULL DEFAULT 0;
ALTER TABLE "evidence_upload_reservations" ADD COLUMN "check_started_at" timestamptz;
