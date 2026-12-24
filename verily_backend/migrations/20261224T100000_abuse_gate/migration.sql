-- Nothing ever wrote to the first version of this table. The gate keeps one
-- answer for each proof and phase, and names nobody.
DROP TABLE "abuse_risk_assessments";
CREATE TABLE "abuse_risk_assessments" (
	"id" BLOB NOT NULL CHECK (length("id") = 16),
	"action_id" BLOB NOT NULL CHECK (length("action_id") = 16),
	"assessment_key" TEXT NOT NULL CHECK (length("assessment_key") >= 64 AND length("assessment_key") <= 64),
	"phase" TEXT NOT NULL CHECK ("phase" IN ('evidence_submission', 'value_authorization')),
	"policy_version" TEXT NOT NULL CHECK (length("policy_version") >= 1 AND length("policy_version") <= 64),
	"disposition" TEXT NOT NULL CHECK ("disposition" IN ('allow', 'manual_review', 'reject')),
	"score" INTEGER NOT NULL CHECK ("score" >= 0 AND "score" <= 100),
	"signals" TEXT NOT NULL CHECK (length("signals") <= 512),
	"created_at" TEXT NOT NULL,
	CONSTRAINT "abuse_risk_assessments_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "abuse_risk_assessments_action_id_fkey" FOREIGN KEY ("action_id") REFERENCES "actions" ("id") ON DELETE RESTRICT
) STRICT;
CREATE INDEX "abuse_risk_assessments_action_id_created_at_idx" ON "abuse_risk_assessments" ("action_id", "created_at");
CREATE UNIQUE INDEX "abuse_risk_assessments_assessment_key_key" ON "abuse_risk_assessments" ("assessment_key");

CREATE TRIGGER "abuse_assessment_no_update" BEFORE UPDATE ON "abuse_risk_assessments"
BEGIN
	SELECT RAISE(ABORT, 'abuse assessments are append-only');
END;
CREATE TRIGGER "abuse_assessment_no_delete" BEFORE DELETE ON "abuse_risk_assessments"
BEGIN
	SELECT RAISE(ABORT, 'abuse assessments are append-only');
END;

-- A replay is found by its digest, and the rest of the gate reads one day.
CREATE INDEX "evidence_sha256_digest_idx" ON "evidence" ("sha256_digest");
CREATE INDEX "evidence_submitted_at_idx" ON "evidence" ("submitted_at");
