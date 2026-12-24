-- Nothing ever wrote to the first version of this table. The gate keeps one
-- answer for each proof and phase, and names nobody.
DROP TABLE "abuse_risk_assessments";
CREATE TABLE "abuse_risk_assessments" (
	"id" uuid NOT NULL,
	"action_id" uuid NOT NULL,
	"assessment_key" text NOT NULL,
	"phase" text NOT NULL,
	"policy_version" text NOT NULL,
	"disposition" text NOT NULL,
	"score" bigint NOT NULL,
	"signals" text NOT NULL,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "abuse_risk_assessments_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "abuse_risk_assessments_action_id_fkey" FOREIGN KEY ("action_id") REFERENCES "actions" ("id") ON DELETE RESTRICT,
	CONSTRAINT "abuse_risk_assessments_assessment_key_length" CHECK (char_length("assessment_key") >= 64 AND char_length("assessment_key") <= 64),
	CONSTRAINT "abuse_risk_assessments_phase_values" CHECK ("phase" IN ('evidence_submission', 'value_authorization')),
	CONSTRAINT "abuse_risk_assessments_policy_version_length" CHECK (char_length("policy_version") >= 1 AND char_length("policy_version") <= 64),
	CONSTRAINT "abuse_risk_assessments_disposition_values" CHECK ("disposition" IN ('allow', 'manual_review', 'reject')),
	CONSTRAINT "abuse_risk_assessments_score_range" CHECK ("score" >= 0 AND "score" <= 100),
	CONSTRAINT "abuse_risk_assessments_signals_length" CHECK (char_length("signals") <= 512)
);
CREATE INDEX "abuse_risk_assessments_action_id_created_at_idx" ON "abuse_risk_assessments" ("action_id", "created_at");
CREATE UNIQUE INDEX "abuse_risk_assessments_assessment_key_key" ON "abuse_risk_assessments" ("assessment_key");

CREATE FUNCTION "abuse_assessment_append_only"() RETURNS trigger LANGUAGE plpgsql AS $verily$
BEGIN
	RAISE EXCEPTION 'abuse assessments are append-only';
END;
$verily$;
CREATE TRIGGER "abuse_assessment_append_only" BEFORE UPDATE OR DELETE ON "abuse_risk_assessments"
	FOR EACH ROW EXECUTE FUNCTION "abuse_assessment_append_only"();

-- A replay is found by its digest, and the rest of the gate reads one day.
CREATE INDEX "evidence_sha256_digest_idx" ON "evidence" ("sha256_digest");
CREATE INDEX "evidence_submitted_at_idx" ON "evidence" ("submitted_at");
