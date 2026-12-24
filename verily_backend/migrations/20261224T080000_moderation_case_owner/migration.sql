-- A case names the account answerable for its target. Only that account may
-- appeal, and nobody reviews a case about themselves.
ALTER TABLE "moderation_cases" ADD COLUMN "owner_id" BLOB CHECK (length("owner_id") = 16);
-- Whether a report holds its target before a person has looked is decided once,
-- when it arrives.
ALTER TABLE "moderation_cases" ADD COLUMN "holds_on_report" INTEGER NOT NULL DEFAULT 0 CHECK ("holds_on_report" IN (0, 1));
UPDATE "moderation_cases" SET "holds_on_report" = 1
WHERE "target_kind" <> 'app' AND "reason" IN ('hate', 'sexual_exploitation', 'child_safety', 'violence', 'self_harm', 'dangerous_activity', 'privacy', 'fraud');
CREATE INDEX "moderation_cases_owner_id_idx" ON "moderation_cases" ("owner_id");
CREATE INDEX "moderation_cases_reporter_id_idx" ON "moderation_cases" ("reporter_id");

UPDATE "moderation_cases" SET "owner_id" = (
	SELECT t."creator_id" FROM "actions" t WHERE lower(substr(hex(t."id"), 1, 8) || '-' || substr(hex(t."id"), 9, 4) || '-' || substr(hex(t."id"), 13, 4) || '-' || substr(hex(t."id"), 17, 4) || '-' || substr(hex(t."id"), 21)) = "moderation_cases"."target_id"
) WHERE "target_kind" = 'action';
UPDATE "moderation_cases" SET "owner_id" = (
	SELECT t."participant_id" FROM "attempts" t WHERE lower(substr(hex(t."id"), 1, 8) || '-' || substr(hex(t."id"), 9, 4) || '-' || substr(hex(t."id"), 13, 4) || '-' || substr(hex(t."id"), 17, 4) || '-' || substr(hex(t."id"), 21)) = "moderation_cases"."target_id"
) WHERE "target_kind" = 'attempt';
UPDATE "moderation_cases" SET "owner_id" = (
	SELECT t."owner_id" FROM "verily_apps" t WHERE lower(substr(hex(t."id"), 1, 8) || '-' || substr(hex(t."id"), 9, 4) || '-' || substr(hex(t."id"), 13, 4) || '-' || substr(hex(t."id"), 17, 4) || '-' || substr(hex(t."id"), 21)) = "moderation_cases"."target_id"
) WHERE "target_kind" = 'app';
UPDATE "moderation_cases" SET "owner_id" = unhex(replace("target_id", '-', ''))
WHERE "target_kind" = 'account' AND length(unhex(replace("target_id", '-', ''))) = 16;

-- The audit trail decides who may review an appeal, so a step cannot be
-- rewritten or removed once it is recorded.
CREATE TRIGGER "moderation_audit_no_update" BEFORE UPDATE ON "moderation_audit_entries"
BEGIN
	SELECT RAISE(ABORT, 'moderation audit entries are append-only');
END;
CREATE TRIGGER "moderation_audit_no_delete" BEFORE DELETE ON "moderation_audit_entries"
BEGIN
	SELECT RAISE(ABORT, 'moderation audit entries are append-only');
END;
