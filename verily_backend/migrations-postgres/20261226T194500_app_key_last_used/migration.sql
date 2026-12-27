-- When the last request that this key authenticated came in, to about a minute. A
-- key from before this has none until its next use.
ALTER TABLE "verily_app_keys" ADD COLUMN "last_used_at" timestamptz;
