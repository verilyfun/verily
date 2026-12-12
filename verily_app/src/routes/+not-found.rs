//! Any URL no page claims.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::View;
use leptoskit::view;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::routes::Navigation;
use crate::routes::Route;

/// A lost page, and the way back to the catalogue.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let home = navigation.clone();
	view! {
		<chrome::Page>
			<View class="w-full max-w-md self-center flex flex-col gap-6 md:pt-16">
				{verily_ink::lockup(48.0, Some(l10n.app_title()))}
				<chrome::Heading text=l10n.action_not_found_title() body=l10n.error_not_found() />
				<View class="flex flex-row items-center gap-3">
					<View class="flex-1 min-w-0">
						<chrome::Primary
							label=l10n.navigation_find_actions()
							on_press=move || home.replace(Route::Do)
							seed=703
						/>
					</View>
					{sketches::arrow_back(56.0, 701)}
				</View>
			</View>
		</chrome::Page>
	}
}
