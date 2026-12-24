-- A place check that didn't count leaves its attempt open. Its window keeps
-- the position, for the travel check, and the verifier's reason.
ALTER TABLE "capture_windows" ADD COLUMN "place_observation" TEXT CHECK (length("place_observation") <= 1024);
ALTER TABLE "capture_windows" ADD COLUMN "place_reason" TEXT CHECK (length("place_reason") <= 64);
