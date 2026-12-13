-- Version zero keeps the previously issued secret until its first rotation.
ALTER TABLE "verily_apps" RENAME COLUMN "webhook_secret" TO "legacy_webhook_secret";
ALTER TABLE "verily_apps" ALTER COLUMN "legacy_webhook_secret" DROP NOT NULL;
ALTER TABLE "verily_apps" ADD COLUMN "webhook_secret_version" bigint NOT NULL DEFAULT 0 CHECK ("webhook_secret_version" >= 0);
ALTER TABLE "verily_apps" ADD COLUMN "webhook_secret_rotated_at" timestamptz;
ALTER TABLE "verily_apps" ADD COLUMN "webhook_key_id" text CHECK (length("webhook_key_id") = 64);
