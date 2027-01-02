-- When somebody was last reminded to link a wallet for a reward that waits for
-- one.
ALTER TABLE "accounts" ADD COLUMN "wallet_reminded_at" timestamptz;
