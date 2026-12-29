-- The latest deadline of the transactions a wallet was given to open the escrow,
-- by the chain's clock. The program opens nothing from then on, so a draft can be
-- funded from another wallet. This replaces a block height, which a wallet that
-- puts in a new blockhash can outlive.
--
-- A height says nothing about a deadline, so it isn't carried over. A pool without
-- one stays with the wallet it was first asked for.
ALTER TABLE "reward_pools" ADD COLUMN "funding_open_before" INTEGER;
ALTER TABLE "reward_pools" DROP COLUMN "funding_last_valid_height";
