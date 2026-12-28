//! What publishing says to someone who never chose the name people will see.

use leptoskit::prelude::{Element, View};

use crate::chrome;
use crate::l10n::use_l10n;
use crate::ops::GetCreatorName;
use crate::routes::{Navigation, Route};
use crate::state::use_visit_query;

/// The name that stands in for theirs, and the way to choose one. The form
/// stays as it is, so they can come back and publish. Nothing for someone who
/// has a name, or while that isn't known.
pub(super) fn notice(navigation: &Navigation) -> Option<Element> {
	let l10n = use_l10n();
	let current = use_visit_query(GetCreatorName {}).data()?;
	if !current.placeholder {
		return None;
	}
	let navigation = navigation.clone();
	Some(
		View()
			.class("flex flex-col items-start gap-2")
			.child(chrome::Body(l10n.editor_unnamed(&current.name)))
			.child(chrome::Quiet(
				l10n.editor_unnamed_choose(),
				move || navigation.navigate(Route::Settings),
				false,
				240,
			)),
	)
}

#[cfg(test)]
mod tests {
	use leptoskit::query::use_query_client;

	use super::super::status::tests::{PUBLISH, Screen, action, times_sent};
	use super::*;
	use crate::model::{CreatorName, DraftStatus};
	use crate::ops::PublishAction;
	use crate::state::query_scope;

	const SHOWN: &str = "People will see that it's by “Verily member”.";
	const CHOOSE: &str = "Choose your name in Settings";
	const NOW: &str = "Publish now";

	fn known_as(screen: &mut Screen, name: &str) {
		let known = CreatorName {
			name: name.into(),
			placeholder: name == "Verily member",
		};
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<GetCreatorName>(),
				GetCreatorName {}.into(),
				known,
			);
		});
		screen.ui.pump();
	}

	#[test]
	fn publishing_without_a_name_says_so_and_leads_to_settings_and_back() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		known_as(&mut screen, "Verily member");
		assert_eq!(screen.shows(SHOWN), 0, "only when they're about to publish");
		screen.press(PUBLISH);
		assert_eq!((screen.shows(SHOWN), screen.buttons(&[NOW])), (1, vec![1]));

		screen.press(CHOOSE);
		assert_eq!(screen.navigation.current(), Route::Settings);
		known_as(&mut screen, "Ada");
		screen.navigation.back();
		screen.ui.pump();
		// The question is still open, and the notice has done its work.
		assert_eq!(screen.shows("Publish “Photograph the river”?"), 1);
		assert_eq!(
			(screen.shows(SHOWN), screen.buttons(&[CHOOSE])),
			(0, vec![0])
		);
	}

	#[test]
	fn a_missing_name_never_stops_anyone_from_publishing() {
		for known in [true, false] {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			if known {
				known_as(&mut screen, "Verily member");
			}
			screen.press(PUBLISH);
			assert_eq!(screen.shows(SHOWN), usize::from(known));
			let before = times_sent::<PublishAction>();
			screen.press(NOW);
			screen.settle();
			assert_eq!(times_sent::<PublishAction>(), before + 1);
		}
	}
}
