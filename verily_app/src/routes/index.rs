//! The front door, `/`: the mark, one promise, and what an action is made of.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Heading;
use leptoskit::prelude::View;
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
	chrome::Page::builder()
		.children(
			Fragment::new().with(
				View()
					.class(
						"w-full max-w-lg md:max-w-5xl self-center flex flex-col gap-6 md:gap-12 md:pt-8",
					)
					.child(
						View()
							.class("flex flex-col gap-6 md:flex-row md:items-center lg:gap-16")
							.child(
								View()
									.class("flex flex-col gap-5 md:flex-1 min-w-0")
									.child(verily_ink::lockup(48.0, Some(l10n.app_title())))
									.child(
										View()
											.class(theme::STACK)
											.child(chrome::Display(l10n.welcome_title()))
											.child(chrome::Body(l10n.welcome_body())),
									)
									.child(
										View()
											.class("w-full max-w-sm flex flex-col gap-3")
											.child(
												chrome::Primary::builder()
													.label(l10n.welcome_get_started())
													.on_press(move || start.replace(Route::Do))
													.seed(21)
													.build(),
											)
											.child(
												chrome::Quiet::builder()
													.label(l10n.welcome_have_account())
													.on_press(move || {
														returning.navigate(crate::SignIn::default())
													})
													.seed(23)
													.build()
													.class("w-full"),
											),
									),
							)
							.child(
								View()
									.class("self-center shrink-0")
									.child(sketches::escrow_jar(11)),
							),
					)
					.child(
						View()
							.class("flex flex-col gap-5")
							.child(Heading(2, l10n.welcome_promise_heading()).class(format!(
								"{} {}",
								theme::HEADLINE,
								theme::ink()
							)))
							.child(
								View()
									.class("flex flex-col gap-6 md:flex-row lg:gap-10")
									.child(Promise(
										1,
										l10n.welcome_promise_place_title(),
										l10n.welcome_promise_place_body(),
									))
									.child(Promise(
										2,
										l10n.welcome_promise_proof_title(),
										l10n.welcome_promise_proof_body(),
									))
									.child(Promise(
										3,
										l10n.welcome_promise_reward_title(),
										l10n.welcome_promise_reward_body(),
									)),
							),
					),
			),
		)
		.build()
}

/// One part of every action, with its number circled by hand.
#[component]
fn Promise(number: usize, title: impl Into<String>, body: impl Into<String>) -> Element {
	let title = title.into();
	View()
		.class("flex flex-row items-start gap-3 md:flex-1 md:flex-col md:items-stretch min-w-0")
		.child(sketches::step_number(number, 80 + number as i64))
		.child(
			View()
				.class("flex flex-col max-md:flex-1 min-w-0 gap-1")
				.child(Heading(3, title).class(format!("{} {}", theme::TITLE, theme::ink())))
				.child(chrome::Muted(body.into())),
		)
}
