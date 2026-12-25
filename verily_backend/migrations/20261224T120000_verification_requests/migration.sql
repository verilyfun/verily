-- A request now states its own proof and opens a private action when it is
-- accepted, instead of pointing at one of the App owner's actions. Rows made
-- before this can't be answered under the documented contract.
DROP TABLE "verification_requests";
CREATE TABLE "verification_requests" (
	"id" BLOB NOT NULL CHECK (length("id") = 16),
	"app_id" BLOB NOT NULL CHECK (length("app_id") = 16),
	"kind" TEXT NOT NULL CHECK ("kind" IN ('video', 'photo', 'audio', 'location')),
	"checks_content" INTEGER NOT NULL CHECK ("checks_content" IN (0, 1)),
	"instructions" TEXT CHECK (length("instructions") <= 280),
	"place_latitude" REAL,
	"place_longitude" REAL,
	"place_radius_meters" REAL,
	"spoken_challenge" INTEGER NOT NULL CHECK ("spoken_challenge" IN (0, 1)),
	"share_evidence" INTEGER NOT NULL CHECK ("share_evidence" IN (0, 1)),
	"redirect_uri" TEXT NOT NULL CHECK (length("redirect_uri") <= 512),
	"state" TEXT CHECK (length("state") <= 256),
	"status" TEXT NOT NULL DEFAULT 'open' CHECK ("status" IN ('open', 'accepted', 'completed', 'declined', 'expired')),
	"participant_id" BLOB CHECK (length("participant_id") = 16),
	"subject" TEXT CHECK (length("subject") <= 64),
	"action_id" BLOB CHECK (length("action_id") = 16),
	"attempt_id" BLOB CHECK (length("attempt_id") = 16),
	"accepted_at" TEXT,
	"code_hash" TEXT CHECK (length("code_hash") <= 64),
	"code_expires_at" TEXT,
	"code_used_at" TEXT,
	"completed_at" TEXT,
	"expires_at" TEXT NOT NULL,
	"created_at" TEXT NOT NULL,
	"updated_at" TEXT NOT NULL,
	CONSTRAINT "verification_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "verification_requests_app_id_fkey" FOREIGN KEY ("app_id") REFERENCES "verily_apps" ("id") ON DELETE CASCADE,
	CONSTRAINT "verification_requests_participant_id_fkey" FOREIGN KEY ("participant_id") REFERENCES "auth_accounts" ("id") ON DELETE SET NULL,
	CONSTRAINT "verification_requests_action_id_fkey" FOREIGN KEY ("action_id") REFERENCES "actions" ("id") ON DELETE SET NULL,
	CONSTRAINT "verification_requests_attempt_id_fkey" FOREIGN KEY ("attempt_id") REFERENCES "attempts" ("id") ON DELETE SET NULL
) STRICT;
CREATE INDEX "verification_requests_app_id_created_at_idx" ON "verification_requests" ("app_id", "created_at");
CREATE INDEX "verification_requests_status_expires_at_idx" ON "verification_requests" ("status", "expires_at");
CREATE INDEX "verification_requests_attempt_id_idx" ON "verification_requests" ("attempt_id");
CREATE UNIQUE INDEX "verification_requests_code_hash_key" ON "verification_requests" ("code_hash");
