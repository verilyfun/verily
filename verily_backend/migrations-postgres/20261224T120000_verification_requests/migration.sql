-- A request now states its own proof and opens a private action when it is
-- accepted, instead of pointing at one of the App owner's actions. Rows made
-- before this can't be answered under the documented contract.
DROP TABLE "verification_requests";
CREATE TABLE "verification_requests" (
	"id" uuid NOT NULL,
	"app_id" uuid NOT NULL,
	"kind" text NOT NULL,
	"checks_content" boolean NOT NULL,
	"instructions" text,
	"place_latitude" double precision,
	"place_longitude" double precision,
	"place_radius_meters" double precision,
	"spoken_challenge" boolean NOT NULL,
	"share_evidence" boolean NOT NULL,
	"redirect_uri" text NOT NULL,
	"state" text,
	"status" text NOT NULL DEFAULT 'open',
	"participant_id" uuid,
	"subject" text,
	"action_id" uuid,
	"attempt_id" uuid,
	"accepted_at" timestamptz,
	"code_hash" text,
	"code_expires_at" timestamptz,
	"code_used_at" timestamptz,
	"completed_at" timestamptz,
	"expires_at" timestamptz NOT NULL,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "verification_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "verification_requests_kind_values" CHECK ("kind" IN ('video', 'photo', 'audio', 'location')),
	CONSTRAINT "verification_requests_status_values" CHECK ("status" IN ('open', 'accepted', 'completed', 'declined', 'expired')),
	CONSTRAINT "verification_requests_app_id_fkey" FOREIGN KEY ("app_id") REFERENCES "verily_apps" ("id") ON DELETE CASCADE,
	CONSTRAINT "verification_requests_participant_id_fkey" FOREIGN KEY ("participant_id") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL,
	CONSTRAINT "verification_requests_action_id_fkey" FOREIGN KEY ("action_id") REFERENCES "actions" ("id") ON DELETE SET NULL,
	CONSTRAINT "verification_requests_attempt_id_fkey" FOREIGN KEY ("attempt_id") REFERENCES "attempts" ("id") ON DELETE SET NULL
);
CREATE INDEX "verification_requests_app_id_created_at_idx" ON "verification_requests" ("app_id", "created_at");
CREATE INDEX "verification_requests_status_expires_at_idx" ON "verification_requests" ("status", "expires_at");
CREATE INDEX "verification_requests_attempt_id_idx" ON "verification_requests" ("attempt_id");
CREATE UNIQUE INDEX "verification_requests_code_hash_key" ON "verification_requests" ("code_hash");
