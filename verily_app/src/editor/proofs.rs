//! Which proofs an action asks for.

use leptoskit::native::Role;
use leptoskit::prelude::{Element, FocusRequest, Fragment, Get, Reveal, RwSignal, Set, View};
use leptoskit_skribble::WiredCheckbox;

use super::notice::answer;
use super::problems::{Problems, Spot};
use super::rules::Forms;
use crate::chrome;
use crate::l10n::{L10n, use_l10n};
use crate::model::ProofKind;
use crate::state::remember;
use crate::theme;

/// The most proofs that one action asks for.
const MOST: usize = 5;

fn all(l10n: &L10n) -> [(ProofKind, &'static str); 7] {
	[
		(ProofKind::Photo, l10n.do_proof_photo()),
		(ProofKind::Video, l10n.do_proof_video()),
		(ProofKind::Audio, l10n.do_proof_audio()),
		(ProofKind::Presence, l10n.do_proof_place()),
		(ProofKind::Movement, l10n.do_proof_motion()),
		(ProofKind::VenueCode, l10n.do_proof_venue_code()),
		(ProofKind::App, l10n.do_proof_app()),
	]
}

#[derive(Clone, Copy)]
pub(super) struct Proofs {
	chosen: RwSignal<Vec<ProofKind>>,
	/// The one that was pressed last, when it can't join the chosen ones.
	refused: RwSignal<Option<ProofKind>>,
	/// Scrolls to why it can't.
	reveal: Reveal,
	/// Moves the focus to the one that took the place of the others.
	switched: FocusRequest,
}

impl Proofs {
	pub fn new(key: &str) -> Self {
		Self {
			chosen: remember(&format!("{key}.proofs"), || vec![ProofKind::Photo]),
			refused: remember(&format!("{key}.proofs.refused"), || None),
			reveal: remember(&format!("{key}.proofs.reveal"), Reveal::new).get(),
			switched: remember(&format!("{key}.proofs.switched"), || FocusRequest::new()).get(),
		}
	}

	pub fn get(self) -> Vec<ProofKind> {
		self.chosen.get()
	}

	/// Shows the `proofs` of a stored action, a template or a draft. One
	/// without any leaves the choice as it is.
	pub fn load(self, proofs: Vec<ProofKind>) {
		if !proofs.is_empty() {
			self.chosen.set(proofs);
		}
		self.settle();
	}

	/// Drops what was said about a proof that can't join.
	pub fn settle(self) {
		self.refused.set(None);
	}

	/// Whether `kind` can only be asked for without the chosen ones: an App
	/// vouches for the whole action.
	fn excludes(self, kind: ProofKind) -> bool {
		let chosen = self.chosen.get();
		!chosen.is_empty() && (kind == ProofKind::App || chosen.contains(&ProofKind::App))
	}

	/// The choices, and right under them why the last one pressed can't join.
	/// Choosing also ends what `problems` say about the old ones. A form that's
	/// `fixed` can't change any more.
	pub fn choices(self, fixed: bool, rules: Forms, problems: Problems) -> Element {
		let l10n = use_l10n();
		let chosen = self.chosen.get();
		let choose = move |proofs| {
			rules.stay();
			self.chosen.set(proofs);
			self.settle();
			problems.clear_refused_proofs();
		};
		let toggle = move |kind| {
			let mut proofs = self.chosen.get();
			if let Some(position) = proofs.iter().position(|chosen| *chosen == kind) {
				proofs.remove(position);
			} else if self.excludes(kind) || proofs.len() >= MOST {
				self.refused.set(Some(kind));
				self.reveal.request();
				return;
			} else {
				proofs.push(kind);
			}
			choose(proofs);
		};
		let boxes = (240..).zip(all(&l10n)).map(|(seed, (kind, label))| {
			let choice = WiredCheckbox::builder()
				.label(label)
				.checked(chosen.contains(&kind))
				.theme(theme::PEN)
				.class("grow shrink basis-44 min-w-0")
				.seed(seed)
				.on_toggle(move |_| toggle(kind))
				.build();
			if chosen == [kind] {
				choice.focus_on(self.switched)
			} else {
				choice
			}
		});
		let group = View()
			.class("flex flex-row flex-wrap gap-x-3 gap-y-1")
			.role(Role::Group)
			.aria_label(l10n.editor_proof_heading())
			.children(boxes.collect::<Vec<_>>());
		let refused = all(&l10n)
			.into_iter()
			.find(|(kind, _)| !fixed && self.refused.get() == Some(*kind))
			.map(|(kind, name)| {
				if !self.excludes(kind) {
					return answer(l10n.editor_proof_max_reached(), self.reveal);
				}
				let switch = move || {
					choose(vec![kind]);
					self.switched.request();
				};
				let switch = chrome::Quiet(l10n.editor_proof_switch(name), switch, false, 247);
				answer(l10n.editor_proof_app_only(), self.reveal)
					.child(View().class(theme::ROW).child(switch))
			});
		View().class(theme::STACK).children(
			Fragment::new()
				.with(problems.choices(Spot::Proofs, group))
				// The room below keeps this apart from the first proof's fields.
				.with(refused.map(|refused| refused.class("pb-3"))),
		)
	}
}

#[cfg(test)]
mod tests {
	use leptoskit::native::Role;
	use leptoskit_testing::Finder;

	use crate::Route;
	use crate::editor::replace::tests::{
		DESCRIBE, DRAFT, LAKE, TEMPLATES, blank, describe, drafted, enter, tick,
	};
	use crate::editor::status::tests::{NEWER, PUBLISH, Screen, action, server_answers};
	use crate::model::{DraftInput, DraftStatus};
	use crate::ops::DraftActionFromPrompt;

	const PHOTO: &str = "Photo";
	const VENUE_CODE: &str = "Venue code";
	const APP: &str = "App confirms";
	const ALL: [&str; 7] = [
		PHOTO,
		"Video",
		"Audio",
		"Be there",
		"Phone motion",
		VENUE_CODE,
		APP,
	];
	const ALONE: &str = "“App confirms” has to be the only proof.";
	const FIVE: &str = "An action can ask for five proofs at most.";
	const USE_APP: &str = "Use “App confirms” instead";
	const USE_PHOTO: &str = "Use “Photo” instead";

	fn proof(name: &str) -> Finder {
		Finder::aria_role(Role::Checkbox, name)
	}

	fn ticked(screen: &Screen) -> Vec<&'static str> {
		let is_ticked = |name: &&str| {
			let proof = screen.ui.find(&proof(name)).unwrap();
			proof.props.aria().checked == Some(true.into())
		};
		ALL.into_iter().filter(is_ticked).collect()
	}

	/// A new action that asks for the `chosen` proofs.
	fn choosing(chosen: &[&str]) -> Screen {
		let mut screen = Screen::open(Route::NewAction);
		if !chosen.contains(&PHOTO) {
			tick(&mut screen, PHOTO);
		}
		for name in chosen.iter().filter(|name| **name != PHOTO) {
			tick(&mut screen, name);
		}
		assert_eq!(ticked(&screen), chosen);
		screen
	}

	fn value(screen: &Screen, label: &str) -> String {
		let field = Finder::aria_role(Role::TextBox, label);
		let field = screen.ui.find(&field).unwrap();
		field.props.value.clone().unwrap_or_default()
	}

	#[test]
	fn a_proof_that_cannot_join_the_others_says_why_right_under_them() {
		for (chosen, pressed, why, offers) in [
			(&[PHOTO][..], APP, ALONE, [1, 0]),
			(&ALL[..5], APP, ALONE, [1, 0]),
			(&[APP], PHOTO, ALONE, [0, 1]),
			(&ALL[..5], VENUE_CODE, FIVE, [0, 0]),
			(&ALL[1..6], PHOTO, FIVE, [0, 0]),
		] {
			let mut screen = choosing(chosen);
			assert!(screen.scrolls().is_empty());
			tick(&mut screen, pressed);
			assert_eq!(ticked(&screen), chosen, "{pressed}");
			assert_eq!(screen.shows(why), 1, "{pressed}");
			assert_eq!(screen.buttons(&[USE_APP, USE_PHOTO]), offers, "{pressed}");

			let frame = |role, name| {
				screen
					.ui
					.find(&Finder::aria_role(role, name))
					.unwrap()
					.frame
			};
			let (choices, said) = (frame(Role::Group, "Proof"), frame(Role::Alert, why));
			let gap = said.y - (choices.y + choices.height);
			assert!((0.0..=16.0).contains(&gap), "{pressed}: {gap}");

			// It can be below the screen, also when it's said again.
			let first = screen.scrolls();
			assert_eq!(first.len(), 1, "{pressed}");
			tick(&mut screen, pressed);
			assert!(screen.scrolls() > first, "{pressed}");
			assert_eq!(screen.shows(why), 1, "{pressed}");
		}
	}

	#[test]
	fn one_press_asks_for_that_proof_instead_and_nothing_written_is_lost() {
		const CHECK: &str = "What Verily should check";
		const NAME: &str = "What to call it";
		let focus = |screen: &Screen, name| {
			let proof = screen.ui.find(&proof(name)).unwrap();
			proof.props.focus_request
		};
		let mut screen = choosing(&[PHOTO, "Be there"]);
		enter(&mut screen, CHECK, "The river is visible.");
		tick(&mut screen, APP);
		screen.press(USE_APP);
		assert_eq!(ticked(&screen), [APP]);
		assert_eq!(screen.shows(ALONE), 0);
		// The button is gone, so the focus goes to what it ticked.
		let first = focus(&screen, APP);
		assert!(first.is_some());

		enter(&mut screen, NAME, "Walk with the club");
		tick(&mut screen, PHOTO);
		screen.press(USE_PHOTO);
		assert_eq!(ticked(&screen), [PHOTO]);
		assert!(focus(&screen, PHOTO) > first);
		assert_eq!(value(&screen, CHECK), "The river is visible.");
		tick(&mut screen, APP);
		screen.press(USE_APP);
		assert_eq!(value(&screen, NAME), "Walk with the club");
	}

	/// Each of these chooses the proofs anew, even when they stay the same.
	#[test]
	fn what_is_said_about_a_proof_goes_once_the_proofs_are_chosen_anew() {
		type Choose = fn(&mut Screen);
		let ways: [(&str, Choose); 4] = [
			("one more", |screen| tick(screen, "Video")),
			("one less", |screen| tick(screen, PHOTO)),
			("a template", |screen| {
				screen.press(TEMPLATES);
				screen.press(LAKE);
			}),
			("an AI draft", |screen| {
				describe(screen);
				server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk", None)));
				screen.press(DRAFT);
				screen.settle();
				assert_eq!(ticked(screen), [PHOTO]);
			}),
		];
		for (what, choose) in ways {
			let mut screen = blank();
			tick(&mut screen, APP);
			assert_eq!(screen.shows(ALONE), 1, "{what}");
			choose(&mut screen);
			assert_eq!(screen.shows(ALONE), 0, "{what}");
			assert_eq!(screen.buttons(&[USE_APP]), [0], "{what}");
		}

		let mut screen = Screen::editing(action(DraftStatus::Draft));
		tick(&mut screen, APP);
		screen.later(DraftInput {
			revision: Some(2),
			..action(DraftStatus::Draft)
		});
		assert_eq!([screen.shows(NEWER), screen.shows(ALONE)], [1, 0]);
	}

	#[test]
	fn a_form_that_can_no_longer_change_offers_no_other_proof() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		tick(&mut screen, APP);
		assert_eq!(screen.buttons(&[USE_APP]), [1]);
		screen.publish();
		assert_eq!(screen.buttons(&[PUBLISH, USE_APP]), [0, 0]);
		assert_eq!(screen.shows(ALONE), 0);
	}

	/// An AI draft can still arrive then, and choose the proofs.
	#[test]
	fn what_is_said_about_a_proof_goes_with_the_page() {
		let mut screen = blank();
		describe(&mut screen);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk", None)));
		screen.press(DRAFT);
		tick(&mut screen, APP);
		assert_eq!(screen.shows(ALONE), 1);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.back();
		assert_eq!(screen.buttons(&[DESCRIBE]), [1]);
		assert_eq!(screen.shows(ALONE), 0);
		screen.settle();
		assert_eq!(screen.title(), "Walk");
	}

	/// What the form says by itself is nothing its creator wrote.
	#[test]
	fn going_to_the_app_and_back_leaves_nothing_to_ask_about() {
		let mut screen = blank();
		tick(&mut screen, APP);
		screen.press(USE_APP);
		tick(&mut screen, PHOTO);
		screen.press(USE_PHOTO);
		screen.press(TEMPLATES);
		screen.press(LAKE);
		assert_eq!(screen.title(), LAKE);
	}
}
