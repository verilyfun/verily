-- A change a person's agent prepared. It does nothing until that person
-- confirms it on their phone, and it can be confirmed once.
CREATE TABLE "agent_requests" (
	"id" BLOB NOT NULL CHECK (length("id") = 16),
	"account_id" BLOB NOT NULL CHECK (length("account_id") = 16),
	"client_id" TEXT NOT NULL CHECK (length("client_id") >= 1 AND length("client_id") <= 2048),
	"agent_name" TEXT NOT NULL CHECK (length("agent_name") >= 1 AND length("agent_name") <= 100),
	"action_id" BLOB CHECK (length("action_id") = 16),
	"change_json" TEXT NOT NULL CHECK (length("change_json") >= 2 AND length("change_json") <= 64000),
	"status" TEXT NOT NULL DEFAULT 'waiting' CHECK ("status" IN ('waiting', 'confirmed', 'declined', 'withdrawn', 'outdated')),
	"outcome" TEXT CHECK ("outcome" IN ('saved', 'published', 'needs_funding', 'paused', 'resumed')),
	"challenge" TEXT CHECK (length("challenge") <= 64),
	"challenge_expires_at" TEXT,
	"expires_at" TEXT NOT NULL,
	"decided_at" TEXT,
	"confirmed_platform" TEXT CHECK ("confirmed_platform" IN ('android', 'ios')),
	"confirmed_key_id" TEXT CHECK (length("confirmed_key_id") <= 128),
	"created_at" TEXT NOT NULL,
	CONSTRAINT "agent_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "agent_requests_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth_accounts" ("id") ON DELETE CASCADE,
	CONSTRAINT "agent_requests_action_id_fkey" FOREIGN KEY ("action_id") REFERENCES "actions" ("id") ON DELETE CASCADE
) STRICT;
CREATE INDEX "agent_requests_account_id_created_at_idx" ON "agent_requests" ("account_id", "created_at");
CREATE INDEX "agent_requests_expires_at_idx" ON "agent_requests" ("expires_at");
