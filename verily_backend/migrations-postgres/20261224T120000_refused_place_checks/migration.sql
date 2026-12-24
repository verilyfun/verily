-- A place check that didn't count leaves its attempt open. Its window keeps
-- the position, for the travel check, and the verifier's reason.
ALTER TABLE "capture_windows" ADD COLUMN "place_observation" varchar(1024);
ALTER TABLE "capture_windows" ADD COLUMN "place_reason" varchar(64);
