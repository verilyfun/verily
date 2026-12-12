//! The front door, `/`: the mark, one promise, and what an action is made of.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::Heading;
use leptoskit::prelude::View;
use leptoskit::view;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::theme;

/// The welcome page.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let start = navigation.clone();
	let returning = navigation.clone();
	view! {
		<chrome::Page>
			<View class="w-full max-w-lg md:max-w-5xl self-center flex flex-col gap-6 md:gap-12 md:pt-8">
				<View class="flex flex-col gap-6 md:flex-row md:items-center lg:gap-16">
					<View class="flex flex-col gap-5 md:flex-1 min-w-0">
						{verily_ink::lockup(48.0, Some(l10n.app_title()))}
						<View class=theme::STACK>
							<chrome::Display text=l10n.welcome_title() />
							<chrome::Body text=l10n.welcome_body() />
						</View>
						<View class="w-full max-w-sm flex flex-col gap-3">
							<chrome::Primary
								label=l10n.welcome_get_started()
								on_press=move || start.replace(Route::Do)
								seed=21
							/>
							<chrome::Quiet
								label=l10n.welcome_have_account()
								on_press=move || returning.navigate(Route::SignIn)
								seed=23
							/>
						</View>
					</View>
					<View class="self-center shrink-0">
						{sketches::escrow_jar(11)}
					</View>
				</View>
				<View class="flex flex-col gap-5">
					<Heading aria_level=2 class=format!("{} {}", theme::HEADLINE, theme::ink())>
						{l10n.welcome_promise_heading()}
					</Heading>
					<View class="flex flex-col gap-6 md:flex-row lg:gap-10">
						<Promise
							number=1
							title=l10n.welcome_promise_place_title()
							body=l10n.welcome_promise_place_body()
						/>
						<Promise
							number=2
							title=l10n.welcome_promise_proof_title()
							body=l10n.welcome_promise_proof_body()
						/>
						<Promise
							number=3
							title=l10n.welcome_promise_reward_title()
							body=l10n.welcome_promise_reward_body()
						/>
					</View>
				</View>
			</View>
		</chrome::Page>
	}
}

/// One part of every action, with its number circled by hand.
#[component]
fn Promise(number: usize, title: impl Into<String>, body: impl Into<String>) -> Element {
	let title = title.into();
	view! {
		<View class="flex flex-row items-start gap-3 md:flex-1 md:flex-col md:items-stretch min-w-0">
			{sketches::step_number(number, 80 + number as i64)}
			<View class="flex flex-col max-md:flex-1 min-w-0 gap-1">
				<Heading aria_level=3 class=format!("{} {}", theme::TITLE, theme::ink())>
					{title}
				</Heading>
				<chrome::Muted text=body.into() />
			</View>
		</View>
	}
}
