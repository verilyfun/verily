-- Why a payout has not been sent yet, and when it is tried again. A payout
-- without a due time is due now.
ALTER TABLE "reward_payouts" ADD COLUMN "release_tries" INTEGER NOT NULL DEFAULT 0;
ALTER TABLE "reward_payouts" ADD COLUMN "release_due_at" TEXT;
ALTER TABLE "reward_payouts" ADD COLUMN "last_error_code" TEXT CHECK (length("last_error_code") <= 64);
CREATE INDEX "reward_payouts_status_release_due_at_idx" ON "reward_payouts" ("status", "release_due_at");
