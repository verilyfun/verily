-- A decided rejection is the App's answer for its event id, kept beside the
-- successful confirmations so the id hears the same answer every retry. Only
-- the normalized fields' digest and the rejection code are stored: never the
-- subject, action, occurrence time, attempt, or body.
CREATE TABLE "verily_app_confirmation_receipts" (
	"id" uuid NOT NULL,
	"app_id" uuid NOT NULL,
	"event_id" text NOT NULL,
	"payload_digest" varchar(64) NOT NULL,
	"rejection_code" text NOT NULL,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "verily_app_confirmation_receipts_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "verily_app_confirmation_receipts_rejection_code_values" CHECK ("rejection_code" IN ('action_unavailable', 'no_open_pull_check', 'occurred_at_out_of_range', 'occurred_outside_period', 'occurred_outside_window', 'pull_requires_attempt', 'unknown_action', 'unknown_attempt', 'unknown_subject')),
	CONSTRAINT "verily_app_confirmation_receipts_event_id_length" CHECK (length("event_id") >= 1 AND length("event_id") <= 128),
	CONSTRAINT "verily_app_confirmation_receipts_app_id_fkey" FOREIGN KEY ("app_id") REFERENCES "verily_apps" ("id") ON DELETE CASCADE
);
CREATE UNIQUE INDEX "verily_app_confirmation_receipts_app_id_event_id_key" ON "verily_app_confirmation_receipts" ("app_id", "event_id");

-- A successful event confirmation binds its event id to the fields that
-- carried it, so a conflicting retry is a conflict and not a fresh decision.
-- Verdict receipts recorded before this migration keep it empty.
ALTER TABLE "verily_app_confirmations" ADD COLUMN "payload_digest" varchar(64);
