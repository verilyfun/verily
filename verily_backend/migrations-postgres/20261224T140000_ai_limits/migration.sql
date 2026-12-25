-- Each model call is charged to the attempt it checks, and each AI draft
-- records how it ended. The old rows held neither, and nothing refers to them.
DROP TABLE "ai_usage_requests";
CREATE TABLE "ai_usage_requests" (
	"id" uuid NOT NULL,
	"account_id" uuid NOT NULL,
	"feature" text NOT NULL,
	"status" text NOT NULL DEFAULT 'reserved',
	"completed_at" timestamptz,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "ai_usage_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "ai_usage_requests_feature_length" CHECK (char_length("feature") >= 1 AND char_length("feature") <= 64),
	CONSTRAINT "ai_usage_requests_status_values" CHECK ("status" IN ('reserved', 'succeeded', 'failed')),
	CONSTRAINT "ai_usage_requests_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE
);
CREATE INDEX "ai_usage_requests_account_id_created_at_idx" ON "ai_usage_requests" ("account_id", "created_at");

DROP TABLE "inference_cost_reservations";
CREATE TABLE "inference_cost_reservations" (
	"id" uuid NOT NULL,
	"attempt_id" uuid,
	"call_reference" text NOT NULL,
	"model_id" text NOT NULL,
	"policy_version" text NOT NULL,
	"reserved_micros" bigint NOT NULL,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "inference_cost_reservations_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "inference_cost_reservations_call_reference_length" CHECK (char_length("call_reference") >= 1 AND char_length("call_reference") <= 240),
	CONSTRAINT "inference_cost_reservations_model_id_length" CHECK (char_length("model_id") >= 1 AND char_length("model_id") <= 128),
	CONSTRAINT "inference_cost_reservations_policy_version_length" CHECK (char_length("policy_version") >= 1 AND char_length("policy_version") <= 80),
	CONSTRAINT "inference_cost_reservations_reserved_micros_range" CHECK ("reserved_micros" >= 1),
	CONSTRAINT "inference_cost_reservations_attempt_id_fkey" FOREIGN KEY ("attempt_id") REFERENCES "attempts" ("id") ON DELETE SET NULL
);
CREATE INDEX "inference_cost_reservations_attempt_id_idx" ON "inference_cost_reservations" ("attempt_id");
CREATE INDEX "inference_cost_reservations_created_at_idx" ON "inference_cost_reservations" ("created_at");
CREATE UNIQUE INDEX "inference_cost_reservations_call_reference_key" ON "inference_cost_reservations" ("call_reference");
