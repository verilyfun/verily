-- What answered each check, and what it cost.
ALTER TABLE "evidence_verification_votes" ADD COLUMN "resolved_model_id" TEXT;
ALTER TABLE "evidence_verification_votes" ADD COLUMN "provider_name" TEXT;
ALTER TABLE "evidence_verification_votes" ADD COLUMN "response_id" TEXT;
ALTER TABLE "evidence_verification_votes" ADD COLUMN "spoken_challenge" TEXT;
ALTER TABLE "evidence_verification_votes" ADD COLUMN "input_tokens" BIGINT;
ALTER TABLE "evidence_verification_votes" ADD COLUMN "output_tokens" BIGINT;
ALTER TABLE "evidence_verification_votes" ADD COLUMN "cost_credits" DOUBLE PRECISION;
