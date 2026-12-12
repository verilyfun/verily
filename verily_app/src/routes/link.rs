//! Partner account-link consent screen, `/link`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::view;
use leptoskit_skribble::WiredDivider;
use reactive_graph::effect::ImmediateEffect;
use reactive_graph::traits::GetUntracked;
use reactive_graph::traits::Track;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::ops::ApproveAppLink;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::routes::apps::index::code_text;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// Consent to issue a partner code. Only the partner can exchange it for a link.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let app_slug = remember("link.app_slug", String::new);
	let redirect_uri = remember("link.redirect_uri", String::new);
	let state_token = remember("link.state", String::new);
	let declined = remember("link.declined", || false);
	let approve = mutation("link.approve", mutation_scope::<ApproveAppLink>());
	let clear_fields = move || {
		app_slug.set(String::new());
		redirect_uri.set(String::new());
		state_token.set(String::new());
	};

	// Keep the observer through redraws, but detach even an in-flight result
	// when the request changes or the router leaves (including system Back).
	let visit = remember("link.visit", || None::<ImmediateEffect>);
	if visit.get_untracked().is_none() {
		let navigation = navigation.clone();
		visit.set(Some(ImmediateEffect::new_isomorphic(move || {
			approve.reset();
			declined.set(false);
			if navigation.current() == Route::Link {
				app_slug.track();
				redirect_uri.track();
				state_token.track();
			} else {
				clear_fields();
				visit.set(None);
			}
		})));
	}
	let pending = approve.is_pending();
	let exchange = move || approve.data().filter(|e| !e.code.trim().is_empty());
	let invalid = approve.is_error() || (approve.is_success() && exchange().is_none());
	let terminal = move || declined.get() || exchange().is_some();
	let can_decide =
		move || visit.get_untracked().is_some() && !approve.is_pending() && !terminal();
	let slug = app_slug.get();
	let redirect = redirect_uri.get();
	let state = state_token.get();
	let display_app = if slug.trim().is_empty() {
		l10n.action_app_unnamed().to_owned()
	} else {
		slug.clone()
	};
	let ready = !slug.trim().is_empty() && !redirect.trim().is_empty();
	let show_instructions = !ready && !terminal();
	let back_button = || {
		let back = navigation.clone();
		view! {
			<chrome::Quiet
				label=l10n.verify_request_back_to_verily()
				on_press=move || back.replace(Route::Do)
				seed=867
			/>
		}
	};

	view! {
		<chrome::Page>
			<View class="w-full max-w-xl self-center flex flex-col gap-4">
				<View class="gap-1">
					<chrome::Heading text=l10n.app_link_header_title() />
					{sketches::underline(112.0, 849, Role::Review.tone())}
					{show_instructions.then(|| view! {
						<View class=theme::STACK>
							<chrome::Body text=l10n.app_link_instructions() />
							{back_button()}
						</View>
					})}
				</View>
				{if let Some(exchange) = exchange() {
					view! {
						<chrome::Card seed=859>
							<chrome::Title text=l10n.action_link_code_title(&exchange.app_name) />
							{code_text(exchange.code)}
							<chrome::Body text=l10n.action_link_code_body(&exchange.app_name) />
						</chrome::Card>
					}
				} else if declined.get() {
					view! {
						<chrome::Card seed=861>
							<chrome::Title text=l10n.app_link_declined_title() />
							<chrome::Body text=l10n.app_link_declined_body(&display_app) />
						</chrome::Card>
					}
				} else {
					view! {
						<View class="gap-4">
							<View class=theme::STACK>
								<chrome::Field
									label=l10n.app_link_slug_label()
									placeholder=l10n.app_link_slug_hint()
									value=slug.clone()
									disabled=pending
									on_change=move |next| {
										if can_decide() {
											app_slug.set(next.trim().to_owned());
										}
									}
									seed=853
								/>
								<chrome::Field
									label=l10n.apps_redirect_label()
									placeholder=l10n.apps_redirect_hint()
									value=redirect.clone()
									disabled=pending
									on_change=move |next| {
										if can_decide() {
											redirect_uri.set(next.trim().to_owned());
										}
									}
									seed=855
								/>
							</View>
							{ready.then(|| view! {
								<chrome::RoleCard role=Role::Review seed=851>
									<chrome::Label text=l10n.app_link_destination() />
									<Text
										class=format!("w-full min-w-0 text-sm leading-[1.45] {} {}", theme::NUMERAL, theme::ink())
										aria_label=redirect.clone()
									>
										{destination_preview(redirect.trim())}
									</Text>
									<chrome::Body text=l10n.app_link_how(&display_app) />
									<WiredDivider seed=852 theme=theme::PEN />
									<chrome::Title text=l10n.verify_request_shared_heading(&display_app) />
									<chrome::Body text=l10n.app_link_shares_subject(&display_app) />
									<chrome::Body text=l10n.app_link_shares_nothing_else() />
								</chrome::RoleCard>
							})}
							{invalid.then(|| view! {
								<chrome::Card seed=857>
									<chrome::Title text=l10n.app_link_invalid_title() />
									<chrome::Body text=l10n.app_link_invalid_body() />
								</chrome::Card>
							})}
							{ready.then(|| view! {
								<View class=theme::STACK>
									<chrome::Primary
										label=l10n.app_link_approve(&display_app)
										disabled=pending
											|| slug.trim().is_empty()
											|| redirect.trim().is_empty()
										on_press=move || {
											// A prefill may have changed since this button was drawn.
											if !can_decide()
												|| app_slug.get() != slug
												|| redirect_uri.get() != redirect
												|| state_token.get() != state
											{
												return;
											}
											approve.mutate(ApproveAppLink {
												app_slug: slug.trim().to_owned(),
												redirect_uri: redirect.trim().to_owned(),
												state: (!state.trim().is_empty()).then(|| state.clone()),
											});
										}
										seed=863
									/>
									<chrome::Quiet
										label=l10n.app_link_decline()
										disabled=pending
										on_press=move || {
											if can_decide() {
												declined.set(true);
											}
										}
										seed=865
									/>
								</View>
							})}
						</View>
					}
				}}
				{terminal().then(|| view! {
					<chrome::Quiet
						label=l10n.editor_start_over()
						on_press=move || {
							if terminal() {
								clear_fields();
							}
						}
						seed=869
					/>
				})}
				{(!show_instructions).then(back_button)}
			</View>
		</chrome::Page>
	}
}

// Allow even an unbroken path to wrap. The field and the approval keep the exact URI.
fn destination_preview(address: &str) -> String {
	let mut preview = String::with_capacity(address.len());
	for (index, ch) in address.chars().enumerate() {
		if index > 0 && index.is_multiple_of(16) {
			preview.push('\u{200b}');
		}
		preview.push(ch);
	}
	preview
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::AppLinkExchangeView;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::MutationScope;
	use leptoskit::rpc::FnError;
	use leptoskit_testing::{Finder, WidgetTester};
	use reactive_graph::owner::Owner;

	#[test]
	fn consent_survives_redraws_but_never_follows_a_new_request() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = crate::Shared::new();
			shared.provide();
			let slug = remember("link.app_slug", || "first".to_owned());
			let redirect = remember("link.redirect_uri", || "first://callback".to_owned());
			let state = remember("link.state", || "original".to_owned());
			let scope = MutationScope::new(|input: ApproveAppLink| async move {
				Ok::<_, FnError>(AppLinkExchangeView {
					app_name: input.app_slug,
					redirect_uri: input.redirect_uri,
					state: input.state,
					code: "single-use-code".into(),
				})
			});
			let approve = mutation("link.approve", scope);
			let navigation = Navigation::new(Route::Do);
			navigation.navigate(Route::Link);
			let router = navigation.clone();
			let render = Owner::new();
			let mut tester = WidgetTester::new(
				move || render.with_cleanup(|| crate::route(&shared, &router)),
				480.0,
				1600.0,
			)
			.unwrap();
			let button = |name: &str| Finder::aria_role(AriaRole::Button, name);
			tester.tap(&button("Link first")).unwrap();
			assert!(approve.is_pending());
			assert!(tester.tap(&button("Don't link")).is_err());
			crate::test_runtime::settle();
			tester.pump();
			assert!(tester.tree().contains("single-use-code"));

			slug.set("second".into());
			tester.pump();
			assert!(!tester.tree().contains("single-use-code"));
			tester.tap(&button("Don't link")).unwrap();
			tester.pump();
			tester.tap(&button("Start over")).unwrap();
			assert!(slug.get().is_empty() && redirect.get().is_empty() && state.get().is_empty());

			slug.set("third".into());
			redirect.set("third://callback".into());
			tester.pump();
			tester.tap(&button("Link third")).unwrap();
			assert!(navigation.back());
			slug.set("fourth".into());
			navigation.navigate(Route::Link);
			crate::test_runtime::settle();
			tester.pump();
			assert!(approve.is_idle());
			assert_eq!(slug.get(), "fourth");
			assert!(redirect.get().is_empty());
			assert!(!tester.tree().contains("single-use-code"));
		});
	}
}
