//! What the editor says by its Save and Publish buttons.

use std::sync::Arc;

use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;

use crate::state::remember;

/// The last thing said, until something else is or it stops being true.
#[derive(Clone, Copy)]
pub(super) struct Notice(RwSignal<Said>);

#[derive(Clone, Default)]
struct Said {
	text: String,
	/// Whether it's still true, for what speaks of the form.
	holds: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Notice {
	pub fn new(key: &str) -> Self {
		Self(remember(&format!("{key}.notice"), Said::default))
	}

	/// Says `text`, or nothing when it's empty, whatever the form holds.
	pub fn set(self, text: String) {
		self.0.set(Said { text, holds: None });
	}

	/// Says `text` for as long as it `holds`. A save can say something on a later
	/// visit than the one that set it up, so `holds` may only read signals that
	/// outlive a visit, as those from [`remember`] do.
	pub fn set_while(
		self,
		text: impl Into<String>,
		holds: impl Fn() -> bool + Send + Sync + 'static,
	) {
		self.0.set(Said {
			text: text.into(),
			holds: Some(Arc::new(holds)),
		});
	}

	/// Drops what an edit has made untrue. Undoing the edit doesn't bring it
	/// back: the line is announced, so it would be read out again to somebody
	/// who is still typing.
	pub fn settle(self) {
		if self.0.get().holds.is_some_and(|holds| !holds()) {
			self.set(String::new());
		}
	}

	pub fn text(self) -> String {
		self.0.get().text
	}
}
