-- The last block height at which a funding transaction could land, so a draft can
-- be funded from another wallet only once the first can no longer lock money. A
-- pool without one stays with the wallet it was first asked for.
ALTER TABLE "reward_pools" ADD COLUMN "funding_last_valid_height" INTEGER;
