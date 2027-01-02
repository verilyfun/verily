//! Exercise the shipped registries. The usual test database builds today's tables directly.

use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_auth::Mailbox;
use leptoskit_auth::SessionToken;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Migration;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use sha2::Digest;
use sha2::Sha256;
use verily_backend::MIGRATIONS;
use verily_backend::POSTGRES_MIGRATIONS;
use verily_backend::schema::Account;

const UPGRADE: &str = "20261212T120000_leptoskit_auth";

#[tokio::test]
async fn sqlite_preserves_sessions_and_grants() {
	let db = Db::connect("sqlite::memory:").await.unwrap();
	check_upgrade(&db, MIGRATIONS).await;
}

#[tokio::test]
async fn sqlite_refuses_to_rebuild_clients_with_cascades_enabled() {
	let upgrade = MIGRATIONS.iter().position(|m| m.name == UPGRADE).unwrap();
	let db = leptoskit_db::testing::sqlite_migrated(&MIGRATIONS[..upgrade]).await;
	assert!(matches!(
		db.run_script(&MIGRATIONS[upgrade].sql).await,
		Err(DbError::Check { .. })
	));
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_auth_test with PostGIS available"]
async fn postgres_preserves_sessions_and_grants() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), "/verily_auth_test");
	assert!(parsed.query().is_none());
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	check_upgrade(&db, POSTGRES_MIGRATIONS).await;
	check_text_limits(&db).await;
}

/// Most tests run on SQLite, so a length limit that only the Postgres
/// migrations forgot would first be missed in production.
async fn check_text_limits(db: &Db) {
	let limits = db
		.fetch(Statement::new(
			"SELECT c.conrelid::regclass::text || ' ' || pg_get_constraintdef(c.oid)
				FROM pg_constraint c WHERE c.contype = 'c'",
			Vec::<Value>::new(),
		))
		.await
		.unwrap()
		.into_iter()
		.map(|row| match row.as_slice() {
			[Value::Text(limit)] => limit
				.replace("::text", "")
				.replace("char_length", "length")
				.replace(['(', ')', '"'], " "),
			other => panic!("unexpected row: {other:?}"),
		})
		.map(|limit| limit.split_whitespace().collect::<Vec<_>>().join(" "))
		.collect::<Vec<_>>();
	let mut checked = 0;
	let mut missing = Vec::new();
	for table in leptoskit_db::schema(Dialect::Postgres).unwrap().tables {
		// The tables of a LeptosKit package come with its own migrations.
		if table.name.namespace.is_some() {
			continue;
		}
		let name = table.name.name;
		for check in table.checks {
			let rule = serde_json::to_value(check.rule).unwrap();
			if rule["kind"] != "length" {
				continue;
			}
			let column = rule["column"].as_str().unwrap();
			for (bound, sign) in [("min", ">="), ("max", "<=")] {
				let Some(length) = rule[bound].as_u64() else {
					continue;
				};
				checked += 1;
				let wanted = format!("length {column} {sign} {length}");
				let exact = format!("length {column} = {length}");
				let holds = limits.iter().any(|limit| {
					limit.strip_prefix(&name).is_some_and(|rest| {
						let rest = format!("{rest} ");
						rest.contains(&format!(" {wanted} "))
							|| rest.contains(&format!(" {exact} "))
					})
				});
				if !holds {
					missing.push(format!("{name}: {wanted}"));
				}
			}
		}
	}
	assert!(checked > 50, "only {checked} limits were found");
	assert_eq!(missing, Vec::<String>::new());
}

async fn check_upgrade(db: &Db, migrations: &[Migration]) {
	let upgrade = migrations.iter().position(|m| m.name == UPGRADE).unwrap();
	db.migrate(&migrations[..upgrade]).await.unwrap();

	let token = SessionToken::new("session-before-upgrade");
	let hash = Sha256::digest(token.expose().as_bytes());
	let (auth, idp, new_id, param) = match db.dialect() {
		Dialect::Sqlite => ("auth_", "idp_", "randomblob(16)", "?1"),
		Dialect::Postgres => ("auth.", "idp.", "gen_random_uuid()", "$1"),
	};
	let bytes = |hex: &str| match db.dialect() {
		Dialect::Sqlite => format!("x'{hex}'"),
		Dialect::Postgres => format!("decode('{hex}', 'hex')"),
	};
	let access = bytes(&format!("{hash:x}"));
	let refresh = bytes("01");
	let previous = bytes("02");
	db.run_script(&format!(
		"INSERT INTO {auth}accounts (id, created_at) VALUES ({new_id}, '2026-01-01T00:00:00.000Z');
		 INSERT INTO accounts (id, display_name, created_at, updated_at)
			SELECT id, 'Ada', created_at, created_at FROM {auth}accounts;
		 INSERT INTO {auth}identities (id, account_id, provider, subject, email_verified, created_at)
			SELECT {new_id}, id, 'example', 'original', true, created_at FROM {auth}accounts;
		 INSERT INTO {auth}sessions (id, account_id, token_hash, refresh_hash, previous_refresh_hash,
			aal, authenticated_at, last_seen_at, idle_expires_at, expires_at, device, created_at)
			SELECT {new_id}, id, {access}, {refresh}, {previous}, 'aal1', created_at, created_at,
				'2099-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z', 'phone', created_at FROM {auth}accounts;
		 INSERT INTO {auth}events (id, account_id, kind, detail, created_at)
			SELECT {new_id}, id, 'signed_in', 'phone', created_at FROM {auth}accounts;
		 INSERT INTO {auth}challenges (id, purpose, subject, secret_hash, attempts, expires_at, created_at)
			SELECT {new_id}, 'email_code', 'original', {refresh}, 2, expires_at, created_at FROM {auth}sessions;
		 INSERT INTO {idp}clients (id, client_id, name, auth_method, jwks, grant_types, id_token_alg,
			redirect_uris, post_logout_redirect_uris, scopes, first_party, introspection, subject_salt,
			owner_id, dpop_bound, registration_hash, created_at)
			SELECT {new_id}, 'app', 'App', 'none', '{{}}', '[]', 'ES256', '[]', '[]', '[]',
				false, false, {access}, id, true, {previous}, created_at FROM {auth}accounts;
		 INSERT INTO {idp}grants (id, account_id, client_id, scopes, created_at, updated_at)
			SELECT {new_id}, owner_id, id, '[\"email\"]', created_at, created_at FROM {idp}clients;
		 INSERT INTO {idp}families (id, grant_id, account_id, client_id, scopes, id_token_claims,
			auth_time, expires_at, created_at)
			SELECT {new_id}, id, account_id, client_id, scopes, '[]', created_at,
				'2099-01-01T00:00:00.000Z', created_at FROM {idp}grants;"
	))
	.await
	.unwrap();

	let through_upgrade = &migrations[..=upgrade];
	assert_eq!(db.migrate(through_upgrade).await.unwrap(), [UPGRADE]);
	assert_eq!(
		db.migrate(through_upgrade).await.unwrap(),
		Vec::<String>::new()
	);
	// Today's sign-in reads the tables that later migrations of the pack add.
	db.migrate(migrations).await.unwrap();
	let service = Auth::builder(db, Keys::single("test", [7; 32]))
		.mailer(Mailbox::new())
		.build()
		.unwrap();
	let signed_in = service.resolve(&token).await.unwrap().unwrap();
	let preserved = format!(
		"SELECT a.display_name, i.subject, c.client_id, s.refresh_hash, s.previous_refresh_hash
		 FROM accounts a JOIN {auth}identities i ON i.account_id = a.id
		 JOIN {auth}sessions s ON s.account_id = a.id
		 JOIN {auth}events e ON e.account_id = a.id AND e.kind = 'signed_in' AND e.detail = 'phone'
		 JOIN {auth}challenges h ON h.subject = i.subject AND h.purpose = 'email_code' AND h.attempts = 2
		 JOIN {idp}grants g ON g.account_id = a.id JOIN {idp}clients c ON c.id = g.client_id
		 JOIN {idp}families f ON f.grant_id = g.id AND f.client_id = c.id AND f.account_id = a.id
		 WHERE c.owner_id = a.id AND c.document_refresh_at IS NULL AND c.dpop_bound
			AND c.registration_hash = {previous} AND g.scopes = '[\"email\"]' AND f.resource IS NULL
			AND s.organization_id IS NULL AND s.id = {param}"
	);
	let rows = db
		.fetch(Statement::new(
			preserved,
			vec![Value::Uuid(signed_in.session.uuid())],
		))
		.await
		.unwrap();
	assert_eq!(
		rows,
		vec![vec![
			Value::Text("Ada".into()),
			Value::Text("original".into()),
			Value::Text("app".into()),
			Value::Bytes(vec![1]),
			Value::Bytes(vec![2]),
		]]
	);
	// Whoever was there before gets these emails until they turn them off.
	let emailed = Account::query()
		.filter(|row| row.emails_about_appeals.eq(true) & row.appeals_email_at.is_null())
		.filter(|row| row.emails_about_results.eq(true) & row.results_email_at.is_null())
		.filter(|row| row.results_emailed_at.is_null() & row.wallet_reminded_at.is_null());
	assert_eq!(emailed.count(&db.system("count them")).await.unwrap(), 1);
	check_new_values(db, auth, idp).await;
	assert!(matches!(
		db.run_script(&format!(
			"UPDATE {auth}sessions SET organization_id = {new_id}"
		))
		.await,
		Err(DbError::ForeignKey { .. })
	));
}

/// The rows from before the upgrades may hold what each of them allowed.
async fn check_new_values(db: &Db, auth: &str, idp: &str) {
	db.run_script(&format!(
		"UPDATE {auth}events SET kind = 'organization_policy_changed';
		 UPDATE {auth}challenges SET purpose = 'domain_code';
		 UPDATE {auth}events SET kind = 'test_account_signed_in';
		 UPDATE {auth}challenges SET purpose = 'test_sign_in';
		 UPDATE {idp}clients SET client_id = 'https://example.test/clients/this-document-identifier-exceeds-the-old-limit.json';"
	))
	.await
	.unwrap();
}

/// The rejection receipts are additive: every shipped SQLite migration applies
/// in order to an empty database, and the receipt table arrives with the one
/// event-id uniqueness rule the delivery path relies on.
#[tokio::test]
async fn sqlite_applies_the_confirmation_receipt_migrations() {
	let db = leptoskit_db::testing::sqlite_migrated(MIGRATIONS).await;
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		MIGRATIONS
			.iter()
			.map(|migration| migration.name.clone())
			.collect::<Vec<_>>()
	);
	let columns = |table: &str| {
		let sql = format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid");
		let db = db.clone();
		async move {
			db.fetch(Statement::new(sql, Vec::<Value>::new()))
				.await
				.unwrap()
		}
	};
	assert_eq!(
		columns("verily_app_confirmation_receipts").await,
		[
			"id",
			"app_id",
			"event_id",
			"payload_digest",
			"rejection_code",
			"created_at"
		]
		.map(|name| vec![Value::Text(name.to_owned())])
		.to_vec()
	);
	// ALTER TABLE appends the new binding column, so it follows the columns
	// the shipped table was created with.
	assert_eq!(
		columns("verily_app_confirmations").await,
		[
			"id",
			"app_id",
			"action_id",
			"external_user_id",
			"idempotency_key",
			"verified",
			"created_at",
			"payload_digest",
		]
		.map(|name| vec![Value::Text(name.to_owned())])
		.to_vec()
	);
	let indexes = db
		.fetch(Statement::new(
			"SELECT name FROM pragma_index_list('verily_app_confirmation_receipts')
			 WHERE \"unique\" = 1 AND origin = 'c'",
			Vec::<Value>::new(),
		))
		.await
		.unwrap();
	assert_eq!(
		indexes,
		vec![vec![Value::Text(
			"verily_app_confirmation_receipts_app_id_event_id_key".into()
		)]]
	);
}

/// A case filed before the owner column finds the account it is about, and
/// the audit trail an appeal relies on can no longer be rewritten.
#[tokio::test]
async fn sqlite_gives_existing_moderation_cases_their_owner() {
	const OWNER: &str = "20261224T080000_moderation_case_owner";
	let position = MIGRATIONS.iter().position(|m| m.name == OWNER).unwrap();
	let db = leptoskit_db::testing::sqlite_migrated(&MIGRATIONS[..position]).await;
	let creator = "0193f0a1-0000-7000-8000-0000000000aa";
	let action = "0193f0a1-0000-7000-8000-0000000000bb";
	let blob = |id: &str| format!("x'{}'", id.replace('-', ""));
	let at = "'2026-12-20T00:00:00.000Z'";
	db.run_script(&format!(
		"INSERT INTO actions (id, creator_id, action_key, revision, status, title, description,
			recurrence, time_zone, verified_completions, creator_display_name, requirements_json,
			created_at, updated_at)
			VALUES ({action_id}, {owner}, 'mural', 1, 'active', 'Mural', 'Mural', 'once', 'UTC', 0,
				'Ada', '[]', {at}, {at});
		 INSERT INTO moderation_cases (id, reporter_id, target_kind, target_id, reason, status,
			created_at, updated_at) VALUES
			(x'{one}', x'{one}', 'action', '{action}', 'spam', 'held', {at}, {at}),
			(x'{two}', x'{one}', 'account', '{creator}', 'fraud', 'open', {at}, {at}),
			(x'{three}', x'{one}', 'account', 'not an id', 'spam', 'open', {at}, {at});
		 INSERT INTO moderation_audit_entries (id, case_id, actor_id, action, note, created_at)
			VALUES (x'{one}', x'{one}', x'{one}', 'held', 'Unsafe.', {at});",
		action_id = blob(action),
		owner = blob(creator),
		one = "01".repeat(16),
		two = "02".repeat(16),
		three = "03".repeat(16),
	))
	.await
	.unwrap();
	assert_eq!(
		db.migrate(&MIGRATIONS[..=position]).await.unwrap(),
		[OWNER.to_owned()]
	);
	let owners = db
		.fetch(Statement::new(
			"SELECT hex(owner_id) FROM moderation_cases ORDER BY id",
			Vec::<Value>::new(),
		))
		.await
		.unwrap();
	let owner = Value::Text(creator.replace('-', "").to_uppercase());
	assert_eq!(owners[..2], [vec![owner.clone()], vec![owner.clone()]]);
	assert_ne!(owners[2], [owner]);
	// Only the report in a high-risk category was holding its target.
	let holding = db
		.fetch(Statement::new(
			"SELECT hex(id) FROM moderation_cases WHERE holds_on_report = 1",
			Vec::<Value>::new(),
		))
		.await
		.unwrap();
	assert_eq!(holding, [vec![Value::Text("02".repeat(16))]]);
	for rewrite in [
		"UPDATE moderation_audit_entries SET action = 'cleared'",
		"DELETE FROM moderation_audit_entries",
	] {
		assert!(db.run_script(rewrite).await.is_err(), "{rewrite}");
	}
}

/// The usual test database comes from today's table definitions, so a column,
/// index or trigger a migration forgot would only be missed in production.
#[tokio::test]
async fn sqlite_migrations_build_the_tables_the_code_expects() {
	let shape = async |db: &Db| {
		let rows = db
			.fetch(Statement::new(
				"SELECT m.name || '.' || c.name || ' ' || c.type || ' ' || c.\"notnull\"
					FROM sqlite_master m, pragma_table_info(m.name) c WHERE m.type = 'table'
				 UNION SELECT i.sql FROM sqlite_master i WHERE i.type IN ('index', 'trigger') AND i.sql IS NOT NULL",
				Vec::<Value>::new(),
			))
			.await
			.unwrap();
		rows.into_iter()
			.flatten()
			.map(|value| format!("{value:?}"))
			.collect::<std::collections::BTreeSet<_>>()
	};
	let migrated = shape(&leptoskit_db::testing::sqlite_migrated(MIGRATIONS).await).await;
	let declared = shape(&leptoskit_db::testing::sqlite().await).await;
	// LeptosKit declares both: the store for MCP personal tokens, which Verily
	// does not offer, and SQLite's own place index. Production has PostGIS.
	let unused = ["mcp_personal_access_tokens", "rtree_action_places_location"];
	let missing: Vec<_> = declared
		.difference(&migrated)
		.filter(|item| !unused.iter().any(|name| item.contains(name)))
		.collect();
	assert!(missing.is_empty(), "no migration adds {missing:#?}");
}

#[tokio::test]
async fn abuse_assessments_cannot_be_rewritten() {
	let db = leptoskit_db::testing::sqlite_migrated(MIGRATIONS).await;
	let at = "'2026-12-24T00:00:00.000Z'";
	let id = "x'0193f0a1000070008000000000000001'";
	db.run_script(&format!(
		"INSERT INTO actions (id, creator_id, action_key, revision, status, title, description,
			recurrence, time_zone, verified_completions, creator_display_name, requirements_json,
			created_at, updated_at)
			VALUES ({id}, {id}, 'mural', 1, 'active', 'Mural', 'Mural', 'once', 'UTC', 0,
				'Ada', '[]', {at}, {at});
		 INSERT INTO abuse_risk_assessments (id, action_id, assessment_key, phase, policy_version,
			disposition, score, signals, created_at)
			VALUES ({id}, {id}, '{key}', 'value_authorization', 'verily-abuse-v1', 'allow', 0, '', {at});",
		key = "a".repeat(64),
	))
	.await
	.unwrap();
	for rewrite in [
		"UPDATE abuse_risk_assessments SET disposition = 'reject'",
		"DELETE FROM abuse_risk_assessments",
	] {
		assert!(db.run_script(rewrite).await.is_err(), "{rewrite}");
	}
}
