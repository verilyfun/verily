-- A case names the account answerable for its target. Only that account may
-- appeal, and nobody reviews a case about themselves.
ALTER TABLE "moderation_cases" ADD COLUMN "owner_id" uuid;
-- Whether a report holds its target before a person has looked is decided once,
-- when it arrives.
ALTER TABLE "moderation_cases" ADD COLUMN "holds_on_report" boolean NOT NULL DEFAULT false;
UPDATE "moderation_cases" SET "holds_on_report" = true
WHERE "target_kind" <> 'app' AND "reason" IN ('hate', 'sexual_exploitation', 'child_safety', 'violence', 'self_harm', 'dangerous_activity', 'privacy', 'fraud');
CREATE INDEX "moderation_cases_owner_id_idx" ON "moderation_cases" ("owner_id");
CREATE INDEX "moderation_cases_reporter_id_idx" ON "moderation_cases" ("reporter_id");

UPDATE "moderation_cases" SET "owner_id" = (
	SELECT t."creator_id" FROM "actions" t WHERE t."id"::text = "moderation_cases"."target_id"
) WHERE "target_kind" = 'action';
UPDATE "moderation_cases" SET "owner_id" = (
	SELECT t."participant_id" FROM "attempts" t WHERE t."id"::text = "moderation_cases"."target_id"
) WHERE "target_kind" = 'attempt';
UPDATE "moderation_cases" SET "owner_id" = (
	SELECT t."owner_id" FROM "verily_apps" t WHERE t."id"::text = "moderation_cases"."target_id"
) WHERE "target_kind" = 'app';
UPDATE "moderation_cases" SET "owner_id" = "target_id"::uuid
WHERE "target_kind" = 'account'
	AND "target_id" ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$';

-- The audit trail decides who may review an appeal, so a step cannot be
-- rewritten or removed once it is recorded.
CREATE FUNCTION "moderation_audit_append_only"() RETURNS trigger LANGUAGE plpgsql AS $verily$
BEGIN
	RAISE EXCEPTION 'moderation audit entries are append-only';
END;
$verily$;
CREATE TRIGGER "moderation_audit_append_only" BEFORE UPDATE OR DELETE ON "moderation_audit_entries"
	FOR EACH ROW EXECUTE FUNCTION "moderation_audit_append_only"();
