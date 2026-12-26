//! Route, token, capture, and publish invariants the screens rely on.

#[path = "../src/test_runtime.rs"]
mod test_runtime;

use leptoskit::native::Frame;
use leptoskit::native::Role;
use leptoskit::prelude::Tailwind;
use leptoskit::rpc::Kind;
use leptoskit::rpc::Operation;
use leptoskit::rpc::client::query_scope;
use leptoskit_router::NotFound;
use leptoskit_router::Routable;
use leptoskit_testing::Finder;
use leptoskit_testing::WidgetTester;
use verily_app::Route;
use verily_app::model::ActionFilter;
use verily_app::model::EvidenceSource;
use verily_app::model::ProofKind;
use verily_app::model::PublishOutcome;
use verily_app::model::WalletChallenge;
use verily_app::model::WalletLink;
use verily_app::ops::AppProofStatus;
use verily_app::ops::BeginAttempt;
use verily_app::ops::ListAvailableActions;

#[test]
fn catalogue_and_attempts_use_the_signed_in_app_client() {
	assert_eq!(ListAvailableActions::NAME, "list_available_actions");
	assert_eq!(ListAvailableActions::KIND, Kind::Query);
	assert_eq!(ListAvailableActions::SERVICE, None);
	assert_eq!(BeginAttempt::KIND, Kind::Mutation);
	assert_eq!(BeginAttempt::SERVICE, None);
	assert_eq!(AppProofStatus::SERVICE, None);
	assert_eq!(verily_app::ops::RequestAppVerification::SERVICE, None);
	assert_eq!(verily_app::ops::DescribeAppLink::SERVICE, None);
	assert_eq!(verily_app::ops::DecideAppLink::SERVICE, None);
	assert_eq!(verily_app::ops::AcceptVerificationRequest::SERVICE, None);
	assert_eq!(verily_app::ops::DeclineVerificationRequest::SERVICE, None);
	assert_eq!(verily_app::ops::FinishVerificationRequest::SERVICE, None);
	assert_eq!(verily_app::ops::RotateAppWebhookSecret::SERVICE, None);
	assert_eq!(verily_app::ops::RemoveAppRedirectUri::SERVICE, None);
	let _ = ListAvailableActions {
		filter: ActionFilter::Nearby,
		latitude: None,
		longitude: None,
	};
}

#[test]
fn live_proof_never_comes_from_a_library() {
	for kind in [
		ProofKind::Photo,
		ProofKind::Video,
		ProofKind::Audio,
		ProofKind::Presence,
		ProofKind::Movement,
		ProofKind::VenueCode,
		ProofKind::Note,
		ProofKind::App,
	] {
		assert_eq!(
			verily_app::model::evidence_source(kind),
			EvidenceSource::LivePlugin
		);
	}
	assert!(ProofKind::Photo.needs_live_capture());
	assert!(!ProofKind::Note.needs_live_capture());
}

#[test]
fn an_unfunded_publish_is_not_live() {
	let outcome = |published, rewarded, funded| PublishOutcome {
		published,
		rewarded,
		funded,
	};
	assert!(!outcome(true, true, false).is_live());
	assert!(outcome(true, true, true).is_live());
	assert!(outcome(true, false, false).is_live());
	assert!(!outcome(false, false, false).is_live());
	assert!(!outcome(false, true, true).is_live());
}

#[test]
fn the_wallet_record_has_no_address() {
	let json = serde_json::to_value(WalletLink { linked: true }).expect("json");
	let object = json.as_object().expect("object");
	assert!(object.contains_key("linked"));
	assert!(!object.contains_key("address"));
	assert!(!object.contains_key("secret"));
	assert!(!object.contains_key("token"));
}

#[test]
fn the_wallet_challenge_is_the_text_to_sign() {
	let json = serde_json::to_value(WalletChallenge {
		message: "Verily payout wallet\nAddress: abc\nNonce: n\n".into(),
	})
	.expect("json");
	let object = json.as_object().expect("object");
	assert!(object.contains_key("message"));
	assert!(!object.contains_key("address"));
	assert!(!object.contains_key("signature"));
	assert!(!object.contains_key("secret"));
}

fn routes() -> [Route; 19] {
	[
		Route::Index,
		Route::SignIn(verily_app::SignIn::default()),
		Route::Consent(verily_app::Consent {
			request: vec!["opaque".into()],
		}),
		Route::Do,
		Route::Action(verily_app::Action {
			action: "plant-a-tree".into(),
		}),
		Route::Capture(verily_app::Capture {
			attempt: "attempt-1".into(),
			requirement: "photo".into(),
		}),
		Route::Create,
		Route::NewAction,
		Route::EditAction(verily_app::EditAction {
			action: "plant-a-tree".into(),
		}),
		Route::CopyAction(verily_app::CopyAction {
			action: "plant-a-tree".into(),
		}),
		Route::Me,
		Route::Reviews,
		Route::Appeals,
		Route::Apps,
		Route::AppDetail(verily_app::AppDetail {
			app: "run-club".into(),
		}),
		Route::VerifyRequest(verily_app::VerifyRequest {
			request: "req-1".into(),
		}),
		Route::Link(verily_app::Link::default()),
		Route::Settings,
		Route::NotFound(NotFound {
			path: vec!["missing-page".into()],
		}),
	]
}

#[test]
fn routes_round_trip() {
	for route in routes() {
		let parsed = Route::parse(route.href().as_str()).expect("href parses");
		assert_eq!(parsed, route);
	}
}

fn assert_visible_target(
	tester: &WidgetTester,
	role: Role,
	name: &str,
	width: f32,
	height: f32,
) -> Frame {
	let frame = tester.find(&Finder::aria_role(role, name)).unwrap().frame;
	assert!(
		frame.width >= 44.0
			&& frame.height >= 44.0
			&& frame.x >= 0.0
			&& frame.x + frame.width <= width
			&& frame.y >= 0.0
			&& frame.y + frame.height <= height,
		"{name} needs a visible 44px target at {width}x{height}: {frame:?}"
	);
	frame
}

#[test]
fn every_screen_lays_out_at_phone_and_desktop_sizes() {
	test_runtime::install();
	for route in routes() {
		let owner = leptoskit::reactive::Owner::new();
		owner.with(|| {
			let navigation = verily_app::Navigation::new(route.clone());
			let shared = verily_app::Shared::new();
			if let Route::Capture(route) = &route {
				shared.provide();
				leptoskit::query::use_query_client().set_query_data(
					&query_scope::<AppProofStatus>(),
					AppProofStatus {
						attempt_id: route.attempt.clone(),
						requirement_id: route.requirement.clone(),
					}
					.into(),
					None,
				);
			}
			let screen = verily_app::route(&shared, &navigation);
			assert!(!screen.children.is_empty(), "{route:?} has no content");
			let mut tester = WidgetTester::new(move || screen.clone(), 320.0, 640.0).unwrap();
			for (width, height, desktop) in [(320.0, 640.0, false), (1280.0, 850.0, true)] {
				tester.resize(width, height).unwrap();
				let surface = tester.surface();
				let frame = surface.frame(surface.root().unwrap()).unwrap();
				assert!(
					frame.width > 0.0 && frame.height > 0.0,
					"{route:?} at {width}x{height}: {frame:?}"
				);

				match route {
					Route::NotFound(_) => {
						let button = assert_visible_target(
							&tester,
							Role::Button,
							"Find actions",
							width,
							height,
						);
						if desktop {
							let heading = tester
								.find(&Finder::aria_role(Role::Heading, "This action isn't here"))
								.unwrap()
								.frame;
							assert!(
								button.width <= width / 2.0
									&& (button.x - heading.x).abs() <= 1.0
									&& button.y >= heading.y + heading.height,
								"recovery target should fit below its heading in the desktop column: \
								 button {button:?}, heading {heading:?}"
							);
						}
					}
					Route::Index => {
						assert_visible_target(&tester, Role::Button, "Get started", width, height);
					}
					Route::SignIn(_) => {
						assert_visible_target(&tester, Role::TextBox, "Email", width, height);
					}
					Route::Do => {
						for label in ["Do", "Create", "Me"] {
							assert_visible_target(&tester, Role::Button, label, width, height);
						}
					}
					_ => {}
				}
			}
		});
	}
}

#[test]
fn nothing_shows_before_the_session_answers() {
	test_runtime::install();
	let owner = leptoskit::reactive::Owner::new();
	owner.with(|| {
		let navigation = verily_app::Navigation::new(Route::Me);
		let gated = verily_app::App::builder()
			.navigation(navigation.clone())
			.build();
		let open = verily_app::route(&verily_app::Shared::new(), &navigation);
		assert!(!gated.children.is_empty());
		assert_ne!(
			format!("{gated:?}"),
			format!("{open:?}"),
			"the gate shows the checking page, not the screen"
		);
	});
}

#[test]
fn screen_classes_parse() {
	for classes in verily_app::theme::class_sheet() {
		Tailwind::parse(&classes).unwrap_or_else(|error| {
			panic!("{classes} failed to parse: {error}");
		});
	}
}
