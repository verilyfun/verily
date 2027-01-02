//! What a connected agent is told about running Verily for someone.
//!
//! `docs/mcp.md` tells people the same things. The example here is checked by
//! a test against the rules the app's own editor uses.

use leptoskit_mcp::Guide;

use super::Access;

/// A complete paid action, as `propose_new_action` takes it.
pub(super) const EXAMPLE: &str = r#"{
  "publish": true,
  "draft": {
    "title": "Clean up the canal path",
    "summary": "Fill one bag with litter from the path between the two bridges, then put it in the bin by the lock.",
    "place_name": "Canal path, Lock 7",
    "latitude": 51.5362,
    "longitude": -0.1033,
    "radius_meters": 300,
    "reward_amount": "2.5",
    "proofs": ["presence", "photo"],
    "proof_rules": [
      {
        "kind": "presence",
        "title": "Be on the path",
        "instructions": "Share your location while you are there.",
        "check": { "type": "standard" }
      },
      {
        "kind": "photo",
        "title": "Your full bag",
        "instructions": "Photograph the full bag beside the bin at the lock.",
        "check": {
          "type": "media",
          "prompt": "Accept only if a full litter bag is visible next to a public bin outdoors.",
          "local_check": null
        }
      }
    ],
    "schedule": {
      "recurrence": "once",
      "time_zone": "Europe/London",
      "opens_at": null,
      "closes_at": "ENDS_AT",
      "max_verified_completions": 20,
      "max_payouts": 20,
      "max_wins_per_account": 1,
      "expires_at": "ENDS_AT",
      "refund_delay_days": 3
    }
  }
}"#;

const RULES: &str = "\
Verily lets someone post a real-world action with a place, a proof and an optional reward. \
Other people do it, prove it live on their phone, and are paid once the proof is verified.

You can prepare anything here. You can't make it happen. Every change waits until the person \
confirms it on their own phone, and nothing changes before that. You can't confirm a request, \
and you must never ask for the person's password, codes or recovery phrase to get around it.";

const CREATE: &str = "\
1. Find out what they want done, where, how someone would prove it, whether it pays, how many \
people can be paid, and when it ends. Don't invent a place, an amount or a date: ask.
2. Call `list_templates` and start from the closest one, or write a draft from scratch.
3. Get the coordinates right. They decide who is close enough to take part. Use the exact spot \
the person gave you or a map lookup they agreed with, never a guess from a city name.
4. Call `check_action`. It tells you what to fix without bothering the person.
5. Call `propose_new_action` with `publish` true to put it live once confirmed, or false to \
save a draft. People can start it from `schedule.opens_at`, or right away without one. An action with a reward is always saved as a draft first. Send every field of \
`schedule`, also when nothing is paid: the person can only confirm terms they can read.
6. Show the person the QR code, or the link if you can't show an image. They scan it with their \
phone, read exactly what you prepared, and confirm or decline.
7. Call `get_my_request` when they say they're done. Don't poll faster than every 30 seconds.
8. If the outcome is `needs_funding`, the action is saved but not live. The person funds the \
reward from their own wallet. You can't do that step. It works in a browser that has a Solana \
wallet, and in Verily on an Android phone with a Solana wallet app. Funding doesn't publish it. \
Once it is funded they publish it there, or you call `propose_publish` and they confirm that on \
their phone too.";

const PROOF: &str = "\
Pick the smallest set of proofs that would convince a stranger, at most five, each a different \
kind. Give every proof one entry in `proof_rules` with the same `kind`.

- `presence`: the phone's location, checked against the coordinates and `radius_meters`. Use \
`\"check\": {\"type\": \"standard\"}`. Allow at least 50 metres outdoors and 100 near tall buildings.
- `photo`, `video`, `audio`: recorded live in the app, never uploaded from a gallery. Use \
`{\"type\": \"media\", \"prompt\": …, \"local_check\": null}`. The prompt says in 10 to 2000 \
characters what must be seen or heard to accept it. Video and audio also need `recording`: \
`{\"min_seconds\": 3, \"max_seconds\": 60, \"spoken_word\": true}`.
- `local_check` adds a quick check of the photo or recording, such as `{\"task\": \
\"gesture\", \"label\": \"Thumb_Up\", \"min_score\": 0.6, \"min_frames\": 1}`. `task` is `gesture` or \
`object` for a photo or video, and `sound` for audio. A label Verily doesn't know is refused with \
the ones it does. People see the label on the action, but never the prompt or the scores, so don't \
pick the answer to a riddle.
- A counted exercise is a `video` with \
`{\"type\": \"repetitions\", \"movement\": \"squats\", \"repetitions\": 10}`.
- `movement`: the phone itself is turned, shaken or held still. Set `motion`, for example \
`{\"kind\": \"shake\", \"repetitions\": 5}`, and use a standard check.
- `venue_code`: a code shown at the place. The person makes the codes in Verily.
- `app`: a partner app confirms it. It must be the only proof, and the person must own the app.

`note` is not accepted as proof.";

const REWARD: &str = "\
`reward_amount` is what each verified person gets, as a token amount such as \"2.5\". Leave it \
empty for no reward. With a reward, `schedule.expires_at` is required, between one hour and one \
year away, and at least one hour after `schedule.opens_at` if you set that. If you set \
`schedule.closes_at`, leave the person time to confirm, fund and publish the action before then. \
`max_payouts` times the amount is what the person will lock up, so say that total before you \
propose it. \
`refund_delay_days` is 3 to 30: the escrow holds unspent money until that long after the reward \
ends.

An action doesn't stop when its reward does. After the last payout, or after \
`schedule.expires_at`, people can still do it, but they aren't paid. So set `schedule.closes_at` \
to the same date as `schedule.expires_at`, and `schedule.max_verified_completions` to \
`max_payouts`. If you change one of a pair, change the other too. Leave them apart only when the \
person wants the action to go on without pay. A completion that earns nothing counts as well, for \
example when someone has already won the most they can, so the action can stop before every \
payout is used.

Tell the person two things before you propose a reward. Funding it needs a Solana wallet, in \
their browser or as an app on an Android phone that has Verily. Ending it early and taking back \
what is left need that same wallet in Verily on an Android phone, also when they funded it in a \
browser. And unspent money doesn't come back by itself: they take it back in Verily once the \
refund delay is over.";

const CHANGES: &str = "\
- Read a draft with `get_my_action` first, change what they asked for, and send the whole draft \
back to `propose_draft_edit`. The `revision` you read goes beside the draft, not in it.
- A published action can't be edited. Offer to pause it and make a new one.
- `propose_publish` puts a saved draft live, with its reward if it has one. Once that reward has \
ended, only the person can publish the draft, without a reward, in Verily. If it has closed too, \
offer a new action instead.
- `propose_pause` stops new attempts and can resume them.
- `state` in `list_my_actions` and `get_my_action` says where an action stands. People can start \
it only while it is `live`. One that is `closed`, `full` or `completed` never opens again, so \
offer a new action instead. One that is `app_unavailable` needs an App that is turned off or can't \
confirm it. The person can check that App under Your Apps in Verily, or you can prepare a new \
action with another App or proof. One that is `held` is hidden for safety, during a review or for good. \
Its page in Verily tells the person why, and whether they can appeal. You can't do that for them.
- A request that is `outdated` means the action changed, or its reward ended, after you read it. \
Read it again.
- Up to 5 requests can wait at once. Take back what is no longer wanted with \
`withdraw_my_request`.";

const LIMITS: &str = "\
Tell the person to do these in Verily: fund a reward, end it early or take back what is left, link a \
wallet to be paid, make venue codes, decide appeals, and take part in an action. Funding a reward and \
linking a wallet work in a browser that has a Solana wallet, and on an Android phone with a Solana \
wallet app. Ending a reward and taking back what is left work only on Android for now, with the \
wallet that funded it. Proof only counts when it is captured live on a phone, and Verily's reviewers \
decide proof that needs a second look.";

pub(super) fn guide() -> Guide {
	Guide::new("verily")
		.title("Run Verily for someone")
		.description(
			"Read before creating, editing, publishing or pausing a real-world action on Verily, \
			 or when explaining how a rewarded action works.",
		)
		.static_rules(RULES)
		.section("Create an action people are paid for", CREATE)
		.section("Choose the proof", PROOF)
		.section("Set the reward", REWARD)
		.section("Change something that exists", CHANGES)
		.section("What only the person can do", LIMITS)
		.section(
			"Example",
			format!(
				"Arguments for `propose_new_action`. Replace both `ENDS_AT` with the same date in \
				 the future, written like 2027-01-31T18:00:00Z.\n\n```json\n{EXAMPLE}\n```"
			),
		)
		.level_instructions(|level: Access| match level {
			Access::Catalogue => {
				"You can browse open actions. To prepare actions for the person, ask them to \
				 connect you again and allow it."
			}
			Access::Progress => {
				"You can browse open actions and see how the person's own attempts are going. To \
				 prepare actions for them, ask them to connect you again and allow it."
			}
			Access::Create => {
				"You can prepare new actions and changes to the person's own actions. Each one \
				 waits for their phone."
			}
		})
		.expose_as_prompt(
			"create_a_rewarded_action",
			"How to create an action people are paid for, from the idea to the phone confirmation.",
		)
		.expose_as_resource("verily://guide", "Run Verily for someone")
}

#[cfg(test)]
mod tests {
	use verily_shared::RewardTermsDraft;

	use super::{EXAMPLE, REWARD};

	#[test]
	fn the_guide_names_the_refund_delays_that_verily_accepts() {
		let limits = format!(
			"`refund_delay_days` is {} to {}:",
			RewardTermsDraft::MIN_REFUND_DELAY_DAYS,
			RewardTermsDraft::MAX_REFUND_DELAY_DAYS
		);
		assert!(REWARD.contains(&limits), "{limits}");
	}

	#[test]
	fn the_example_stops_when_its_reward_does() {
		let example: serde_json::Value = serde_json::from_str(EXAMPLE).unwrap();
		let schedule = &example["draft"]["schedule"];
		assert_eq!(schedule["closes_at"], schedule["expires_at"]);
		assert_eq!(
			schedule["max_verified_completions"],
			schedule["max_payouts"]
		);
	}
}
