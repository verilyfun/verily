//! What someone writes with a decision: an appeal, the answer to one, or the
//! note on proof or a report.
//!
//! The button that sends it can be pressed while the text can't be sent. The
//! press says why at the field and takes the focus there, so that a screen
//! reader says it once.

use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::remember_keyed;
use leptoskit::reactive::batch;

use crate::chrome;
use crate::follow::At;
use crate::follow::Follow;
use crate::l10n::use_l10n;
use crate::model::MAX_APPEAL_REASON_CHARS;
use crate::model::MAX_REVIEW_NOTE_CHARS;
use crate::model::TextProblem;
use crate::model::text_problem;

/// One such text, its field, and whether a press has said what's wrong with it.
#[derive(Clone, Copy)]
pub(crate) struct Written {
	text: RwSignal<String>,
	/// It goes with the form, when that's closed or left.
	told: RwSignal<bool>,
	follow: Follow,
	problem: fn(&str) -> Option<TextProblem>,
}

impl Written {
	/// The reason for an appeal. `key` tells its form from any other.
	pub(crate) fn appeal(key: &str, text: RwSignal<String>, follow: Follow) -> Self {
		Self::new(key, text, follow, |text| {
			text_problem(text, MAX_APPEAL_REASON_CHARS)
		})
	}

	/// What goes with a decision on proof, an appeal or a report. The buttons are
	/// off while it says nothing.
	pub(crate) fn note(key: &str, text: RwSignal<String>, follow: Follow) -> Self {
		Self::new(key, text, follow, |text| {
			text_problem(text, MAX_REVIEW_NOTE_CHARS)
				.filter(|problem| *problem != TextProblem::Empty)
		})
	}

	fn new(
		key: &str,
		text: RwSignal<String>,
		follow: Follow,
		problem: fn(&str) -> Option<TextProblem>,
	) -> Self {
		Self {
			text,
			told: remember_keyed(&(key, "told"), || false),
			follow,
			problem,
		}
	}

	/// The text itself, as it is kept.
	pub(crate) fn text(self) -> RwSignal<String> {
		self.text
	}

	/// Whether it's only spaces, or nothing.
	pub(crate) fn says_nothing(self) -> bool {
		self.text.get().trim().is_empty()
	}

	/// Whether it can be sent, for a press. If it can't, the field says why from
	/// now on, and gets the focus.
	pub(crate) fn sends(self) -> bool {
		let wrong = (self.problem)(&self.text.get_untracked()).is_some();
		if wrong {
			self.told.set(true);
			self.follow.to(At::Text);
		}
		!wrong
	}

	/// The text's field. `write` takes down each change, and `id` ties what's
	/// wrong to it.
	pub(crate) fn field(
		self,
		id: &str,
		label: &str,
		placeholder: &str,
		disabled: bool,
		write: impl Fn(&str) + Send + Sync + 'static,
	) -> Element {
		let l10n = use_l10n();
		let text = self.text.get();
		let wrong = (self.problem)(&text).filter(|_| self.told.get());
		let error = wrong.map(|problem| chrome::FieldError {
			id: format!("wrong-{id}"),
			text: match problem {
				TextProblem::Empty => l10n.me_appeal_reason_empty().to_owned(),
				TextProblem::TooLong { by } => {
					l10n.editor_text_too_long(i64::try_from(by).unwrap_or(i64::MAX))
				}
				TextProblem::Unsendable => l10n.text_unsendable().to_owned(),
			},
			// The focus goes to the field, which reads it out.
			alert: false,
		});
		chrome::LongField::builder()
			.label(label)
			.value(text)
			.placeholder(placeholder)
			.disabled(disabled)
			.error(error)
			.focus(self.follow.asks(At::Text))
			.on_change(move |next: &str| {
				// What was said goes once it's no longer what is wrong.
				let kind = |text: &str| (self.problem)(text).map(|p| std::mem::discriminant(&p));
				let before = kind(&self.text.get_untracked());
				// In one go, or a browser shows the new reason for a moment.
				batch(|| {
					write(next);
					if kind(next) != before {
						self.told.set(false);
					}
				});
			})
			.build()
	}
}
