-- The server looks for each open reward's escrow on chain in turn. This is when
-- the reward last had its turn, whether or not the chain answered, so the one
-- that has waited longest is next.
ALTER TABLE "reward_pools" ADD COLUMN "chain_looked_at" timestamptz;
