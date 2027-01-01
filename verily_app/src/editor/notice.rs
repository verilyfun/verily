//! What the editor answers when a button is pressed.

use std::sync::Arc;

use leptoskit::native::Role;
use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::Reveal;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::ScrollAlign;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;

use crate::chrome;
use crate::state::remember;
use crate::theme;

/// Reads out `text` right under the button that was pressed. That can be below
/// the screen, so `reveal` scrolls to it.
pub(super) fn answer(text: impl Into<String>, reveal: Reveal) -> Element {
	View()
		.class(theme::STACK)
		.child(chrome::Body(text).role(Role::Alert))
		.reveal_on(reveal, ScrollAlign::Nearest)
}

/// The last thing said, until something else is or it stops being true.
#[derive(Clone, Copy)]
pub(super) struct Notice {
	said: RwSignal<Said>,
	/// Scrolls to what was said. By Save and Publish that's only when something
	/// pushes down the button that was pressed: the ways out, or how to fund a
	/// reward that was saved.
	pub reveal: Reveal,
}

#[derive(Clone, Default)]
struct Said {
	text: String,
	/// Whether it's still true, for what speaks of the form.
	holds: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
	/// Where it says to go.
	ways: &'static [Way],
}

/// What somebody can do about a draft that can't change any more, on another
/// page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
	/// End its reward, or take the money back.
	Reward,
	/// Post it again as a new action.
	Copy,
}

impl Way {
	/// Get the money out, and start over.
	pub const ANEW: &[Self] = &[Self::Reward, Self::Copy];
}

impl Notice {
	pub fn new(key: &str) -> Self {
		Self {
			said: remember(&format!("{key}.notice"), Said::default),
			reveal: remember(&format!("{key}.notice.reveal"), Reveal::new).get(),
		}
	}

	/// Says `text`, or nothing when it's empty, whatever the form holds.
	pub fn set(self, text: String) {
		self.set_with(text, &[]);
	}

	/// Says `text`, with a button for each of the `ways` it speaks of.
	pub fn set_with(self, text: String, ways: &'static [Way]) {
		self.said.set(Said {
			text,
			holds: None,
			ways,
		});
		if !ways.is_empty() {
			self.reveal.request();
		}
	}

	/// Says `text` for as long as it `holds`. A save can say something on a later
	/// visit than the one that set it up, so `holds` may only read signals that
	/// outlive a visit, as those from [`remember`] do.
	pub fn set_while(
		self,
		text: impl Into<String>,
		holds: impl Fn() -> bool + Send + Sync + 'static,
	) {
		self.said.set(Said {
			text: text.into(),
			holds: Some(Arc::new(holds)),
			ways: &[],
		});
	}

	/// Drops what an edit has made untrue. Undoing the edit doesn't bring it
	/// back: the line is announced, so it would be read out again to somebody
	/// who is still typing.
	pub fn settle(self) {
		if self.said.get().holds.is_some_and(|holds| !holds()) {
			self.set(String::new());
		}
	}

	/// What was said, for right under the button that was pressed.
	pub fn answer(self) -> Option<Element> {
		let text = self.text();
		(!text.is_empty()).then(|| answer(text, self.reveal))
	}

	pub fn text(self) -> String {
		self.said.get().text
	}

	pub fn ways(self) -> &'static [Way] {
		self.said.get().ways
	}
}

#[cfg(test)]
mod tests {
	use leptoskit::native::Role;
	use leptoskit::rpc::FnError;
	use leptoskit_testing::Finder;

	use crate::Route;
	use crate::editor::replace::tests::{
		DESCRIBE, DRAFT, FAILED, LAKE, READY, TEMPLATES, TOO_SHORT, blank, describe, drafted, enter,
	};
	use crate::editor::status::tests::{NEWER, SAVE, Screen, elsewhere, server_answers};
	use crate::l10n::L10n;
	use crate::model::{DraftSaved, DraftStatus};
	use crate::ops::{DraftActionFromPrompt, SaveAction};
	use crate::partner_test::button;

	const UNAVAILABLE: &str = "Drafting isn’t available right now. Start from a template instead.";

	/// Asserts that the form reads out `text`, once and right under `asker`.
	fn answers_under(screen: &Screen, asker: &str, text: &str) {
		assert_eq!(screen.shows(text), 1, "{text}");
		let said = Finder::aria_role(Role::Alert, text);
		let said = screen.ui.find(&said).unwrap().frame;
		let asker = screen.ui.find(&button(asker)).unwrap().frame;
		assert!(said.y > asker.y, "{text}");
		assert!(said.y <= asker.y + asker.height + 16.0, "{text}");
	}

	fn no_draft(code: &str) {
		server_answers::<DraftActionFromPrompt>(Err(FnError::Server(code.into())));
	}

	#[test]
	fn drafting_answers_right_under_its_button() {
		let mut screen = blank();
		screen.press(DESCRIBE);
		enter(&mut screen, DESCRIBE, "Walk");
		screen.press(DRAFT);
		answers_under(&screen, DRAFT, TOO_SHORT);
		let mut scrolls = screen.scrolls();
		assert_eq!(scrolls.len(), 1);

		enter(&mut screen, DESCRIBE, "Walk around a park near you");
		for (code, text) in [("draftingUnavailable", UNAVAILABLE), ("offline", FAILED)] {
			no_draft(code);
			screen.press(DRAFT);
			// The last answer is over once it's asked again.
			assert_eq!(screen.shows(UNAVAILABLE), 0);
			screen.settle();
			answers_under(&screen, DRAFT, text);
			assert!(screen.scrolls() > scrolls);
			scrolls = screen.scrolls();
		}

		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press(DRAFT);
		screen.settle();
		assert_eq!(screen.shows(FAILED), 0);
		answers_under(&screen, DRAFT, READY);
		assert!(screen.scrolls() > scrolls);
	}

	/// The list of templates closes, so that's said under what opens it.
	#[test]
	fn a_template_answers_right_under_the_button_that_opens_the_list() {
		let mut screen = blank();
		screen.press(TEMPLATES);
		screen.press(LAKE);
		assert_eq!(screen.buttons(&[LAKE]), [0]);
		answers_under(&screen, TEMPLATES, READY);
		assert_eq!(screen.scrolls().len(), 1);

		// It's over with a look at another way to start, and with a save.
		screen.press(DESCRIBE);
		assert_eq!(screen.shows(READY), 0);
		screen.press(TEMPLATES);
		screen.press(LAKE);
		assert_eq!(screen.shows(READY), 1);
		screen.press(SAVE);
		assert_eq!(screen.shows(READY), 0);
	}

	#[test]
	fn an_answer_about_a_draft_does_not_move_the_page_under_somebody_who_types() {
		let mut screen = blank();
		describe(&mut screen);
		no_draft("offline");
		screen.press(DRAFT);
		screen.type_title("Film the river");
		screen.settle();
		answers_under(&screen, DRAFT, FAILED);
		assert!(screen.scrolls().is_empty());
	}

	/// A draft that arrives fills the form at once then, because it replaces none
	/// of these.
	#[test]
	fn a_draft_does_not_move_the_page_under_somebody_who_types_beside_it() {
		type Write = fn(&mut Screen, &L10n);
		let writes: [(&str, Write); 4] = [
			("reward", |screen, l10n| {
				enter(screen, l10n.editor_reward_amount_label(), "5");
			}),
			("places", |screen, l10n| {
				enter(screen, l10n.editor_max_completions_label(), "20");
			}),
			("date", |screen, l10n| screen.press(l10n.editor_date_week())),
			("description", |screen, _| {
				enter(screen, DESCRIBE, "Walk around a park near you twice");
			}),
		];
		let l10n = L10n::new(&[]);
		for (what, write) in writes {
			for (answer, says) in [
				(Ok(drafted("Walk around the park", None)), READY),
				(Err(FnError::Server("offline".into())), FAILED),
			] {
				let mut screen = blank();
				describe(&mut screen);
				server_answers::<DraftActionFromPrompt>(answer);
				screen.press(DRAFT);
				write(&mut screen, &l10n);
				let scrolls = screen.scrolls();
				screen.settle();
				answers_under(&screen, DRAFT, says);
				assert_eq!(screen.scrolls(), scrolls, "{what}");
			}
		}
	}

	/// Its creator can close the field, leave the page, and even save the action
	/// and open it from the list, where nothing else offers to fill it.
	#[test]
	fn an_answer_about_a_draft_waits_for_its_creator() {
		let mut screen = blank();
		describe(&mut screen);
		no_draft("offline");
		screen.press(DRAFT);
		screen.press(DESCRIBE);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.settle();
		screen.back();
		answers_under(&screen, TEMPLATES, FAILED);

		screen.press(DESCRIBE);
		screen.type_title("Film the river");
		no_draft("offline");
		screen.press(DRAFT);
		screen.press("Replace it");
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 1,
		}));
		enter(&mut screen, "Where the action happens", "Any bridge");
		enter(
			&mut screen,
			"What Verily should check",
			"The river is visible.",
		);
		screen.press(SAVE);
		assert_eq!(screen.shows(FAILED), 0);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.settle();
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.title(), "Film the river");
		answers_under(&screen, DRAFT, FAILED);

		// It says nothing about the newer version. The description stays.
		screen.later(elsewhere(DraftStatus::Draft));
		assert_eq!([screen.shows(NEWER), screen.shows(FAILED)], [1, 0]);
		assert_eq!(screen.buttons(&[DESCRIBE, TEMPLATES]), [1, 1]);
	}
}
