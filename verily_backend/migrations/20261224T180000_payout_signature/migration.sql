-- The release that was last about to be sent. It is stored before it is sent, so
-- the next try can find out whether it paid.
ALTER TABLE "reward_payouts" ADD COLUMN "sent_signature" TEXT CHECK (length("sent_signature") <= 128);
ALTER TABLE "reward_payouts" ADD COLUMN "sent_last_valid_height" INTEGER;
