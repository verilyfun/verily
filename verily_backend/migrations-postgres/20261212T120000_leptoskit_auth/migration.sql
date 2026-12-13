-- LeptosKit 0.5 auth and idp packs, from leptoskit_cloud at f50327d6.
-- dialect: postgres
-- Forward only: a downgrade would discard session and authorization data.

ALTER TABLE "auth"."accounts" ADD COLUMN "default_factor" text;
ALTER TABLE "auth"."accounts" ADD CONSTRAINT "auth_accounts_default_factor_values" CHECK ("default_factor" IN ('totp', 'recovery_code', 'passkey'));
ALTER TABLE "auth"."accounts" ADD COLUMN "disabled_reason" varchar(500);
ALTER TABLE "auth"."accounts" ADD COLUMN "disabled_until" timestamptz;

ALTER TABLE "auth"."sessions" ADD COLUMN "user_agent" varchar(512);
ALTER TABLE "auth"."sessions" ADD COLUMN "ip_address" varchar(45);
ALTER TABLE "auth"."sessions" ADD COLUMN "city" varchar(100);
ALTER TABLE "auth"."sessions" ADD COLUMN "country" varchar(2);
ALTER TABLE "auth"."sessions" ADD COLUMN "device_hash" bytea;
ALTER TABLE "auth"."sessions" ADD COLUMN "impersonator_id" uuid;
ALTER TABLE "auth"."sessions" ADD COLUMN "organization_id" uuid;
ALTER TABLE "auth"."sessions" ADD COLUMN "sso_organization_id" uuid;
ALTER TABLE "auth"."sessions" ADD COLUMN "impersonator_name" varchar(200);

ALTER TABLE "auth"."events" ADD COLUMN "city" varchar(100);
ALTER TABLE "auth"."events" ADD COLUMN "country" varchar(2);
ALTER TABLE "auth"."events" ADD COLUMN "actor_id" uuid;
ALTER TABLE "auth"."events" ADD COLUMN "actor_name" varchar(200);

ALTER TABLE "auth"."passkeys" ADD COLUMN "automatic" boolean NOT NULL DEFAULT false;

CREATE INDEX "auth_emails_account_id_idx" ON "auth"."emails" ("account_id");
CREATE INDEX "auth_events_account_id_created_at_idx" ON "auth"."events" ("account_id", "created_at");
CREATE INDEX "auth_sessions_account_id_created_at_idx" ON "auth"."sessions" ("account_id", "created_at");

-- Extend the allowed challenge purposes and event kinds.
ALTER TABLE "auth"."challenges" DROP CONSTRAINT "auth_challenges_purpose_values";
ALTER TABLE "auth"."events" DROP CONSTRAINT "auth_events_kind_values";
ALTER TABLE "auth"."challenges" ADD CONSTRAINT "auth_challenges_purpose_values" CHECK ("purpose" IN ('email_code', 'second_factor', 'passkey_registration', 'passkey_authentication', 'provider', 'provider_sign_up', 'merge', 'wallet_link', 'wallet_proof', 'wallet_sign_in', 'password_pause', 'add_email', 'impersonation', 'domain_code'));
ALTER TABLE "auth"."events" ADD CONSTRAINT "auth_events_kind_values" CHECK ("kind" IN ('signed_up', 'signed_in', 'sign_in_failed', 'signed_out', 'session_revoked', 'refresh_reused', 'code_sent', 'totp_enabled', 'totp_disabled', 'second_factor_failed', 'stepped_up', 'recovery_code_used', 'recovery_codes_regenerated', 'passkey_added', 'passkey_removed', 'passkey_failed', 'locked', 'unlocked', 'mfa_reset', 'identity_linked', 'identity_unlinked', 'account_merged', 'wallet_linked', 'wallet_unlinked', 'wallet_proved', 'wallet_sign_in_changed', 'wallet_failed', 'app_connected', 'app_disconnected', 'app_token_reused', 'app_registered', 'app_changed', 'app_deleted', 'account_deleted', 'password_set', 'password_changed', 'password_removed', 'password_reset', 'password_paused', 'email_added', 'email_removed', 'primary_email_changed', 'disabled', 'enabled', 'impersonated', 'organization_created', 'organization_deleted', 'organization_joined', 'organization_left', 'organization_removed', 'organization_role_changed', 'organization_invited', 'organization_domain_verified', 'organization_domain_removed', 'organization_join_requested', 'sso_connection_saved', 'sso_connection_removed', 'directory_token_created', 'directory_removed', 'deprovisioned', 'reprovisioned', 'setup_link_created', 'setup_link_revoked', 'setup_link_claimed', 'setup_finished', 'sso_tested', 'organization_policy_changed'));

-- Organization and directory tables registered by the auth pack.
CREATE TABLE "auth"."invitations" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"email" varchar(254) NOT NULL,
	"role" text NOT NULL,
	"token_hash" bytea NOT NULL,
	"expires_at" timestamptz NOT NULL,
	"invited_by" uuid,
	"closed_at" timestamptz,
	"outcome" text,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "auth_invitations_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_invitations_email_pattern" CHECK ("email" ~ '^[^@\s]+@[^@\s]+\.[^@\s]+$'),
	CONSTRAINT "auth_invitations_role_length" CHECK (char_length("role") >= 1 AND char_length("role") <= 64),
	CONSTRAINT "auth_invitations_outcome_values" CHECK ("outcome" IN ('accepted', 'declined', 'revoked'))
);

CREATE UNIQUE INDEX "auth_invitations_token_hash_key" ON "auth"."invitations" ("token_hash");
CREATE INDEX "auth_invitations_organization_id_idx" ON "auth"."invitations" ("organization_id");
CREATE INDEX "auth_invitations_email_idx" ON "auth"."invitations" ("email");

CREATE TABLE "auth"."memberships" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"account_id" uuid NOT NULL,
	"role" text NOT NULL,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_memberships_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_memberships_role_length" CHECK (char_length("role") >= 1 AND char_length("role") <= 64)
);

CREATE INDEX "auth_memberships_account_id_idx" ON "auth"."memberships" ("account_id");
CREATE UNIQUE INDEX "auth_memberships_organization_id_account_id_key" ON "auth"."memberships" ("organization_id", "account_id");

CREATE TABLE "auth"."organizations" (
	"id" uuid NOT NULL,
	"slug" text NOT NULL,
	"name" text NOT NULL,
	"image_url" varchar(2048),
	"created_by" uuid,
	"require_sso" boolean NOT NULL DEFAULT false,
	"require_second_step" boolean NOT NULL DEFAULT false,
	"session_hours" integer,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_organizations_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_organizations_slug_length" CHECK (char_length("slug") >= 2 AND char_length("slug") <= 48),
	CONSTRAINT "auth_organizations_name_length" CHECK (char_length("name") >= 1 AND char_length("name") <= 100),
	CONSTRAINT "auth_organizations_session_hours_range" CHECK ("session_hours" >= 1 AND "session_hours" <= 720)
);

CREATE UNIQUE INDEX "auth_organizations_slug_key" ON "auth"."organizations" ("slug");

CREATE TABLE "auth"."membership_requests" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"account_id" uuid NOT NULL,
	"email" varchar(254),
	"closed_at" timestamptz,
	"created_at" timestamptz NOT NULL,
	CONSTRAINT "auth_membership_requests_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_membership_requests_email_pattern" CHECK ("email" ~ '^[^@\s]+@[^@\s]+\.[^@\s]+$')
);

CREATE INDEX "auth_membership_requests_account_id_idx" ON "auth"."membership_requests" ("account_id");
CREATE UNIQUE INDEX "auth_membership_requests_organization_id_account_id_key" ON "auth"."membership_requests" ("organization_id", "account_id");

CREATE TABLE "auth"."organization_domains" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"domain" text NOT NULL,
	"enrollment" text NOT NULL,
	"affiliated_at" timestamptz,
	"owned_at" timestamptz,
	"dns_token" text NOT NULL,
	"created_by" uuid,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_organization_domains_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_organization_domains_domain_length" CHECK (char_length("domain") >= 3 AND char_length("domain") <= 253),
	CONSTRAINT "auth_organization_domains_enrollment_values" CHECK ("enrollment" IN ('manual', 'automatic_invitation', 'automatic_suggestion')),
	CONSTRAINT "auth_organization_domains_dns_token_length" CHECK (char_length("dns_token") >= 16 AND char_length("dns_token") <= 64)
);

CREATE INDEX "auth_organization_domains_domain_idx" ON "auth"."organization_domains" ("domain");
CREATE UNIQUE INDEX "auth_organization_domains_organization_id_domain_key" ON "auth"."organization_domains" ("organization_id", "domain");

CREATE TABLE "auth"."sso_connections" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"name" text NOT NULL,
	"protocol" text NOT NULL DEFAULT 'oidc',
	"issuer" text NOT NULL,
	"client_id" text,
	"client_secret" bytea,
	"enabled" boolean NOT NULL,
	"sso_url" varchar(2048),
	"sso_binding" text NOT NULL DEFAULT 'redirect',
	"certificates" varchar(32768),
	"trust_idp_mfa" boolean NOT NULL,
	"tested_at" timestamptz,
	"test_error" varchar(1000),
	"test_email" varchar(254),
	"test_subject" varchar(255),
	"test_mfa" boolean NOT NULL DEFAULT false,
	"test_claims" varchar(4000),
	"created_by" uuid,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_sso_connections_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_sso_connections_name_length" CHECK (char_length("name") >= 1 AND char_length("name") <= 100),
	CONSTRAINT "auth_sso_connections_issuer_length" CHECK (char_length("issuer") >= 9 AND char_length("issuer") <= 2048),
	CONSTRAINT "auth_sso_connections_client_id_length" CHECK (char_length("client_id") >= 1 AND char_length("client_id") <= 512),
	CONSTRAINT "auth_sso_connections_protocol_values" CHECK ("protocol" IN ('oidc', 'saml')),
	CONSTRAINT "auth_sso_connections_sso_binding_values" CHECK ("sso_binding" IN ('redirect', 'post')),
	CONSTRAINT "auth_sso_connections_test_email_pattern" CHECK ("test_email" ~ '^[^@\s]+@[^@\s]+\.[^@\s]+$')
);

CREATE UNIQUE INDEX "auth_sso_connections_organization_id_key" ON "auth"."sso_connections" ("organization_id");

CREATE TABLE "auth"."scim_directories" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"token_hash" bytea NOT NULL,
	"token_hint" text NOT NULL,
	"token_created_at" timestamptz NOT NULL,
	"last_used_at" timestamptz,
	"created_by" uuid,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_scim_directories_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_scim_directories_token_hint_length" CHECK (char_length("token_hint") >= 1 AND char_length("token_hint") <= 8)
);

CREATE UNIQUE INDEX "auth_scim_directories_token_hash_key" ON "auth"."scim_directories" ("token_hash");
CREATE UNIQUE INDEX "auth_scim_directories_organization_id_key" ON "auth"."scim_directories" ("organization_id");

CREATE TABLE "auth"."scim_users" (
	"id" uuid NOT NULL,
	"directory_id" uuid NOT NULL,
	"user_name" text NOT NULL,
	"user_name_key" text NOT NULL,
	"external_id" varchar(512),
	"active" boolean NOT NULL,
	"email" varchar(254),
	"account_id" uuid,
	"resource" varchar(65536) NOT NULL,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_scim_users_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_scim_users_user_name_length" CHECK (char_length("user_name") >= 1 AND char_length("user_name") <= 256),
	CONSTRAINT "auth_scim_users_user_name_key_length" CHECK (char_length("user_name_key") >= 1 AND char_length("user_name_key") <= 256),
	CONSTRAINT "auth_scim_users_email_pattern" CHECK ("email" ~ '^[^@\s]+@[^@\s]+\.[^@\s]+$')
);

CREATE INDEX "auth_scim_users_directory_id_external_id_idx" ON "auth"."scim_users" ("directory_id", "external_id");
CREATE INDEX "auth_scim_users_account_id_idx" ON "auth"."scim_users" ("account_id");
CREATE UNIQUE INDEX "auth_scim_users_directory_id_user_name_key_key" ON "auth"."scim_users" ("directory_id", "user_name_key");

CREATE TABLE "auth"."setup_links" (
	"id" uuid NOT NULL,
	"organization_id" uuid NOT NULL,
	"token_hash" bytea NOT NULL,
	"token_hint" text NOT NULL,
	"email" varchar(254),
	"domains" boolean NOT NULL,
	"sso" boolean NOT NULL,
	"directory" boolean NOT NULL,
	"account_id" uuid,
	"claimed_at" timestamptz,
	"expires_at" timestamptz NOT NULL,
	"created_by" uuid,
	"created_at" timestamptz NOT NULL,
	"updated_at" timestamptz NOT NULL,
	CONSTRAINT "auth_setup_links_pkey" PRIMARY KEY ("id"),
	CONSTRAINT "auth_setup_links_token_hint_length" CHECK (char_length("token_hint") >= 1 AND char_length("token_hint") <= 8),
	CONSTRAINT "auth_setup_links_email_pattern" CHECK ("email" ~ '^[^@\s]+@[^@\s]+\.[^@\s]+$')
);

CREATE UNIQUE INDEX "auth_setup_links_token_hash_key" ON "auth"."setup_links" ("token_hash");
CREATE INDEX "auth_setup_links_account_id_idx" ON "auth"."setup_links" ("account_id");
CREATE UNIQUE INDEX "auth_setup_links_organization_id_key" ON "auth"."setup_links" ("organization_id");

ALTER TABLE "auth"."events" ADD CONSTRAINT "auth_events_actor_id_fkey" FOREIGN KEY ("actor_id") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."sessions" ADD CONSTRAINT "auth_sessions_impersonator_id_fkey" FOREIGN KEY ("impersonator_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."invitations" ADD CONSTRAINT "auth_invitations_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."invitations" ADD CONSTRAINT "auth_invitations_invited_by_fkey" FOREIGN KEY ("invited_by") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."memberships" ADD CONSTRAINT "auth_memberships_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."memberships" ADD CONSTRAINT "auth_memberships_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."organizations" ADD CONSTRAINT "auth_organizations_created_by_fkey" FOREIGN KEY ("created_by") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."sessions" ADD CONSTRAINT "auth_sessions_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."membership_requests" ADD CONSTRAINT "auth_membership_requests_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."membership_requests" ADD CONSTRAINT "auth_membership_requests_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."organization_domains" ADD CONSTRAINT "auth_organization_domains_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."organization_domains" ADD CONSTRAINT "auth_organization_domains_created_by_fkey" FOREIGN KEY ("created_by") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."sso_connections" ADD CONSTRAINT "auth_sso_connections_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."sso_connections" ADD CONSTRAINT "auth_sso_connections_created_by_fkey" FOREIGN KEY ("created_by") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."scim_directories" ADD CONSTRAINT "auth_scim_directories_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."scim_directories" ADD CONSTRAINT "auth_scim_directories_created_by_fkey" FOREIGN KEY ("created_by") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."scim_users" ADD CONSTRAINT "auth_scim_users_directory_id_fkey" FOREIGN KEY ("directory_id") REFERENCES "auth"."scim_directories" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."scim_users" ADD CONSTRAINT "auth_scim_users_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."setup_links" ADD CONSTRAINT "auth_setup_links_organization_id_fkey" FOREIGN KEY ("organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."setup_links" ADD CONSTRAINT "auth_setup_links_account_id_fkey" FOREIGN KEY ("account_id") REFERENCES "auth"."accounts" ("id") ON DELETE CASCADE;
ALTER TABLE "auth"."setup_links" ADD CONSTRAINT "auth_setup_links_created_by_fkey" FOREIGN KEY ("created_by") REFERENCES "auth"."accounts" ("id") ON DELETE SET NULL;
ALTER TABLE "auth"."sessions" ADD CONSTRAINT "auth_sessions_sso_organization_id_fkey" FOREIGN KEY ("sso_organization_id") REFERENCES "auth"."organizations" ("id") ON DELETE SET NULL;

-- Resource indicators, device authorization freshness and client metadata URLs.
ALTER TABLE "idp"."authorizations" ADD COLUMN "resource" varchar(2048);
ALTER TABLE "idp"."device_codes" ADD COLUMN "resource" varchar(2048);
ALTER TABLE "idp"."families" ADD COLUMN "resource" varchar(2048);
ALTER TABLE "idp"."clients" ADD COLUMN "document_refresh_at" timestamptz;
ALTER TABLE "idp"."clients" ALTER COLUMN "client_id" TYPE varchar(2048);
ALTER TABLE "idp"."device_codes" ADD COLUMN "max_age" integer;
ALTER TABLE "idp"."device_codes" ADD CONSTRAINT "idp_device_codes_max_age_range" CHECK ("max_age" >= 0);

-- Refresh live projections. Hashes stay out of the payloads.
DROP TRIGGER "live_capture" ON "auth"."accounts";
DROP TRIGGER "live_capture" ON "auth"."sessions";
CREATE TRIGGER "live_capture" AFTER INSERT OR UPDATE OR DELETE ON "auth"."accounts" FOR EACH ROW EXECUTE FUNCTION "live"."capture"('auth.accounts', 'id', 'id', 'created_at', 'disabled_at', 'disabled_reason', 'disabled_until', 'locked_until', 'default_factor');
CREATE TRIGGER "live_capture" AFTER INSERT OR UPDATE OR DELETE ON "auth"."memberships" FOR EACH ROW EXECUTE FUNCTION "live"."capture"('auth.memberships', 'id', 'id', 'organization_id', 'account_id', 'role', 'created_at', 'updated_at');
CREATE TRIGGER "live_capture" AFTER INSERT OR UPDATE OR DELETE ON "auth"."organizations" FOR EACH ROW EXECUTE FUNCTION "live"."capture"('auth.organizations', 'id', 'id', 'slug', 'name', 'image_url', 'created_by', 'require_sso', 'require_second_step', 'session_hours', 'created_at', 'updated_at');
CREATE TRIGGER "live_capture" AFTER INSERT OR UPDATE OR DELETE ON "auth"."sessions" FOR EACH ROW EXECUTE FUNCTION "live"."capture"('auth.sessions', 'id', 'id', 'account_id', 'access_expires_at', 'refreshed_at', 'aal', 'authenticated_at', 'mfa_at', 'last_seen_at', 'idle_expires_at', 'expires_at', 'device', 'user_agent', 'ip_address', 'city', 'country', 'revoked_at', 'impersonator_id', 'impersonator_name', 'organization_id', 'sso_organization_id', 'created_at');
