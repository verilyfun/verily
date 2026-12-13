-- Version zero keeps the previously issued secret until its first rotation.
-- SQLite cannot drop NOT NULL in place. Keep the parent table and its FKs.
ALTER TABLE "verily_apps" ADD COLUMN "legacy_webhook_secret" TEXT CHECK (length("legacy_webhook_secret") BETWEEN 1 AND 128);
UPDATE "verily_apps" SET "legacy_webhook_secret" = "webhook_secret";
ALTER TABLE "verily_apps" DROP COLUMN "webhook_secret";
ALTER TABLE "verily_apps" ADD COLUMN "webhook_secret_version" INTEGER NOT NULL DEFAULT 0 CHECK ("webhook_secret_version" >= 0);
ALTER TABLE "verily_apps" ADD COLUMN "webhook_secret_rotated_at" TEXT;
ALTER TABLE "verily_apps" ADD COLUMN "webhook_key_id" TEXT CHECK (length("webhook_key_id") = 64);
