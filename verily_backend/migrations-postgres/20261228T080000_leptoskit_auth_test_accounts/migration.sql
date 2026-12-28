-- LeptosKit 0.5.2 auth pack, from leptoskit_cloud at v0.5.2.
-- dialect: postgres
--
-- Sessions are checked against the new table, so sign-in needs it even though
-- Verily makes no test accounts.

ALTER TABLE "auth"."challenges" DROP CONSTRAINT "auth_challenges_purpose_values";

ALTER TABLE "auth"."events" DROP CONSTRAINT "auth_events_kind_values";

CREATE TABLE "auth"."test_accounts" (
	"id" uuid NOT NULL,
	"account_id" uuid NOT NULL,
	"run_id" text NOT NULL,
	"tag" varchar(100),
	"created_by" text NOT NULL,
	"reason" varchar(200),
	"expires_at" timestamptz NOT NULL,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "auth_test_accounts_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_test_accounts_run_id_length" CHECK (char_length("run_id") >= 1 AND char_length("run_id") <= 100),
	CONSTRAINT "auth_test_accounts_created_by_length" CHECK (char_length("created_by") >= 1 AND char_length("created_by") <= 200)
);

CREATE UNIQUE INDEX "auth_test_accounts_account_id_key" ON "auth"."test_accounts" ("account_id");

CREATE INDEX "auth_test_accounts_run_id_idx" ON "auth"."test_accounts" ("run_id");

CREATE INDEX "auth_test_accounts_expires_at_idx" ON "auth"."test_accounts" ("expires_at");

ALTER TABLE "auth"."challenges" ADD CONSTRAINT "auth_challenges_purpose_values" CHECK ("purpose" IN ('email_code', 'second_factor', 'passkey_registration', 'passkey_authentication', 'provider', 'provider_sign_up', 'merge', 'wallet_link', 'wallet_proof', 'wallet_sign_in', 'password_pause', 'add_email', 'impersonation', 'domain_code', 'test_sign_in'));

ALTER TABLE "auth"."events" ADD CONSTRAINT "auth_events_kind_values" CHECK ("kind" IN ('signed_up', 'signed_in', 'sign_in_failed', 'signed_out', 'session_revoked', 'refresh_reused', 'code_sent', 'totp_enabled', 'totp_disabled', 'second_factor_failed', 'stepped_up', 'recovery_code_used', 'recovery_codes_regenerated', 'passkey_added', 'passkey_removed', 'passkey_failed', 'locked', 'unlocked', 'mfa_reset', 'identity_linked', 'identity_unlinked', 'account_merged', 'wallet_linked', 'wallet_unlinked', 'wallet_proved', 'wallet_sign_in_changed', 'wallet_failed', 'app_connected', 'app_disconnected', 'app_token_reused', 'app_registered', 'app_changed', 'app_deleted', 'account_deleted', 'password_set', 'password_changed', 'password_removed', 'password_reset', 'password_paused', 'email_added', 'email_removed', 'primary_email_changed', 'disabled', 'enabled', 'impersonated', 'organization_created', 'organization_deleted', 'organization_joined', 'organization_left', 'organization_removed', 'organization_role_changed', 'organization_invited', 'organization_domain_verified', 'organization_domain_removed', 'organization_join_requested', 'sso_connection_saved', 'sso_connection_removed', 'directory_token_created', 'directory_removed', 'deprovisioned', 'reprovisioned', 'setup_link_created', 'setup_link_revoked', 'setup_link_claimed', 'setup_finished', 'sso_tested', 'organization_policy_changed', 'test_account_created', 'test_account_signed_in', 'test_account_deleted'));

ALTER TABLE "auth"."test_accounts" ADD CONSTRAINT "auth_test_accounts_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE;
