-- A change a person's agent prepared. It does nothing until that person
-- confirms it on their phone, and it can be confirmed once.
CREATE TABLE "agent_requests" (
	"id" uuid NOT NULL,
	"account_id" uuid NOT NULL,
	"client_id" text NOT NULL,
	"agent_name" text NOT NULL,
	"action_id" uuid,
	"change_json" text NOT NULL,
	"status" text NOT NULL DEFAULT 'waiting',
	"outcome" text,
	"challenge" varchar(64),
	"challenge_expires_at" timestamptz,
	"expires_at" timestamptz NOT NULL,
	"decided_at" timestamptz,
	"confirmed_platform" text,
	"confirmed_key_id" varchar(128),
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "agent_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "agent_requests_client_id_length" CHECK (char_length("client_id") >= 1 AND char_length("client_id") <= 2048),
	CONSTRAINT "agent_requests_agent_name_length" CHECK (char_length("agent_name") >= 1 AND char_length("agent_name") <= 100),
	CONSTRAINT "agent_requests_change_json_length" CHECK (char_length("change_json") >= 2 AND char_length("change_json") <= 64000),
	CONSTRAINT "agent_requests_status_values" CHECK ("status" IN ('waiting', 'confirmed', 'declined', 'withdrawn', 'outdated')),
	CONSTRAINT "agent_requests_outcome_values" CHECK ("outcome" IN ('saved', 'published', 'needs_funding', 'paused', 'resumed')),
	CONSTRAINT "agent_requests_confirmed_platform_values" CHECK ("confirmed_platform" IN ('android', 'ios')),
	CONSTRAINT "agent_requests_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE,
	CONSTRAINT "agent_requests_action_id_fkey" FOREIGN KEY ("action_id") REFERENCES "actions" ("id") ON DELETE CASCADE
);
CREATE INDEX "agent_requests_account_id_created_at_idx" ON "agent_requests" ("account_id", "created_at");
CREATE INDEX "agent_requests_expires_at_idx" ON "agent_requests" ("expires_at");
