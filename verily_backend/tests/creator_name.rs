//! The name that other people see on a creator's actions.

mod support;

use leptoskit_auth::OnSignUp as _;
use leptoskit_auth::Profile;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Read as _;
use leptoskit_db::Statement;
use leptoskit_rpc as rpc;
use support::Person;
use support::World;
use support::assert_forbidden;
use support::assert_invalid;
use support::assert_unauthorized;
use support::save_draft;
use support::world;
use support::world_on;
use verily_api::ActionFilter;
use verily_api::CreatorName;
use verily_api::DraftInput;
use verily_api::DraftSaved;
use verily_api::ProofKind;
use verily_app::ops::CloseAccount;
use verily_app::ops::GetAction;
use verily_app::ops::GetCreatorName;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::PauseAction;
use verily_app::ops::PublishAction;
use verily_app::ops::SetCreatorName;
use verily_backend::schema::Account;
use verily_rewards::schema::ActionRow;

async fn rename(world: &World, who: &Person, name: &str) -> rpc::Result<CreatorName> {
	let rename = SetCreatorName { name: name.into() };
	world.call(&who.identity, rename).await
}

async fn name_of(world: &World, who: &Person) -> CreatorName {
	world.call(&who.identity, GetCreatorName {}).await.unwrap()
}

async fn close(world: &World, who: &Person) -> rpc::Result<()> {
	let close = CloseAccount {
		confirmation: "DELETE".into(),
	};
	world.call(&who.identity, close).await
}

async fn draft(world: &World, creator: &Person, title: &str) -> rpc::Result<DraftSaved> {
	let draft = DraftInput {
		title: title.into(),
		place_name: "The old oak".into(),
		proofs: vec![ProofKind::Photo],
		..DraftInput::blank()
	};
	world.call(&creator.identity, save_draft(draft)).await
}

async fn publish(world: &World, creator: &Person, title: &str) -> String {
	let saved = draft(world, creator, title).await.unwrap();
	let publish = PublishAction {
		action_id: saved.id.clone(),
		revision: saved.revision,
		with_reward: false,
	};
	let outcome = world.call(&creator.identity, publish).await.unwrap();
	assert!(outcome.is_live());
	saved.id
}

async fn row(world: &World, action: &str) -> ActionRow {
	ActionRow::get(&world.db, Id::from_uuid(action.parse().unwrap()))
		.await
		.unwrap()
}

/// The names that `creator`'s actions carry.
async fn carried(world: &World, creator: &Person) -> Vec<String> {
	ActionRow::query()
		.filter(|row| row.creator_id.eq(creator.account().uuid()))
		.all(&world.db)
		.await
		.unwrap()
		.into_iter()
		.map(|row| row.creator_display_name)
		.collect()
}

#[tokio::test]
async fn everyone_reads_and_changes_only_their_own_name() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let bea = world.person("bea@example.test").await;
	let unnamed = CreatorName {
		name: "Verily member".into(),
		placeholder: true,
	};
	assert_eq!(name_of(&world, &ada).await, unnamed);

	let named = CreatorName {
		name: "Ada’s Walks".into(),
		placeholder: false,
	};
	let renamed = rename(&world, &ada, "  Ada’s Walks ").await.unwrap();
	assert_eq!(renamed, named);
	assert_eq!(name_of(&world, &ada).await, named);
	assert_eq!(name_of(&world, &bea).await, unnamed);

	// Not even code that runs as Ada can write Bea's row.
	let context = leptoskit_auth::context(Some(ada.signed_in.clone()));
	let changed = Account::update()
		.filter(|row| row.id.eq(bea.account()))
		.set(|row| row.display_name, "Ada".to_owned())
		.run(&world.db.with_context(context))
		.await;
	assert_eq!(changed.unwrap(), 0);
	assert_eq!(name_of(&world, &bea).await, unnamed);

	let nobody = world.anonymous();
	assert_unauthorized(world.call(&nobody, GetCreatorName {}).await);
	let rename = SetCreatorName { name: "Ada".into() };
	assert_unauthorized(world.call(&nobody, rename).await);
}

#[tokio::test]
async fn a_new_name_shows_on_every_action_and_changes_nothing_else() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let bea = world.person("bea@example.test").await;
	let drafted = draft(&world, &ada, "Find the oak").await.unwrap().id;
	let live = publish(&world, &ada, "Photograph the river").await;
	let paused = publish(&world, &ada, "Count the swans").await;
	let pause = PauseAction {
		action_id: paused.clone(),
		paused: true,
	};
	world.call(&ada.identity, pause).await.unwrap();
	// Bea sees who is behind it as soon as she opens it.
	let seen = async || {
		let list = ListAvailableActions {
			filter: ActionFilter::All,
			latitude: None,
			longitude: None,
		};
		let cards = world.call(&bea.identity, list).await.unwrap();
		let card = cards.into_iter().find(|card| card.id == live).unwrap();
		let page = GetAction {
			action_id: live.clone(),
		};
		let page = world.call(&bea.identity, page).await.unwrap();
		[card.creator, page.creator]
	};
	assert_eq!(seen().await, ["Verily member", "Verily member"]);

	// What an App asks for is posted in the App's name.
	let private = draft(&world, &ada, "Verification").await.unwrap().id;
	ActionRow::update()
		.filter(|row| row.id.eq(Id::from_uuid(private.parse().unwrap())))
		.set(|row| row.status, "private".to_owned())
		.set(|row| row.creator_display_name, "Walking Club".to_owned())
		.run(&world.db)
		.await
		.unwrap();
	let other = publish(&world, &bea, "Sweep the steps").await;

	// Whoever is reading one, or has it open, still holds the current version.
	let version = async |id: &str| {
		let row = row(&world, id).await;
		(row.revision, row.status, row.title, row.updated_at)
	};
	let mut before = Vec::new();
	for id in [&drafted, &live, &paused] {
		before.push((id, version(id).await));
	}
	rename(&world, &ada, "Ada’s Walks").await.unwrap();
	for (id, before) in before {
		let shown = row(&world, id).await.creator_display_name;
		assert_eq!(shown, "Ada’s Walks", "{id}");
		assert_eq!(version(id).await, before);
	}
	assert_eq!(seen().await, ["Ada’s Walks", "Ada’s Walks"]);
	let unchanged = async |id: &str| row(&world, id).await.creator_display_name;
	assert_eq!(unchanged(&private).await, "Walking Club");
	assert_eq!(unchanged(&other).await, "Verily member");

	let next = draft(&world, &ada, "Climb the hill").await.unwrap().id;
	assert_eq!(unchanged(&next).await, "Ada’s Walks");
}

#[tokio::test]
async fn a_name_nobody_can_have_is_refused_with_what_is_wrong() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let longest = "é".repeat(80);
	publish(&world, &ada, "Photograph the river").await;
	rename(&world, &ada, &longest).await.unwrap();
	// The whole name, because an action can hold all of it.
	assert_eq!(carried(&world, &ada).await, [longest.as_str()]);

	let too_long = "é".repeat(81);
	for (name, code) in [
		("", "nameRequired"),
		(" \n\u{a0}", "nameRequired"),
		("\u{200b} \u{3164}\u{2060}", "nameRequired"),
		("\u{e0100}", "nameRequired"),
		("\u{180b}", "nameRequired"),
		("\u{fff9}", "nameRequired"),
		("\u{fffb} \u{fffc}", "nameRequired"),
		("\u{301}", "nameRequired"),
		("\u{e000}", "nameRequired"),
		("\u{ffff}", "nameRequired"),
		("\u{13441}\u{13442}\u{1d159}", "nameRequired"),
		(too_long.as_str(), "nameTooLong"),
		("Ada\nLovelace", "nameUnsafe"),
		("Ada\u{2028}Lovelace", "nameUnsafe"),
		("Ada\u{2029}Lovelace", "nameUnsafe"),
		("Ada \u{202e}ylireV", "nameUnsafe"),
		("Verily", "nameReserved"),
		("verily support", "nameReserved"),
		("VERILY.FUN", "nameReserved"),
		("V e r i l y", "nameReserved"),
		("V. E. R. I. L. Y. support", "nameReserved"),
		("V.E.R.I.L.Y support", "nameReserved"),
		("Ver-ily", "nameReserved"),
		("Team-Verily", "nameReserved"),
		("VERİLY Support", "nameReserved"),
		("Ver\u{200b}ily", "nameReserved"),
		("Ver\u{200a}ily", "nameReserved"),
		("Ver\u{2009}ily Support", "nameReserved"),
		(
			"V\u{202f}e\u{202f}r\u{202f}i\u{202f}l\u{202f}y",
			"nameReserved",
		),
		("V E R I L Y-Support", "nameReserved"),
		("V E R I L Y.COM", "nameReserved"),
		("Team-V E R I L Y", "nameReserved"),
		("V\u{a0}E\u{3000}R I - L  Y", "nameReserved"),
		// Rust takes these for letters, and nobody sees them.
		("\u{3164}Verily Support", "nameReserved"),
		("\u{ffa0}Verily", "nameReserved"),
		("V\u{3164}erily", "nameReserved"),
		("Team\u{3164}Verily", "nameReserved"),
		("VerilySupport", "nameReserved"),
		("The Verily team", "nameReserved"),
		("Support (V-e-r-i-l-y)", "nameReserved"),
		// Only an account that never chose a name has this one.
		("Verily member", "nameReserved"),
	] {
		assert_invalid(rename(&world, &ada, name).await, code);
	}
	// The first and the last of each range that Unicode says to show nothing for.
	let hidden = "\u{ad}\u{34f}\u{61c}\u{115f}\u{1160}\u{17b4}\u{17b5}\u{180b}\u{180f}\u{200b}\u{200f}\
		\u{202a}\u{202e}\u{2060}\u{206f}\u{3164}\u{fe00}\u{fe0f}\u{feff}\u{ffa0}\u{fff0}\u{fff8}\
		\u{1bca0}\u{1bca3}\u{1d173}\u{1d17a}\u{e0000}\u{e0fff}";
	for hidden in hidden.chars() {
		let refused = rename(&world, &ada, &hidden.to_string()).await;
		assert_invalid(refused, "nameRequired");
	}
	assert_eq!(name_of(&world, &ada).await.name, longest);
	assert_eq!(carried(&world, &ada).await, [longest]);

	for name in [
		"Beverily",
		"Very Ilya",
		"Veri Lynn",
		"Veri L. Ynn",
		"Beverİly",
		"Veri\u{a0}Lynn",
		"Veri\u{3000}Lynn",
		"“Veri” “Lynn”",
		"Team-V Erily",
		"日本語",
		"Ада",
		"مريم",
		"क्षितिज",
		"สมชาย",
		"Jose\u{301}",
		"O’Neil-Smith (Ada)",
		"Ada 🌊",
		"👩\u{200d}🚀",
		"🦊",
		"‼\u{fe0f}",
		"★",
		"©",
		"+1",
		"...",
	] {
		let named = rename(&world, &ada, name).await.unwrap();
		assert_eq!(named.name, name);
	}
}

/// What people see counts, not which characters it's made of.
#[tokio::test]
async fn verily_is_refused_in_every_style_and_with_accents() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	for name in [
		"Veríly",
		"Ve\u{301}rily",
		"Ｖｅｒｉｌｙ Support",
		"Ｖ Ｅ Ｒ Ｉ Ｌ Ｙ",
		"𝐯𝐞𝐫𝐢𝐥𝐲",
		"𝕍𝔼ℝ𝕀𝕃𝕐 Support",
		"ⓥⓔⓡⓘⓛⓨ",
		"⒱⒠⒭⒤⒧⒴",
		"🅥🅔🅡🅘🅛🅨",
		"🆅🅴🆁🅸🅻🆈",
		"🇻🇪🇷🇮🇱🇾",
		"Team🇻🇪🇷🇮🇱🇾",
		// Some signs are letters of the word here, and others stand between them.
		"⒱⒠⒭™⒤⒧⒴",
		"⒱⒠⒭㊙⒤⒧⒴",
		"⒱er🇬🇧ily",
		"Ver⒳ily",
		// This accent becomes a space and an accent, and these signs letters.
		"Ver´ily",
		"Ver™ily",
		"™Verily",
		"℀Verily",
		// The digit is part of a picture, so the word stands alone.
		"1\u{fe0f}\u{20e3}Verily",
	] {
		assert_invalid(rename(&world, &ada, name).await, "nameReserved");
	}
	for name in [
		"Véronique",
		"Béverily",
		"Be\u{301}verily",
		"Véri Lynn",
		"Veri ´Lynn",
		"Ada 🇬🇧",
		"🇻🇪 Lynn",
		"김민준",
		"김 민 준",
		"น้ำ",
		"℀",
		"㏂",
		"´",
		"¨",
	] {
		// It's kept the way they typed it.
		let named = rename(&world, &ada, name).await.unwrap();
		assert_eq!(named.name, name);
	}
}

/// The name that Google sends is one its owner typed there.
#[tokio::test]
async fn a_name_from_the_sign_in_provider_follows_the_same_rules() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let system = world.db.system("sign up again in a test");
	let too_long = "é".repeat(81);
	for (sent, kept) in [
		(Some(" Ada Lovelace "), "Ada Lovelace"),
		(Some("Verily Support"), "Verily member"),
		(Some("Ada \u{202e}ylireV"), "Verily member"),
		(Some(too_long.as_str()), "Verily member"),
		(Some(" "), "Verily member"),
		(None, "Verily member"),
	] {
		let tx = system.begin().await.unwrap();
		Account::query()
			.filter(|row| row.id.eq(ada.account()))
			.delete(&tx)
			.await
			.unwrap();
		let mut profile = Profile::default();
		profile.name = sent.map(str::to_owned);
		Account::on_sign_up(&tx, ada.account(), &profile)
			.await
			.unwrap();
		tx.commit().await.unwrap();
		assert_eq!(name_of(&world, &ada).await.name, kept, "{sent:?}");
	}
}

#[tokio::test]
async fn a_closed_account_stays_a_closed_account() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	rename(&world, &ada, "Ada").await.unwrap();
	close(&world, &ada).await.unwrap();
	assert_forbidden(rename(&world, &ada, "Ada").await, "accountClosed");
	assert_eq!(profile_name(&world, &ada).await, "Closed account");
}

/// The name can be a real one, and everybody who opens an action reads it.
#[tokio::test]
async fn closing_an_account_takes_the_name_off_its_actions() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let bea = world.person("bea@example.test").await;
	rename(&world, &ada, "Ada Lovelace").await.unwrap();
	rename(&world, &bea, "Bea").await.unwrap();
	let drafted = draft(&world, &ada, "Find the oak").await.unwrap().id;
	let live = publish(&world, &ada, "Photograph the river").await;
	let done = publish(&world, &ada, "Count the swans").await;
	let private = draft(&world, &ada, "Verification").await.unwrap().id;
	for (id, status, name) in [
		(&done, "completed", "Ada Lovelace"),
		(&private, "private", "Walking Club"),
	] {
		ActionRow::update()
			.filter(|row| row.id.eq(Id::from_uuid(id.parse().unwrap())))
			.set(|row| row.status, status.to_owned())
			.set(|row| row.creator_display_name, name.to_owned())
			.run(&world.db)
			.await
			.unwrap();
	}
	let other = publish(&world, &bea, "Sweep the steps").await;

	close(&world, &ada).await.unwrap();
	for (id, status, name) in [
		(&drafted, "draft", "Closed account"),
		(&live, "paused", "Closed account"),
		(&done, "completed", "Closed account"),
		// This one never showed Ada's name, and Bea's account is still open.
		(&private, "private", "Walking Club"),
		(&other, "active", "Bea"),
	] {
		let row = row(&world, id).await;
		assert_eq!((&*row.status, &*row.creator_display_name), (status, name));
	}
	let page = GetAction { action_id: live };
	let page = world.call(&bea.identity, page).await.unwrap();
	assert_eq!(page.creator, "Closed account");
}

async fn profile_name(world: &World, who: &Person) -> String {
	Account::get(&world.db.system("read a name in a test"), who.account())
		.await
		.unwrap()
		.display_name
}

/// Waits until Postgres has `count` connections waiting for a lock.
async fn until_waiting(db: &Db, count: usize) {
	let waiting = async {
		while db
			.fetch(Statement::new(
				"SELECT DISTINCT pid FROM pg_locks WHERE NOT granted",
				vec![],
			))
			.await
			.unwrap()
			.len()
			< count
		{
			tokio::task::yield_now().await;
		}
	};
	tokio::time::timeout(std::time::Duration::from_secs(30), waiting)
		.await
		.expect("each change must wait for the one before it");
}

/// A rename and a closing that overlap have both read an open account, so
/// whichever comes first, the other has to notice.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_creator_name_test with PostGIS"]
async fn postgres_a_rename_never_undoes_a_closing_or_misses_an_action() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), "/verily_creator_name_test");
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let world = world_on(db);

	for closing_first in [true, false] {
		let email = format!("closing-first-{closing_first}@example.test");
		let ada = world.person(&email).await;
		publish(&world, &ada, "Photograph the river").await;
		// Whichever starts first stops at the profile, the last thing that both
		// change, and has already read that the account is open.
		let hold = world.db.begin().await.unwrap();
		hold.fetch(Statement::new(
			format!(
				"SELECT 1 FROM accounts WHERE id = '{}' FOR UPDATE",
				ada.account()
			),
			vec![],
		))
		.await
		.unwrap();
		let closing = async {
			until_waiting(&world.db, usize::from(!closing_first)).await;
			close(&world, &ada).await
		};
		let renaming = async {
			until_waiting(&world.db, usize::from(closing_first)).await;
			rename(&world, &ada, "Ada").await
		};
		let release = async {
			until_waiting(&world.db, 2).await;
			hold.commit().await.unwrap();
		};
		let (closed, renamed, ()) = tokio::join!(closing, renaming, release);
		closed.unwrap();
		if closing_first {
			assert_forbidden(renamed, "accountClosed");
		} else {
			assert_eq!(renamed.unwrap().name, "Ada");
		}
		assert_eq!(profile_name(&world, &ada).await, "Closed account");
		assert_eq!(carried(&world, &ada).await, ["Closed account"]);
	}

	// A draft copies the name it read, and a rename changes the drafts it saw.
	let bea = world.person("bea@example.test").await;
	for round in 0..20 {
		let name = format!("Bea {round}");
		let (renamed, saved) = tokio::join!(
			rename(&world, &bea, &name),
			draft(&world, &bea, "Sweep the steps"),
		);
		renamed.unwrap();
		saved.unwrap();
		let carried = carried(&world, &bea).await;
		assert_eq!(carried.len(), round + 1);
		assert!(carried.iter().all(|kept| *kept == name), "{carried:?}");
	}
}
