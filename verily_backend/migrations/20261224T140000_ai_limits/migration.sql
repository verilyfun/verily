-- Each model call is charged to the attempt it checks, and each AI draft
-- records how it ended. The old rows held neither, and nothing refers to them.
DROP TABLE "ai_usage_requests";
CREATE TABLE "ai_usage_requests" (
	"id" BLOB NOT NULL CHECK (length("id") = 16),
	"account_id" BLOB NOT NULL CHECK (length("account_id") = 16),
	"feature" TEXT NOT NULL CHECK (length("feature") >= 1 AND length("feature") <= 64),
	"status" TEXT NOT NULL DEFAULT 'reserved' CHECK ("status" IN ('reserved', 'succeeded', 'failed')),
	"completed_at" TEXT,
	"created_at" TEXT NOT NULL,
	CONSTRAINT "ai_usage_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "ai_usage_requests_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth_accounts" ("id") ON DELETE CASCADE
) STRICT;
CREATE INDEX "ai_usage_requests_account_id_created_at_idx" ON "ai_usage_requests" ("account_id", "created_at");

DROP TABLE "inference_cost_reservations";
CREATE TABLE "inference_cost_reservations" (
	"id" BLOB NOT NULL CHECK (length("id") = 16),
	"attempt_id" BLOB CHECK (length("attempt_id") = 16),
	"call_reference" TEXT NOT NULL CHECK (length("call_reference") >= 1 AND length("call_reference") <= 240),
	"model_id" TEXT NOT NULL CHECK (length("model_id") >= 1 AND length("model_id") <= 128),
	"policy_version" TEXT NOT NULL CHECK (length("policy_version") >= 1 AND length("policy_version") <= 80),
	"reserved_micros" INTEGER NOT NULL CHECK ("reserved_micros" >= 1),
	"created_at" TEXT NOT NULL,
	CONSTRAINT "inference_cost_reservations_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "inference_cost_reservations_attempt_id_fkey" FOREIGN KEY ("attempt_id") REFERENCES "attempts" ("id") ON DELETE SET NULL
) STRICT;
CREATE INDEX "inference_cost_reservations_attempt_id_idx" ON "inference_cost_reservations" ("attempt_id");
CREATE INDEX "inference_cost_reservations_created_at_idx" ON "inference_cost_reservations" ("created_at");
CREATE UNIQUE INDEX "inference_cost_reservations_call_reference_key" ON "inference_cost_reservations" ("call_reference");
