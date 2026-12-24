//! What an AI draft leaves for its creator to check.
//!
//! The server screens and bounds these notes like every other drafted text.
//! They are only ever shown as plain text, and never saved with the action.

use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;

use crate::chrome;
use crate::l10n::L10n;
use crate::state::remember;
use crate::theme;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Drafted {
	assumptions: Vec<String>,
	safety: Vec<String>,
}

/// The notes of the draft that last filled the form.
#[derive(Clone, Copy)]
pub(super) struct Notes(RwSignal<Option<Drafted>>);

impl Notes {
	pub fn new(key: &str) -> Self {
		Self(remember(&format!("{key}.notes"), || None))
	}

	pub fn set(self, assumptions: Vec<String>, safety: Vec<String>) {
		self.0.set(Some(Drafted {
			assumptions,
			safety,
		}));
	}

	/// For a form that no longer holds the draft.
	pub fn clear(self) {
		self.0.set(None);
	}

	/// The guesses first, because a wrong one is a wrong action.
	pub fn card(self, l10n: &L10n) -> Option<Element> {
		let drafted = self.0.get()?;
		let part = |heading: &str, notes: Vec<String>| {
			(!notes.is_empty()).then(|| {
				View()
					.class(theme::STACK)
					.child(chrome::Label(heading))
					.children(notes.into_iter().map(chrome::Body).collect::<Vec<_>>())
			})
		};
		Some(chrome::Card(
			193,
			Fragment::new()
				.with(chrome::Title(l10n.editor_safety_heading()))
				.with(part(l10n.editor_draft_guesses(), drafted.assumptions))
				.with(part(l10n.editor_draft_safety(), drafted.safety))
				.with(chrome::Muted(l10n.editor_draft_no_reward())),
		))
	}
}

#[cfg(test)]
mod tests {
	use leptoskit_testing::Finder;

	use super::*;
	use crate::l10n::use_l10n;
	use crate::partner_test::button;
	use crate::partner_test::tester;

	#[test]
	fn a_draft_says_what_it_guessed_until_the_form_holds_something_else() {
		let mut ui = tester(|| {
			let notes = Notes::new("editor");
			View()
				.child(
					chrome::Quiet::builder()
						.label("draft")
						.on_press(move || {
							notes.set(vec!["The garden is open to everyone.".into()], Vec::new());
						})
						.build(),
				)
				.child(
					chrome::Quiet::builder()
						.label("template")
						.on_press(move || notes.clear())
						.build(),
				)
				.children(notes.card(&use_l10n()))
		});
		let l = L10n::new(&[]);
		let shown = |ui: &leptoskit_testing::WidgetTester, text: &str| {
			!ui.find_all(&Finder::text(text)).is_empty()
		};
		assert!(!shown(&ui, l.editor_safety_heading()));

		ui.tap(&button("draft")).unwrap();
		assert!(shown(&ui, l.editor_draft_guesses()));
		assert!(shown(&ui, "The garden is open to everyone."));
		assert!(shown(&ui, l.editor_draft_no_reward()));
		// Nothing to say about safety, so there's no empty heading.
		assert!(!shown(&ui, l.editor_draft_safety()));

		ui.tap(&button("template")).unwrap();
		assert!(!shown(&ui, "The garden is open to everyone."));
	}
}
