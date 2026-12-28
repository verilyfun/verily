//! What the editor says by its Save and Publish buttons.

use std::sync::Arc;

use leptoskit::prelude::Get;
use leptoskit::prelude::Reveal;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;

use crate::state::remember;

/// The last thing said, until something else is or it stops being true.
#[derive(Clone, Copy)]
pub(super) struct Notice {
	said: RwSignal<Said>,
	/// Scrolls to the ways out. They push down the button that was pressed, and
	/// can start below the screen.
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

	pub fn text(self) -> String {
		self.said.get().text
	}

	pub fn ways(self) -> &'static [Way] {
		self.said.get().ways
	}
}
