-- The same limits on text that SQLite already has, so a value one database
-- refuses is refused by the other one too.
ALTER TABLE "evidence_upload_reservations"
	ADD CONSTRAINT "evidence_upload_reservations_mime_type_length" CHECK (char_length("mime_type") >= 1 AND char_length("mime_type") <= 64),
	ADD CONSTRAINT "evidence_upload_reservations_object_key_length" CHECK (char_length("object_key") >= 1 AND char_length("object_key") <= 256),
	ADD CONSTRAINT "evidence_upload_reservations_requirement_id_length" CHECK (char_length("requirement_id") >= 1 AND char_length("requirement_id") <= 64),
	ADD CONSTRAINT "evidence_upload_reservations_sha256_digest_length" CHECK (char_length("sha256_digest") <= 64),
	ADD CONSTRAINT "evidence_upload_reservations_version_id_length" CHECK (char_length("version_id") <= 128);
ALTER TABLE "evidence_verification_votes"
	ADD CONSTRAINT "evidence_verification_votes_model_id_length" CHECK (char_length("model_id") >= 1 AND char_length("model_id") <= 128);
ALTER TABLE "action_qr_challenges"
	ADD CONSTRAINT "action_qr_challenges_code_hash_length" CHECK (char_length("code_hash") >= 1 AND char_length("code_hash") <= 64);
ALTER TABLE "app_attest_challenges"
	ADD CONSTRAINT "app_attest_challenges_nonce_length" CHECK (char_length("nonce") >= 1 AND char_length("nonce") <= 128);
ALTER TABLE "app_attest_keys"
	ADD CONSTRAINT "app_attest_keys_key_id_hash_length" CHECK (char_length("key_id_hash") >= 1 AND char_length("key_id_hash") <= 64),
	ADD CONSTRAINT "app_attest_keys_public_key_b64_length" CHECK (char_length("public_key_b64") >= 1 AND char_length("public_key_b64") <= 128);
ALTER TABLE "device_check_audits"
	ADD CONSTRAINT "device_check_audits_note_length" CHECK (char_length("note") <= 500);
ALTER TABLE "appeal_resolutions"
	ADD CONSTRAINT "appeal_resolutions_note_length" CHECK (char_length("note") <= 500);
ALTER TABLE "moderation_cases"
	ADD CONSTRAINT "moderation_cases_notes_length" CHECK (char_length("notes") <= 1000),
	ADD CONSTRAINT "moderation_cases_reason_length" CHECK (char_length("reason") >= 1 AND char_length("reason") <= 128),
	ADD CONSTRAINT "moderation_cases_target_id_length" CHECK (char_length("target_id") >= 1 AND char_length("target_id") <= 64);
ALTER TABLE "moderation_audit_entries"
	ADD CONSTRAINT "moderation_audit_entries_action_length" CHECK (char_length("action") >= 1 AND char_length("action") <= 64),
	ADD CONSTRAINT "moderation_audit_entries_note_length" CHECK (char_length("note") <= 500);
ALTER TABLE "verily_apps"
	ADD CONSTRAINT "verily_apps_name_length" CHECK (char_length("name") >= 1 AND char_length("name") <= 80),
	ADD CONSTRAINT "verily_apps_slug_length" CHECK (char_length("slug") >= 1 AND char_length("slug") <= 64),
	ADD CONSTRAINT "verily_apps_legacy_webhook_secret_length" CHECK (char_length("legacy_webhook_secret") >= 1 AND char_length("legacy_webhook_secret") <= 128),
	ADD CONSTRAINT "verily_apps_webhook_url_length" CHECK (char_length("webhook_url") <= 512);
ALTER TABLE "verily_app_keys"
	ADD CONSTRAINT "verily_app_keys_key_hash_length" CHECK (char_length("key_hash") >= 1 AND char_length("key_hash") <= 64),
	ADD CONSTRAINT "verily_app_keys_key_prefix_length" CHECK (char_length("key_prefix") >= 1 AND char_length("key_prefix") <= 24);
ALTER TABLE "verily_app_redirect_uris"
	ADD CONSTRAINT "verily_app_redirect_uris_uri_length" CHECK (char_length("uri") >= 1 AND char_length("uri") <= 512);
ALTER TABLE "verily_app_links"
	ADD CONSTRAINT "verily_app_links_external_user_id_length" CHECK (char_length("external_user_id") >= 1 AND char_length("external_user_id") <= 128);
ALTER TABLE "verily_app_link_codes"
	ADD CONSTRAINT "verily_app_link_codes_code_hash_length" CHECK (char_length("code_hash") >= 1 AND char_length("code_hash") <= 64),
	ADD CONSTRAINT "verily_app_link_codes_redirect_uri_length" CHECK (char_length("redirect_uri") >= 1 AND char_length("redirect_uri") <= 512);
ALTER TABLE "verily_app_confirmations"
	ADD CONSTRAINT "verily_app_confirmations_external_user_id_length" CHECK (char_length("external_user_id") >= 1 AND char_length("external_user_id") <= 128),
	ADD CONSTRAINT "verily_app_confirmations_idempotency_key_length" CHECK (char_length("idempotency_key") >= 1 AND char_length("idempotency_key") <= 128);
ALTER TABLE "verily_app_pull_checks"
	ADD CONSTRAINT "verily_app_pull_checks_requirement_id_length" CHECK (char_length("requirement_id") >= 1 AND char_length("requirement_id") <= 64);
ALTER TABLE "verily_app_webhook_deliveries"
	ADD CONSTRAINT "verily_app_webhook_deliveries_dedupe_key_length" CHECK (char_length("dedupe_key") <= 160),
	ADD CONSTRAINT "verily_app_webhook_deliveries_event_type_length" CHECK (char_length("event_type") >= 1 AND char_length("event_type") <= 64);
ALTER TABLE "verification_requests"
	ADD CONSTRAINT "verification_requests_code_hash_length" CHECK (char_length("code_hash") <= 64),
	ADD CONSTRAINT "verification_requests_instructions_length" CHECK (char_length("instructions") <= 280),
	ADD CONSTRAINT "verification_requests_redirect_uri_length" CHECK (char_length("redirect_uri") <= 512),
	ADD CONSTRAINT "verification_requests_state_length" CHECK (char_length("state") <= 256),
	ADD CONSTRAINT "verification_requests_subject_length" CHECK (char_length("subject") <= 64);
