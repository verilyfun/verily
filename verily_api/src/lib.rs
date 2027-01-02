//! Records `verily_app`'s screens send to `verily_backend` and get back.
//!
//! The app declares each operation; `verily_backend` serves it. Both name
//! these types, so they live below both. Public place rows carry a name and a
//! radius. They do not carry precise coordinates. Wallet state is whether a
//! payout destination is linked, never an address or a key. Review rows name
//! what a person should look at. They do not carry a model name, a score, or
//! a storage path.

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
pub use verily_shared::motion::MotionRule;

/// Which catalogue a person is browsing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionFilter {
	All,
	Nearby,
	Place,
	Movement,
	VenueCode,
	Apps,
}

impl ActionFilter {
	/// The filter the Do screen opens on.
	#[must_use]
	pub const fn all() -> Self {
		Self::All
	}
}

/// The most actions one catalogue read answers with.
pub const CATALOGUE_PAGE: usize = 50;
/// How far a Nearby search looks from the middle of its cell.
pub const NEARBY_METERS: f64 = 25_000.0;

/// A fixed 0.005° grid, about 560 m north to south. The same grid is used
/// before sending a Nearby search and before publishing a place on the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MapCell {
	pub north: i32,
	pub east: i32,
}

impl MapCell {
	pub const PER_DEGREE: i32 = 200;

	#[must_use]
	pub fn rounded(latitude: f64, longitude: f64) -> Option<Self> {
		if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
			return None;
		}
		let cell = |value: f64| (value * f64::from(Self::PER_DEGREE)).round() as i32;
		Some(Self {
			north: cell(latitude),
			east: cell(longitude),
		})
	}

	#[must_use]
	pub fn center(self) -> (f64, f64) {
		let degrees = |value| f64::from(value) / f64::from(Self::PER_DEGREE);
		(degrees(self.north), degrees(self.east))
	}
}

/// Map projection of a placed action on the current public catalogue page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionMapPin {
	pub action_id: String,
	pub cell: MapCell,
	/// Only for Nearby. Distance between cell centres, rounded to 500 m.
	pub distance_meters: Option<i64>,
}

/// One live action in the catalogue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionCard {
	pub id: String,
	pub title: String,
	pub creator: String,
	pub place_name: String,
	/// Radius in metres. Zero means the action is not tied to a circle on a map.
	pub radius_meters: i64,
	pub proof_count: i64,
	/// What one completion pays, or empty while nobody can earn it, or the
	/// signed-in person can't because they already won the most they can.
	pub reward_label: String,
	/// Each kind of proof it asks for, once, in capture order. Older answers
	/// have only the count.
	#[serde(default)]
	pub proofs: Vec<CardProof>,
	/// How far the signed-in person's own attempt in this period got.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub mine: Option<AttemptStatus>,
}

/// One kind of proof on a catalogue card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardProof {
	pub kind: ProofKind,
	/// A video whose repetitions are counted.
	#[serde(default)]
	pub counts_reps: bool,
}

/// A live action opened from the catalogue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionDetail {
	pub id: String,
	pub title: String,
	pub summary: String,
	pub creator: String,
	pub place_name: String,
	pub radius_meters: i64,
	pub proofs: Vec<ProofNeed>,
	/// What the reward pays each time, or empty without one. The creator of a draft
	/// reads this, how many there are, and the limit before it's funded, too.
	pub reward_label: String,
	/// The action pays a reward. Without one there is nothing to fund.
	pub rewarded: bool,
	pub funded: bool,
	#[serde(default)]
	pub paused: bool,
	/// Unreserved payouts at read time, if known. This does not reserve one for the viewer.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub payouts_remaining: Option<i64>,
	/// The signed-in person created this action.
	#[serde(default)]
	pub viewer_is_creator: bool,
	/// Whether the action could be started when the server answered. It explains
	/// the page; starting still asks the server. Older answers don't have it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub availability: Option<ActionAvailability>,
	/// What keeps a draft from going live, also while it's held for safety. Older
	/// answers don't have it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub blocked_by: Option<DraftBlock>,
	/// RFC 3339 instant. Without one the action opens as soon as it is live.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub opens_at: Option<String>,
	/// RFC 3339 instant. Without one the action has no closing date.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub closes_at: Option<String>,
	/// How often one person can do it. Older answers don't say.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub recurrence: Option<DraftRecurrence>,
	/// How it's going. Only its creator gets this, once it's published.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub uptake: Option<ActionUptake>,
	/// How often one person can win the reward on offer, and how often this one
	/// has.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub win_limit: Option<WinLimit>,
	/// The signed-in person's own attempt in this period, once they started.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub mine: Option<AttemptRow>,
	/// RFC 3339 instant from which they can do it again, after today's attempt
	/// at a daily action.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub again_at: Option<String>,
}

/// How often one person can win a reward.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WinLimit {
	pub won: i64,
	pub most: i64,
}

/// How an action is going, for its creator and nobody else. Counts only: never
/// who took part, their proof, when, or why something wasn't accepted.
///
/// The creator trying their own action isn't counted. It says nothing about
/// whether people take it up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ActionUptake {
	/// People who started, whatever came of it. Someone who does a daily action
	/// on ten days is one person.
	pub people_started: i64,
	/// Attempts waiting for a decision now.
	pub being_checked: i64,
	/// Attempts that passed. One person can have several on a daily action.
	pub verified: i64,
	/// Attempts that didn't pass, unless an appeal has changed that.
	pub not_accepted: i64,
	/// Only when the action's reward has been funded, and also after it ends.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub payouts: Option<PayoutsTaken>,
}

/// How many of a reward's payouts have been won. A won payout stays taken
/// while it waits for a wallet or a person.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PayoutsTaken {
	pub taken: i64,
	pub total: i64,
}

/// Whether an action can be started, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionAvailability {
	/// Only its creator sees a draft.
	Draft,
	NotYetOpen,
	Open,
	Closed,
	/// It has every verified completion its creator asked for.
	Full,
	Paused,
	Completed,
	/// Verily has hidden it for safety, during a review or for good. Only its
	/// creator is told: for everyone else it isn't found.
	Held,
	/// Nobody can start it, because its App can't confirm it.
	AppUnavailable,
}

/// One proof the action asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProofNeed {
	pub id: String,
	pub kind: ProofKind,
	pub title: String,
	/// Fresh capture. The screen opens the shell plugin and never a library.
	pub live: bool,
	/// What the creator asks people to do for it, in the creator's words.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub instructions: Option<String>,
	/// The server has this proof for the person's current attempt.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub sent: bool,
	/// The movement a video counts, by its camelCase name. Older clients skip
	/// a movement they don't know.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub movement_kind: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub target_repetitions: Option<u32>,
	/// How the phone itself has to move.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub motion: Option<PhoneMotion>,
	/// What a quick check looks or listens for. People have to know, because
	/// proof without it is refused.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub quick_check: Option<QuickCheckFor>,
	/// How long a video or a sound recording may be.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub recording: Option<RecordingLimits>,
	/// People say a word that Verily gives them while they record. They have to
	/// know before they start, because not every place is one to speak in.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub spoken_word: bool,
}

/// What a quick check looks or listens for, without how it decides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuickCheckFor {
	pub task: QuickTask,
	pub label: String,
}

/// Kinds of proof an action can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProofKind {
	Photo,
	Video,
	Audio,
	Note,
	Presence,
	Movement,
	VenueCode,
	App,
}

impl ProofKind {
	/// Photo, video, audio, presence, movement, and a venue code are captured
	/// live. A note is typed. An app confirmation is not a camera roll.
	#[must_use]
	pub const fn needs_live_capture(self) -> bool {
		matches!(
			self,
			Self::Photo
				| Self::Video
				| Self::Audio
				| Self::Presence
				| Self::Movement
				| Self::VenueCode
		)
	}
}

/// An attempt on the Me list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptRow {
	pub id: String,
	pub action_title: String,
	pub status: AttemptStatus,
	/// Server-owned eligibility and the outcome of any existing appeal.
	#[serde(default)]
	pub appeal: AppealStatus,
	/// When a refusal without an appeal stops being open to one, as an RFC 3339
	/// instant. It may have passed.
	#[serde(default)]
	pub appeal_until: Option<String>,
	/// Whether the recording that an open appeal is about is deleted by now, so
	/// that nobody can accept the appeal any more.
	#[serde(default)]
	pub appeal_proof_gone: bool,
	/// What the person who decided the appeal wrote. It's someone else's text for
	/// this one participant, so it never goes to an agent or a partner App.
	#[serde(default)]
	pub appeal_answer: Option<String>,
	/// The action, unless it has no page, as one that a partner App asked for.
	#[serde(default)]
	pub action_id: Option<String>,
	/// When it began, as an RFC 3339 instant.
	#[serde(default)]
	pub started_at: Option<String>,
	/// Why the proof wasn't accepted, or waits for a person.
	#[serde(default)]
	pub reason: Option<ProofReason>,
	/// Why a verified attempt at a rewarded action won nothing.
	#[serde(default)]
	pub no_reward: Option<NoReward>,
	/// Whether more proof can still be sent. Start on the action's page then
	/// leads back to this attempt, unless an App asked for it.
	#[serde(default)]
	pub can_continue: bool,
	/// The name of the App that was asked about this attempt and whose answer still
	/// counts, also once no more proof can be sent.
	#[serde(default)]
	pub waiting_for: Option<String>,
}

/// Why an attempt's proof wasn't accepted, or waits for a person. What a
/// verifier found stays on the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProofReason {
	/// The proof doesn't show what the action asks for.
	NotShown,
	RecordingLength,
	/// The word to say while recording was missing, early, or not heard.
	WordNotHeard,
	OutsideArea,
	/// The phone's location was too rough or too old.
	LocationUnclear,
	PhoneClock,
	WrongCode,
	MovementNotMatched,
	/// The phone couldn't vouch for the capture.
	CaptureNotVerified,
	AppNotConfirmed,
	AppNoAnswer,
	/// It passed, and the reward is large enough for a person to look first.
	PayoutReview,
	/// A reason that this build of the app doesn't know.
	#[serde(other)]
	Other,
}

/// Why verified proof won no payout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoReward {
	/// Others took every payout.
	AllTaken,
	/// This account has won as often as the action allows.
	AccountLimit,
	/// The reward ended before the proof arrived.
	Ended,
	/// A reason that this build of the app doesn't know.
	#[serde(other)]
	Other,
}

/// An attempt's appeal, as the server permits it. Missing data fails closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AppealStatus {
	#[default]
	Unavailable,
	Available,
	Pending,
	Accepted,
	Rejected,
}

/// Whether somebody gets one kind of email from Verily.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailSetting {
	On,
	Off,
	/// This server sends none, or the account has no address.
	Unavailable,
}

/// The shared limit for a participant's appeal, counted in characters.
pub const MAX_APPEAL_REASON_CHARS: usize = 1000;

/// The limit for what a person writes with a decision, counted in characters.
pub const MAX_REVIEW_NOTE_CHARS: usize = 500;

/// Why a text that someone wrote about a decision can't be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextProblem {
	/// It says nothing.
	Empty,
	/// It has this many characters too many.
	TooLong { by: usize },
	/// It holds a control character other than a line break or a tab.
	Unsendable,
}

/// What is wrong with a `text` that is held to `most` characters once it's
/// trimmed.
#[must_use]
pub fn text_problem(text: &str, most: usize) -> Option<TextProblem> {
	let text = text.trim();
	let by = text.chars().count().saturating_sub(most);
	if text.is_empty() {
		Some(TextProblem::Empty)
	} else if by > 0 {
		Some(TextProblem::TooLong { by })
	} else {
		text.chars()
			.any(|c| c.is_control() && c != '\n' && c != '\t')
			.then_some(TextProblem::Unsendable)
	}
}

/// Whether an appeal contains a bounded, nonblank explanation.
#[must_use]
pub fn valid_appeal_reason(reason: &str) -> bool {
	text_problem(reason, MAX_APPEAL_REASON_CHARS).is_none()
}

/// What the server says about an attempt. The words on screen come from translations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
	CollectingEvidence,
	Verifying,
	PendingReview,
	Verified,
	Rejected,
	CapacityReached,
}

/// The participant's next step. Only the server can report an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AppProofPhase {
	LinkFirst,
	AwaitPush,
	Ready,
	Checking,
	Retry,
	Expired,
	Outcome(AttemptStatus),
}

/// An optional lookup hint sent only to the app confirming this proof.
#[must_use]
pub fn valid_pull_reference(reference: &str) -> bool {
	reference.chars().count() <= 120
		&& reference
			.chars()
			.all(|c| c.is_alphanumeric() || " ._@#:/+-".contains(c))
}

/// A payout row. Amounts are display text the server formatted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PayoutRow {
	pub id: String,
	pub action_title: String,
	pub amount_label: String,
	pub status: PayoutStatus,
	/// The attempt that won it.
	#[serde(default)]
	pub attempt_id: Option<String>,
	/// Until when a payout that waits for a wallet can still be sent, as an RFC
	/// 3339 instant. Nothing for any other payout.
	#[serde(default)]
	pub link_wallet_by: Option<String>,
}

/// Payout state. The screen never invents a successful release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PayoutStatus {
	AwaitingWallet,
	OnItsWay,
	Released,
	HeldForReview,
	Failed,
	Expired,
}

/// The name other people see on the actions someone posts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreatorName {
	pub name: String,
	/// It's the one an account starts with, so they never chose it.
	pub placeholder: bool,
}

/// Whether a payout destination is linked. No address, key, or signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WalletLink {
	pub linked: bool,
}

/// The text a payout wallet signs. Signing does not move funds and does not
/// fund an escrow. The text names the address; this record has no key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WalletChallenge {
	pub message: String,
}

/// One item in the review queue.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewRow {
	pub id: String,
	/// The action's title.
	pub action: String,
	pub creator: String,
	pub requirement: String,
	/// What the proof has to show for a reviewer to accept it.
	pub instructions: String,
	/// The word the person was asked to say in this recording.
	#[serde(default)]
	pub spoken_word: Option<String>,
	pub kind: ProofKind,
	/// Server-owned reason key, shown with a translated sentence.
	pub reason: String,
	/// The attempt is verified already, and its large payout waits for a
	/// reviewer. The proof can be accepted, which sends it, but not rejected.
	#[serde(default)]
	pub accept_only: bool,
	/// When the server got this proof, as an RFC 3339 instant.
	#[serde(default)]
	pub submitted_at: Option<String>,
	/// What the attempt is paid, or would win when it verifies now, such as
	/// `2.5 USDC`.
	#[serde(default)]
	pub pays: Option<String>,
	/// What Verily measured. Without a recording to open, this is all a
	/// reviewer has to decide by.
	#[serde(default)]
	pub measured: Option<ProofMeasurement>,
	/// Short-lived version-pinned URL minted by the server for reviewers only.
	#[serde(default)]
	pub media_review_url: Option<String>,
	/// Absolute expiry of this link in Unix milliseconds, including time in the queue cache.
	#[serde(default)]
	pub media_expires_at_ms: Option<i64>,
}

impl std::fmt::Debug for ReviewRow {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("ReviewRow")
			.field("id", &self.id)
			.field("kind", &self.kind)
			.finish_non_exhaustive()
	}
}

/// What Verily measured in one proof. It holds no coordinates, no model and no
/// confidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProofMeasurement {
	/// A check-in, measured from the middle of the place.
	Place {
		distance_meters: u32,
		radius_meters: u32,
		/// How exact the phone said its position was.
		accuracy_meters: u32,
	},
	/// The code at the place was right, and can't be used again.
	VenueCode,
	/// What the App answered.
	App {
		confirmed: bool,
	},
	/// Turns, shakes or tosses that Verily counted in the sensor trace.
	Repetitions {
		counted: u32,
		wanted: u32,
		seconds: u32,
	},
	Stillness {
		steady: bool,
		seconds: u32,
	},
	/// A photo or recording that a check on the server looked at.
	Media {
		/// `None` for a photo.
		#[serde(default)]
		seconds: Option<u32>,
		#[serde(default)]
		shortest_seconds: Option<u32>,
		#[serde(default)]
		longest_seconds: Option<u32>,
		/// What the check looked or listened for, from Verily's own list.
		task: QuickTask,
		label: String,
		found: bool,
	},
}

/// A creator's draft or live action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DraftRow {
	pub id: String,
	pub title: String,
	/// The draft pays a reward, so it must be funded before it goes live.
	pub rewarded: bool,
	pub funded: bool,
	/// Its escrow can still hold the creator's money, whether or not the reward
	/// is still on offer.
	#[serde(default)]
	pub has_escrow: bool,
	pub live: bool,
	#[serde(default)]
	pub paused: bool,
	/// Where the action stands, as its page says it. An App that can't confirm it
	/// counts, too. Older answers don't have it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub availability: Option<ActionAvailability>,
	/// A draft that has closed and can't get a later date, because its reward was
	/// funded. Only a new action can take its place. Older answers don't have it.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub closed_for_good: bool,
	/// What keeps a draft from going live, in the creator's list. A draft that's
	/// held for safety waits for the review first, and says nothing here. Older
	/// answers don't have it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub blocked_by: Option<DraftBlock>,
	/// When it opens or opened, if it has a date for that.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub opens_at_unix: Option<i64>,
	/// How it's going, in the creator's list. A draft has nothing to say.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub uptake: Option<ActionUptake>,
}

/// Why a draft can't go live. With more than one reason it's the first of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftBlock {
	/// Its closing date has passed. `closed_for_good` says whether it can still
	/// get a later one.
	Closed,
	/// Its reward would be over before anyone funds it. The end date can change.
	RewardEnded,
	/// Its App can't confirm it, and it can still name another one.
	AppUnavailable,
	/// Its App can't confirm it. It can't name another one, because its reward was
	/// funded.
	AppUnavailableLocked,
	/// One of the above, while its reward waits for its escrow. Nothing in it can
	/// change before that is settled.
	FundingUnsettled,
	/// A reason that this build of the app doesn't know.
	#[serde(other)]
	Other,
}

/// A creator can describe evidence, but cannot choose a model, a live word,
/// an evidence source or a verification threshold for model decisions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProofRule {
	pub kind: ProofKind,
	pub title: String,
	pub instructions: String,
	pub check: ProofCheck,
	pub recording: Option<RecordingRule>,
}

impl ProofRule {
	/// Blank criteria and App selections still need the creator's input.
	#[must_use]
	pub fn new(kind: ProofKind, title: impl Into<String>, instructions: impl Into<String>) -> Self {
		let check = match kind {
			ProofKind::Video | ProofKind::Photo | ProofKind::Audio => ProofCheck::Media {
				prompt: String::new(),
				local_check: None,
			},
			ProofKind::App => ProofCheck::Partner {
				app_id: String::new(),
				mode: ConfirmationMode::Push,
			},
			_ => ProofCheck::Standard {},
		};
		Self {
			kind,
			title: title.into(),
			instructions: instructions.into(),
			check,
			recording: matches!(kind, ProofKind::Video | ProofKind::Audio)
				.then(RecordingRule::default),
		}
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProofCheck {
	/// Location, venue code or the separate phone sensor target.
	Standard {},
	Media {
		prompt: String,
		/// Send null to remove a local check. Omission must not silently clear one.
		#[serde(deserialize_with = "Option::deserialize")]
		local_check: Option<QuickCheck>,
	},
	/// Recorded video. Only the server writes the verification criteria.
	Repetitions {
		movement: CameraMovement,
		repetitions: u32,
	},
	Partner {
		app_id: String,
		mode: ConfirmationMode,
	},
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordingRule {
	pub min_seconds: u32,
	pub max_seconds: u32,
	pub spoken_word: bool,
}

impl Default for RecordingRule {
	fn default() -> Self {
		Self {
			min_seconds: 3,
			max_seconds: 300,
			spoken_word: true,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuickCheck {
	pub task: QuickTask,
	pub label: String,
	pub min_score: f64,
	pub min_frames: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuickTask {
	Gesture,
	Object,
	Sound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CameraMovement {
	Squats,
	PressUps,
	SitUps,
	Lunges,
	StarJumps,
	Burpees,
	HighKnees,
	LateralRaises,
	BicepsCurls,
	SideBends,
	FootballKickUps,
	TableTennisBounces,
}

impl CameraMovement {
	/// The most reps anyone could finish in a recording this long. The server
	/// refuses a higher target, and has a test that both agree.
	#[must_use]
	pub const fn most_in(self, seconds: u32) -> u32 {
		let milliseconds = match self {
			Self::Squats | Self::PressUps => 1000,
			Self::SitUps
			| Self::Lunges
			| Self::LateralRaises
			| Self::BicepsCurls
			| Self::SideBends => 1200,
			Self::StarJumps => 700,
			Self::Burpees => 2500,
			Self::HighKnees => 400,
			Self::FootballKickUps => 350,
			Self::TableTennisBounces => 250,
		};
		seconds.saturating_mul(1000) / milliseconds
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationMode {
	Push,
	Pull,
}

/// How often one person can complete an action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftRecurrence {
	#[default]
	Once,
	Daily,
}

/// A display hint only. The store checks the persisted pool on every save.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftFunding {
	#[default]
	Editable,
	AwaitingFunding,
	/// Funded, and on offer once the action is live.
	Locked,
	/// It was funded and has ended, so nobody can earn it any more.
	Ended,
}

impl DraftFunding {
	/// Whether the escrow was ever opened, so there's nothing left to fund.
	#[must_use]
	pub const fn was_funded(self) -> bool {
		matches!(self, Self::Locked | Self::Ended)
	}
}

/// Dates are RFC 3339 instants. The time zone sets the daily reset boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftSchedule {
	pub recurrence: DraftRecurrence,
	pub time_zone: String,
	pub opens_at: Option<String>,
	/// With a reward, use the date in `expires_at`. The action goes on unpaid
	/// after the reward ends if this is later or missing.
	pub closes_at: Option<String>,
	/// With a reward, use `max_payouts`. The action goes on unpaid after the
	/// last payout if this is higher or missing.
	pub max_verified_completions: Option<i64>,
	pub max_payouts: i64,
	pub max_wins_per_account: i64,
	/// Required when the creator specifies a reward.
	pub expires_at: Option<String>,
	pub refund_delay_days: i64,
	/// Verily reports this. Leave it out: funding the reward is what sets it.
	#[serde(default)]
	pub funding: DraftFunding,
}

impl Default for DraftSchedule {
	fn default() -> Self {
		Self {
			recurrence: DraftRecurrence::Once,
			time_zone: "UTC".to_owned(),
			opens_at: None,
			closes_at: None,
			max_verified_completions: None,
			max_payouts: 10,
			max_wins_per_account: 1,
			expires_at: None,
			refund_delay_days: 3,
			funding: DraftFunding::Editable,
		}
	}
}

/// Where the creator's action stands. The server reports it and ignores
/// whatever a client sends back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftStatus {
	#[default]
	Draft,
	Live,
	Paused,
	Completed,
}

impl DraftStatus {
	/// Only a draft can still be saved.
	#[must_use]
	pub const fn is_draft(&self) -> bool {
		matches!(self, Self::Draft)
	}
}

/// What the editor saves. Public views never expose exact coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftInput {
	/// The draft to replace. Leave it out for a new action.
	pub id: Option<String>,
	/// The stored version Verily's own editor read. Leave it out: an agent's
	/// edit names its revision beside the draft.
	// The server saves over that version only, so a new draft has none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision: Option<i64>,
	/// Verily reports this for an action that is no draft any more. Leave it
	/// out: it changes nothing.
	// Skipped for a draft, so older editors can still open one.
	#[serde(default, skip_serializing_if = "DraftStatus::is_draft")]
	pub status: DraftStatus,
	/// What people see first: 1 to 128 characters of plain text.
	pub title: String,
	/// What to do, step by step: at most 4000 characters of plain text.
	pub summary: String,
	/// The name of the place, or where it can be done, such as "Anywhere".
	pub place_name: String,
	/// How far from the point still counts, in metres: 0 to 50000. A presence
	/// proof needs at least 1.
	pub radius_meters: i64,
	/// What each verified person is paid, as a token amount such as "2.5".
	/// Empty for no reward.
	pub reward_amount: String,
	/// When people can do it, and a reward's payouts and end date. An agent has
	/// to send it. Older editors omit it, and an edit then keeps the stored one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub schedule: Option<DraftSchedule>,
	/// What people have to prove: 1 to 5 different kinds.
	pub proofs: Vec<ProofKind>,
	/// One rule per selected kind. Legacy clients omit the entire set.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub proof_rules: Vec<ProofRule>,
	/// The target of a movement proof done with the phone itself.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub motion: Option<PhoneMotion>,
	/// Degrees, with `longitude`. A presence proof needs both.
	#[serde(default)]
	pub latitude: Option<f64>,
	/// Degrees, with `latitude`.
	#[serde(default)]
	pub longitude: Option<f64>,
}

impl DraftInput {
	/// A blank draft the editor starts from.
	#[must_use]
	pub fn blank() -> Self {
		Self {
			id: None,
			revision: None,
			status: DraftStatus::Draft,
			title: String::new(),
			summary: String::new(),
			place_name: String::new(),
			radius_meters: 100,
			reward_amount: String::new(),
			schedule: None,
			proofs: vec![ProofKind::Photo],
			proof_rules: Vec::new(),
			motion: None,
			latitude: None,
			longitude: None,
		}
	}

	/// Whether it says every term out loud, with nothing left for the server to
	/// default or to keep from an earlier version. A person can only confirm
	/// terms they can read, so an agent's change has to pass this.
	#[must_use]
	pub fn is_complete(&self) -> bool {
		let rewarded = !self.reward_amount.trim().is_empty();
		let scheduled = self
			.schedule
			.as_ref()
			.is_some_and(|schedule| !rewarded || schedule.expires_at.is_some());
		let proved = !self.proofs.is_empty()
			&& self.proofs.len() == self.proof_rules.len()
			&& self
				.proofs
				.iter()
				.all(|kind| self.proof_rules.iter().any(|rule| rule.kind == *kind));
		let judged = self.proof_rules.iter().all(|rule| match &rule.check {
			ProofCheck::Media {
				prompt,
				local_check,
			} => !prompt.trim().is_empty() || local_check.is_some(),
			_ => true,
		});
		let aimed = !self.proofs.contains(&ProofKind::Movement) || self.motion.is_some();
		// A status or a revision would be signed without being shown. The first
		// does nothing, and an edit names the second beside its draft.
		self.status.is_draft() && self.revision.is_none() && scheduled && proved && judged && aimed
	}

	/// Whether it says that its reward is funded or being funded. Only the
	/// server knows that, so nobody can propose it.
	#[must_use]
	pub fn claims_funding(&self) -> bool {
		self.schedule
			.as_ref()
			.is_some_and(|schedule| schedule.funding != DraftFunding::Editable)
	}

	/// The App that confirms the proof, when one does.
	#[must_use]
	pub fn app_id(&self) -> Option<&str> {
		self.proof_rules.iter().find_map(|rule| match &rule.check {
			ProofCheck::Partner { app_id, .. } => Some(app_id.as_str()),
			_ => None,
		})
	}
}

/// One change an agent prepared. It does nothing until the person it was
/// prepared for confirms it on their phone, which shows and signs this record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentChange {
	/// Saves a new action, and publishes it when `publish` is set.
	Create {
		draft: DraftInput,
		publish: bool,
		/// The name of the App in the draft's proof. The server looks it up.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		app_name: Option<String>,
	},
	/// Replaces a draft, and publishes it when `publish` is set.
	Edit {
		action_id: String,
		/// The revision the agent read. A newer one makes the request outdated.
		revision: i64,
		/// What the draft is called now, so that a new title can't hide which
		/// draft this replaces. The server looks it up.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		current_title: Option<String>,
		draft: DraftInput,
		publish: bool,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		app_name: Option<String>,
	},
	/// Publishes a draft as it stands, shown in full.
	Publish {
		action_id: String,
		revision: i64,
		draft: DraftInput,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		app_name: Option<String>,
	},
	/// Stops new attempts at a published action.
	Pause { action_id: String, title: String },
	/// Opens a paused action again.
	Resume { action_id: String, title: String },
}

impl AgentChange {
	/// Reads a change from the text a phone signs.
	///
	/// It goes through [`serde_json::Value`] because the server's Solana
	/// crates make serde_json keep numbers at full precision, and then a
	/// tagged enum can't read a coordinate straight from text.
	///
	/// # Errors
	///
	/// When the text is not a change this version knows.
	pub fn from_json(text: &str) -> serde_json::Result<Self> {
		serde_json::from_str::<serde_json::Value>(text).and_then(serde_json::from_value)
	}

	/// The title of the action this changes, as it will read afterwards.
	#[must_use]
	pub fn title(&self) -> &str {
		match self {
			Self::Create { draft, .. } | Self::Edit { draft, .. } | Self::Publish { draft, .. } => {
				&draft.title
			}
			Self::Pause { title, .. } | Self::Resume { title, .. } => title,
		}
	}

	/// The existing action this changes, if it isn't a new one.
	#[must_use]
	pub const fn action_id(&self) -> Option<&String> {
		match self {
			Self::Create { .. } => None,
			Self::Edit { action_id, .. }
			| Self::Publish { action_id, .. }
			| Self::Pause { action_id, .. }
			| Self::Resume { action_id, .. } => Some(action_id),
		}
	}

	/// Fills in what the server knows about the action this changes: the id as
	/// the server writes it, and what the action is called now.
	pub fn set_action(&mut self, id: String, now_called: String) {
		match self {
			Self::Create { .. } => {}
			Self::Edit {
				action_id,
				current_title,
				..
			} => {
				*action_id = id;
				*current_title = Some(now_called);
			}
			Self::Publish { action_id, .. } => *action_id = id,
			Self::Pause { action_id, title } | Self::Resume { action_id, title } => {
				*action_id = id;
				*title = now_called;
			}
		}
	}

	/// The action as it will read afterwards, when the change carries one.
	#[must_use]
	pub const fn draft(&self) -> Option<&DraftInput> {
		match self {
			Self::Create { draft, .. } | Self::Edit { draft, .. } | Self::Publish { draft, .. } => {
				Some(draft)
			}
			Self::Pause { .. } | Self::Resume { .. } => None,
		}
	}

	/// The name of the App that confirms the proof, when one does.
	#[must_use]
	pub fn app_name(&self) -> Option<&str> {
		match self {
			Self::Create { app_name, .. }
			| Self::Edit { app_name, .. }
			| Self::Publish { app_name, .. } => app_name.as_deref(),
			Self::Pause { .. } | Self::Resume { .. } => None,
		}
	}

	/// Names the App in the draft, so the person reads a name and not an id.
	pub fn set_app_name(&mut self, name: Option<String>) {
		match self {
			Self::Create { app_name, .. }
			| Self::Edit { app_name, .. }
			| Self::Publish { app_name, .. } => *app_name = name,
			Self::Pause { .. } | Self::Resume { .. } => {}
		}
	}

	/// Whether a phone can show everything that confirming it would do. The
	/// server refuses a change that fails this, and a phone won't sign it.
	#[must_use]
	pub fn is_complete(&self) -> bool {
		let named = |name: Option<&str>| name.is_some_and(|name| !name.trim().is_empty());
		let says_what_it_replaces = match self {
			Self::Edit { current_title, .. } => named(current_title.as_deref()),
			_ => true,
		};
		says_what_it_replaces
			&& self.has_every_term()
			&& self
				.draft()
				.is_none_or(|draft| draft.app_id().is_none() || named(self.app_name()))
	}

	/// The part of [`is_complete`](Self::is_complete) that is up to the agent.
	/// The names are the server's to fill in.
	#[must_use]
	pub fn has_every_term(&self) -> bool {
		match self {
			Self::Create { draft, .. } | Self::Edit { draft, .. } => {
				draft.is_complete() && !draft.claims_funding()
			}
			// The server read this one, and says how far its funding is.
			Self::Publish { draft, .. } => draft.is_complete(),
			Self::Pause { .. } | Self::Resume { .. } => true,
		}
	}

	/// Whether confirming it can put the action in front of other people.
	#[must_use]
	pub const fn goes_live(&self) -> bool {
		match self {
			Self::Create { publish, .. } | Self::Edit { publish, .. } => *publish,
			Self::Publish { .. } | Self::Resume { .. } => true,
			Self::Pause { .. } => false,
		}
	}
}

/// Where one agent request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRequestStatus {
	/// Waiting for the person's phone.
	Waiting,
	Confirmed,
	Declined,
	/// The agent took it back.
	Withdrawn,
	/// The action changed, or its reward ended, after the agent asked.
	Outdated,
	/// Nobody confirmed it in time.
	Expired,
}

/// What confirming a request did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRequestOutcome {
	/// Saved as a draft nobody else can see.
	Saved,
	/// Live on Verily.
	Published,
	/// Saved as a draft. The person funds its reward from their wallet, and
	/// then it still has to be published.
	NeedsFunding,
	Paused,
	Resumed,
}

/// One agent request as the person it was prepared for sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentRequestView {
	pub id: String,
	/// The name the agent registered with. Verily has not checked it.
	pub agent_name: String,
	pub status: AgentRequestStatus,
	/// What the change calls its action.
	pub title: String,
	/// The change, or nothing when it is of a kind this build doesn't know. An
	/// installed app can be older than the server, and one such request must
	/// not hide the others or keep the app from asking for an update.
	#[serde(default, deserialize_with = "if_known")]
	pub change: Option<AgentChange>,
	/// The action it changes, or the one it made.
	pub action_id: Option<String>,
	/// What confirming it did, with the same exception.
	#[serde(default, deserialize_with = "if_known")]
	pub outcome: Option<AgentRequestOutcome>,
	/// Whether it is outdated because the draft's reward has ended, and the
	/// person can still publish the draft without one, unless it has closed. A
	/// list leaves it out.
	#[serde(default)]
	pub reward_ended: bool,
	pub created_at_unix: i64,
	pub expires_at_unix: i64,
}

fn if_known<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
	D: serde::Deserializer<'de>,
	T: serde::de::DeserializeOwned,
{
	serde_json::Value::deserialize(deserializer).map(|value| serde_json::from_value(value).ok())
}

/// What a phone needs to confirm one request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentConfirmation {
	pub request_id: String,
	/// Good for one confirmation, for ten minutes.
	pub challenge: String,
	/// The [`AgentChange`] exactly as it is signed. The phone shows what it
	/// parses from this text, never a separate copy.
	pub change_json: String,
}

/// A phone's proof that the person confirmed one request on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "platform", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhoneApproval {
	Android {
		/// The approval key's certificates, leaf first, as base64 DER.
		certificate_chain: Vec<String>,
		/// IEEE P1363 signature over the approval, as base64.
		signature: String,
		#[serde(default)]
		integrity_token: Option<String>,
	},
	Ios {
		/// The App Attest key registered to this account.
		key_id: String,
		/// The App Attest assertion over the approval, as base64.
		assertion: String,
	},
}

/// The server's answer after a save.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DraftSaved {
	pub id: String,
	/// The version that is stored now, for the next save, publish or funding.
	pub revision: i64,
}

/// Publish is live only when the server says the escrow was funded on chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublishOutcome {
	pub published: bool,
	/// The action pays a reward, so `funded` decides whether it is live.
	pub rewarded: bool,
	pub funded: bool,
}

impl PublishOutcome {
	/// The screen may say the action is live only when it published and, if
	/// it pays a reward, the escrow was verified from chain state.
	#[must_use]
	pub const fn is_live(&self) -> bool {
		self.published && (self.funded || !self.rewarded)
	}
}

/// An attempt the server opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptOpened {
	pub attempt_id: String,
	pub requirement_id: String,
}

/// Sensor targets for phone motion. Camera exercises use video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhoneMotion {
	Rotation { repetitions: u32 },
	Shake { repetitions: u32 },
	Stillness { seconds: u32 },
}

impl PhoneMotion {
	pub const MAX_REPETITIONS: u32 = 20;
	/// Leave room for sensor startup and the last sample inside the 30 s limit.
	pub const MAX_HOLD_SECONDS: u32 = 29;

	#[must_use]
	pub fn is_valid(self) -> bool {
		match self {
			Self::Rotation { repetitions } | Self::Shake { repetitions } => {
				(1..=Self::MAX_REPETITIONS).contains(&repetitions)
			}
			Self::Stillness { seconds } => (1..=Self::MAX_HOLD_SECONDS).contains(&seconds),
		}
	}
}

/// The capture window `beginCapture` returns. `challenge` binds the signature.
/// The screen shows `spoken_word` and does not show `challenge`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureWindow {
	pub attempt_id: String,
	pub requirement_id: String,
	pub challenge: String,
	pub spoken_word: Option<String>,
	/// Which sensor may open. A library is not one of them.
	pub kind: ProofKind,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub motion: Option<PhoneMotion>,
	/// Recording time including sampling margin, bounded by the stored rule.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub motion_duration_ms: Option<u32>,
	/// What the movement is measured against, so that the phone can tell
	/// someone to try again before it sends one that can't count. The server
	/// measures it again.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(with = "Option<serde_json::Value>")]
	pub motion_rule: Option<MotionRule>,
	/// Stored movement's camelCase name for live video coaching. Older
	/// clients can still record when they don't recognize the movement.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub movement_kind: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub target_repetitions: Option<u32>,
	/// How long a video or sound recording may run.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub recording: Option<RecordingLimits>,
	/// Set when this window's proof is already stored, such as after the app
	/// closed before finishing. No sensor opens for it again.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub stored: Option<StoredProof>,
}

/// The shortest and longest recording a requirement takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordingLimits {
	pub min_seconds: u32,
	pub max_seconds: u32,
}

/// Proof the server holds for an attempt that is not finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoredProof {
	pub digest_hex: String,
	/// Whether the phone that captured it still has to sign `digest_hex`.
	/// Otherwise only the attempt is left to complete.
	pub needs_signature: bool,
}

/// The spoken word for this window, from the server's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpokenWord {
	pub word: String,
}

/// The server's receipt for a submitted digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProofReceipt {
	pub digest_hex: String,
	pub stored: bool,
}

/// What the server made of a place check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaceCheck {
	/// It is this attempt's proof now, and nothing replaces it.
	Stored(ProofReceipt),
	/// It didn't count, and the person may check again.
	Again(PlaceRetry),
}

/// Why a place check didn't count. It never says how far away the place is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaceRetry {
	OutsideArea {
		/// Checks outside the area this attempt can still take.
		checks_left: u32,
	},
	NotPrecise,
	TooOld,
	PhoneClock,
}

/// Attestation the shell produced for the digest the server stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttestationReceipt {
	pub bound: bool,
}

/// The server's current decision after a completion request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptOutcome {
	pub status: AttemptStatus,
	/// The first missing required proof while collecting. Capture still needs a new window.
	#[serde(default)]
	pub next_requirement_id: Option<String>,
	/// As in [`AttemptRow`].
	#[serde(default)]
	pub reason: Option<ProofReason>,
	/// As in [`AttemptRow`].
	#[serde(default)]
	pub no_reward: Option<NoReward>,
}

/// A review decision the server stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewDecision {
	pub saved: bool,
}

/// An appeal the server stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppealReceipt {
	pub id: String,
}

/// One built-in starter template in the creator catalogue.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActionTemplateItem {
	pub id: String,
	pub title: String,
	pub summary: String,
	pub category: String,
	pub place_name: String,
	pub radius_meters: i64,
	pub proofs: Vec<ProofKind>,
	#[serde(default)]
	pub proof_rules: Vec<ProofRule>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub motion: Option<PhoneMotion>,
}

/// Structured draft returned from AI authoring (never carries rewards).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActionDraftSuggestion {
	pub draft: DraftInput,
	pub safety_notes: Vec<String>,
	pub assumptions: Vec<String>,
}

/// A short-lived QR venue challenge issued to the action's creator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QrChallengeView {
	pub code: String,
	pub expires_at_unix: i64,
}

/// How long an upload may start on the address it was given.
pub const UPLOAD_ADDRESS_SECONDS: u32 = 5 * 60;

/// Presigned private upload target returned by `request_media_upload`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaUploadPlan {
	pub reservation_id: String,
	pub object_key: String,
	pub upload_url: String,
	pub headers: Vec<(String, String)>,
	pub expires_at_unix: i64,
}

/// Immutable storage seal returned by `confirm_media_upload`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaUploadConfirmed {
	pub reservation_id: String,
	pub version_id: String,
	pub sha256_hex: String,
	pub byte_length: u64,
}

/// One-time App Attest registration challenge for an iPhone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppAttestChallengeView {
	pub challenge_id: String,
	pub nonce: String,
}

/// Confirmation that an Apple App Attest key was verified and stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppAttestKeyRegistered {
	pub key_id: String,
	pub registered: bool,
}

/// Apple DeviceCheck durable two-bit state (operator / moderation only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceCheckBitsView {
	pub banned: bool,
	pub review_required: bool,
}

/// Creator reward pool summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewardPoolStatusView {
	pub pool_id: String,
	pub status: String,
	pub amount_label: String,
	pub max_payouts: i64,
	pub payouts_released: i64,
	pub escrow_address: Option<String>,
	pub funding_signature: Option<String>,
	pub funded: bool,
}

/// What a reward on this server is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RewardSupport {
	/// Nobody can fund a reward here.
	Off,
	/// Rewards work, and their USDC has no value.
	TestMoney,
	/// Rewards work, and their USDC is real.
	RealMoney,
}

/// Where a creator's escrow stands. Each stage offers at most one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RewardEscrowStage {
	/// Nothing is locked: the action has no reward, or one that still waits for
	/// its funding.
	NotFunded,
	/// It hasn't ended, so people can still earn it, and `end_reward_early` is
	/// possible. For a mismatch, `end_mismatched_escrow` is.
	Running,
	/// The reward ended here, and the escrow has not: the creator's wallet has
	/// not signed that. `end_reward_early` returns the transaction again.
	EndUnsigned,
	/// It ended, and the money comes back from `returnable_from_unix`.
	Ended,
	/// `prepare_reward_close` is possible now.
	Returnable,
	/// The creator took the money back, and `confirm_reward_close` records it.
	ClosedOnChain,
	/// The creator took the money back.
	Closed,
}

/// An amount of the reward's token: whole atoms, and as people read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewardAmount {
	pub atoms: i64,
	pub label: String,
}

/// What the creator's escrow holds, read from the chain. Only for its creator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewardEscrowView {
	pub stage: RewardEscrowStage,
	/// Everything still in the escrow: `owed` and `returning` together.
	pub in_escrow: RewardAmount,
	/// Reserved for people who earned it, or on its way to them.
	pub owed: RewardAmount,
	/// What comes back if nobody else earns any of it.
	pub returning: RewardAmount,
	/// When the creator can take back what is left, while that is still ahead.
	pub returnable_from_unix: Option<i64>,
	/// The wallet that funded the escrow. Only it can end or close it.
	pub creator_wallet: Option<String>,
	/// Set when the escrow can't fund the reward, so nobody earns anything from
	/// it. The draft waits until the money is out of it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub mismatch: Option<RewardEscrowMismatch>,
}

/// What the draft can't say about an escrow that doesn't match it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewardEscrowMismatch {
	/// It holds another token than the reward pays, which Verily can't name. The
	/// amounts then have no label.
	pub other_token: bool,
	/// Days from the escrow's end until the money can be taken back.
	pub refund_delay_days: i64,
}

/// Chain funding parameters returned for wallet signing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FundingPlanView {
	pub pool_id: String,
	pub escrow_address: String,
	pub vault_address: String,
	pub mint: String,
	pub arbiter: String,
	pub amount_per_payout: i64,
	pub max_payouts: i64,
	pub expires_at_unix: i64,
	pub refund_delay_seconds: i64,
	/// Base64 v0 wire transaction the creator's wallet signs and sends.
	#[serde(default)]
	pub unsigned_transaction: String,
}

/// An appeal visible to its participant or the reviewer queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppealItem {
	pub id: String,
	pub attempt_id: String,
	pub action_title: String,
	pub reason: String,
	pub status: AppealStatus,
	pub resolution_note: Option<String>,
	/// Whether accepting it is known to be refused, so that all the caller can do
	/// is reject it. Only said of an appeal that waits for their answer, where
	/// accepting can still be refused for a reason found later.
	#[serde(default)]
	pub accept_blocked: bool,
	/// Whether one of Verily's reviewers could still accept it, so that a
	/// rejection would end more than the caller's own part. Only said beside
	/// `accept_blocked`. An older server says nothing, which reads as no.
	#[serde(default)]
	pub reviewer_can_accept: bool,
	/// When it was sent. Only said of an appeal that waits for the caller's
	/// answer, like everything below, and never by an older server.
	#[serde(default)]
	pub sent_at_unix: Option<i64>,
	/// Until when the refused photo or recording is kept for whoever decides.
	/// Nothing when there is none, or when it's deleted already.
	#[serde(default)]
	pub proof_until_unix: Option<i64>,
	/// What accepting it would pay from the action's reward, such as `2 USDC`.
	/// Nothing when it wouldn't pay now, or when the server can't be sure.
	#[serde(default)]
	pub reward_label: Option<String>,
	/// Whether there are more after this one than the answer holds. Only said
	/// of the last one in it, whose id asks for the rest.
	#[serde(default)]
	pub more_follow: bool,
}

/// A rejected proof that an appeal is about, for whoever decides it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppealProof {
	pub id: String,
	pub kind: ProofKind,
	pub requirement: String,
	/// What the proof had to show.
	pub instructions: String,
	/// The word the person was asked to say in this recording.
	#[serde(default)]
	pub spoken_word: Option<String>,
	/// What Verily measured. A creator gets it for a recording only.
	#[serde(default)]
	pub measured: Option<ProofMeasurement>,
	/// Short-lived version-pinned URL, minted for this one request.
	#[serde(default)]
	pub media_review_url: Option<String>,
	/// Absolute expiry of the link in Unix milliseconds.
	#[serde(default)]
	pub media_expires_at_ms: Option<i64>,
}

impl std::fmt::Debug for AppealProof {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("AppealProof")
			.field("id", &self.id)
			.field("kind", &self.kind)
			.finish_non_exhaustive()
	}
}

/// Whether what the server says about a failure means that it can be over a
/// moment later, so that reading again may help. The words are Verily's own for
/// a part that is missing, and LeptosKit's for a database that didn't answer or
/// that was too busy. LeptosKit sends its two without a code, so a test in
/// `verily_backend` compares them with what the server really says.
#[must_use]
pub fn can_pass(said: &str) -> bool {
	matches!(
		said,
		"backendUnavailable"
			| "something went wrong; try again"
			| "the server was too busy to finish this; try again"
	)
}

/// The fewest characters a report or an appeal of a safety decision needs, so
/// that there is something to act on.
pub const MIN_SAFETY_TEXT_CHARS: usize = 10;
/// The most characters a report may have.
pub const MAX_REPORT_CHARS: usize = 1_000;
/// The most characters an appeal of a safety decision may have.
pub const MAX_SAFETY_APPEAL_CHARS: usize = 500;

/// `text` without the space around it, when it has at most `most` characters
/// and enough to act on.
#[must_use]
pub fn safety_text(text: &str, most: usize) -> Option<&str> {
	let text = text.trim();
	(MIN_SAFETY_TEXT_CHARS..=most)
		.contains(&text.chars().count())
		.then_some(text)
}

/// Why someone reported something. These are labels for a person to triage,
/// never an automated judgment that content is unsafe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReportCategory {
	Spam,
	Harassment,
	Hate,
	SexualExploitation,
	ChildSafety,
	Violence,
	SelfHarm,
	DangerousActivity,
	Privacy,
	Fraud,
	Other,
}

impl ReportCategory {
	/// Every category, in the order a report form lists them.
	pub const ALL: [Self; 11] = [
		Self::Spam,
		Self::Harassment,
		Self::Hate,
		Self::SexualExploitation,
		Self::ChildSafety,
		Self::Violence,
		Self::SelfHarm,
		Self::DangerousActivity,
		Self::Privacy,
		Self::Fraud,
		Self::Other,
	];

	/// The stored and wire name.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Spam => "spam",
			Self::Harassment => "harassment",
			Self::Hate => "hate",
			Self::SexualExploitation => "sexual_exploitation",
			Self::ChildSafety => "child_safety",
			Self::Violence => "violence",
			Self::SelfHarm => "self_harm",
			Self::DangerousActivity => "dangerous_activity",
			Self::Privacy => "privacy",
			Self::Fraud => "fraud",
			Self::Other => "other",
		}
	}

	/// Whether a report holds its target until a person has reviewed it.
	#[must_use]
	pub const fn holds_before_review(self) -> bool {
		!matches!(self, Self::Spam | Self::Harassment | Self::Other)
	}
}

/// Content report or moderation case row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModerationCaseRow {
	pub id: String,
	pub target_kind: String,
	pub target_id: String,
	pub reason: String,
	pub status: String,
	/// What the reporter wrote, for the reporter and staff only.
	pub notes: Option<String>,
	/// Whether this case is keeping its target out of use right now.
	#[serde(default)]
	pub held: bool,
	/// Whether the caller may appeal this decision now.
	#[serde(default)]
	pub can_appeal: bool,
	/// Whether the case is about the caller, or something of theirs. False for
	/// a case they only reported, and always false for staff.
	#[serde(default)]
	pub owned: bool,
	/// The name of what the case is about, for its owner only. Nothing when it
	/// no longer exists.
	#[serde(default)]
	pub title: Option<String>,
}

/// One case as staff see it, with every step taken so far.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModerationCaseDetail {
	pub case: ModerationCaseRow,
	/// What was reported, or nothing when it no longer exists.
	#[serde(default)]
	pub reported: Option<ReportedContent>,
	/// Whether the caller made the decision that is being appealed, so that
	/// someone else has to answer the appeal.
	#[serde(default)]
	pub decided_by_viewer: bool,
	pub audit: Vec<ModerationAuditItem>,
}

/// What a report is about, in the words other people see. Untrusted text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportedContent {
	pub title: String,
	pub text: Vec<String>,
}

/// One recorded step in a moderation case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModerationAuditItem {
	pub action: String,
	pub note: String,
	pub actor_id: String,
	pub created_at_unix: i64,
}

/// What an App's signing secret can do now, and so what its owner can do about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SigningSecretState {
	/// It signs calls, and its owner can rotate it.
	Signs,
	/// The App never had one, and its owner can issue the first.
	NotIssued,
	/// Nothing can sign for the App now, and its owner can't change that. A
	/// state that this build of the app doesn't know offers nothing either.
	#[serde(other)]
	Unavailable,
}

/// Partner integration app owned by a creator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppRow {
	pub id: String,
	pub name: String,
	pub slug: String,
	pub webhook_url: Option<String>,
	/// Whether it has a secret, even one that can't sign now. Only an app from
	/// before [`Self::signing_secret_state`] goes by this. An older server
	/// doesn't say, and can't test a webhook.
	#[serde(default)]
	pub webhook_signed: bool,
	/// What that secret can do. An older server doesn't say.
	#[serde(default)]
	pub signing_secret_state: Option<SigningSecretState>,
	/// The version of that secret. Each rotation adds one, and a secret from
	/// before there were versions is zero. An older server doesn't say.
	#[serde(default)]
	pub signing_secret_version: Option<i64>,
	/// Until when the secret before it signs too, while it does.
	#[serde(default)]
	pub previous_secret_until_unix: Option<i64>,
	pub active: bool,
	/// Whether Verily has stopped it for safety. An older server doesn't say.
	#[serde(default)]
	pub stopped: bool,
	pub key_prefix: String,
	#[serde(default)]
	pub keys: Vec<VerilyAppKey>,
	pub redirect_uris: Vec<String>,
}

/// Owner-visible key metadata. Neither the credential nor its hash is included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppKey {
	pub id: String,
	pub prefix: String,
	pub revoked: bool,
	/// When it was made. An older server doesn't say, and then it doesn't know
	/// of a last use either.
	#[serde(default)]
	pub created_at_unix: Option<i64>,
	/// When it last authenticated a request, to about a minute. `None` if no
	/// use is recorded, which says nothing about the time before Verily kept it.
	#[serde(default)]
	pub last_used_at_unix: Option<i64>,
	/// When it was revoked by itself. Revoking its App leaves this empty.
	#[serde(default)]
	pub revoked_at_unix: Option<i64>,
}

/// Created partner app with one-time API key and webhook HMAC secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppCreated {
	pub app: VerilyAppRow,
	pub api_key_once: String,
	pub webhook_secret_once: String,
}

impl std::fmt::Debug for VerilyAppCreated {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("VerilyAppCreated")
			.field("id", &self.app.id)
			.finish_non_exhaustive()
	}
}

/// Newly rotated partner API key (shown once).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppKeyRotated {
	pub key_id: String,
	pub api_key_once: String,
	pub key_prefix: String,
}

impl std::fmt::Debug for VerilyAppKeyRotated {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("VerilyAppKeyRotated")
			.field("key_id", &self.key_id)
			.finish_non_exhaustive()
	}
}

/// Returned only from the operation that replaces the signing secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppSecretRotated {
	pub webhook_secret_once: String,
}

impl std::fmt::Debug for VerilyAppSecretRotated {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("VerilyAppSecretRotated")
			.finish_non_exhaustive()
	}
}

/// Webhook delivery audit row for a partner app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppDeliveryRow {
	pub id: String,
	pub event_type: String,
	pub status: String,
	pub attempts: i64,
	pub last_status_code: Option<i64>,
	/// A code for why the last call got no answer, why Verily made none, or why
	/// the answer to a question didn't count although its status is 200. Any
	/// other status code speaks for itself. An older server doesn't say.
	#[serde(default)]
	pub failure: Option<String>,
	/// Which answer a question (`attempt.verify`) got: `accepted`, `rejected`,
	/// `pending`, `confirmed`, `expired` or `closed`. The last three tell what
	/// became of a `pending` one. `None` for an event, for a question that has
	/// none yet, and from an older server.
	#[serde(default)]
	pub answer: Option<String>,
	/// When it was first due. An older server doesn't say.
	#[serde(default)]
	pub created_at_unix: Option<i64>,
}

/// What became of one event that an App sent to confirm someone. It never says
/// whom the event was about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppConfirmation {
	pub id: String,
	/// The event's id, as the App sent it.
	pub event_id: String,
	pub accepted: bool,
	/// The code that the App's server got. A newer server may send one that this
	/// build doesn't know. `None` for a refusal from before there were codes.
	pub code: Option<String>,
	/// The action that an accepted event counted for. A refused event doesn't
	/// keep its action.
	pub action_title: Option<String>,
	pub received_at_unix: i64,
}

/// One proof that an App asked somebody for. It never says who answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppProofRequest {
	/// The request's id, as the App got it.
	pub id: String,
	pub kind: VerificationRequestKind,
	/// The App's own words.
	pub instructions: Option<String>,
	/// The status of its receipt now. `None` while it has no result. A newer
	/// server may send one that this build doesn't know.
	pub status: Option<String>,
	pub created_at_unix: i64,
}

/// One of a creator's own actions that their App confirms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerilyAppAction {
	pub id: String,
	/// The App's server and Verily name the action by this.
	pub action_key: String,
	pub title: String,
	/// Where the action stands, as its page and its creator's list say it.
	pub availability: ActionAvailability,
	/// When it opens or opened, if it has a date for that.
	pub opens_at_unix: Option<i64>,
	pub mode: ConfirmationMode,
}

/// What a partner's request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum VerificationRequestKind {
	Video,
	Photo,
	Audio,
	Location,
}

impl VerificationRequestKind {
	/// The name used in the partner API, in receipts, and in translations.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Video => "video",
			Self::Photo => "photo",
			Self::Audio => "audio",
			Self::Location => "location",
		}
	}
}

/// Where a partner's request stands for the person looking at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum VerificationRequestState {
	/// Nobody has answered it.
	Open,
	/// This person accepted it, and the proof is still to come.
	Accepted,
	/// The proof is in, and Verily or a person is checking it.
	Checking,
	Verified,
	Rejected,
	/// This person turned it down.
	Declined,
	Expired,
	/// Someone else answered it.
	Taken,
}

/// What to capture next for an accepted request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerificationRequestCapture {
	pub attempt_id: String,
	/// The optional check-in, until it is sent. It comes first, because the
	/// attempt can settle as soon as the proof is in.
	pub place: Option<String>,
	/// The check-in was sent from outside the place. The App will see that,
	/// and the proof itself still counts.
	#[serde(default)]
	pub outside_place: bool,
	pub proof: String,
}

/// A partner's request shown at `/r/:request`, before and after consent.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerificationRequestView {
	pub id: String,
	pub app_name: String,
	pub kind: VerificationRequestKind,
	/// The App's own words. Left out once someone else has answered.
	pub instructions: Option<String>,
	/// Whether Verily checks the instructions were met, or only the capture.
	pub checks_content: bool,
	/// The App learns inside or outside its place, never where.
	pub checks_place: bool,
	/// Whether the person says a word Verily picks while recording.
	pub spoken_word: bool,
	/// Whether the App may download the capture.
	pub shares_media: bool,
	pub state: VerificationRequestState,
	/// Set only while this person still has proof to send.
	pub capture: Option<VerificationRequestCapture>,
	pub expires_at_unix: i64,
}

impl std::fmt::Debug for VerificationRequestView {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("VerificationRequestView")
			.field("state", &self.state)
			.finish_non_exhaustive()
	}
}

/// A request after it was declined or finished, and the way back to the App.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerificationRequestAnswer {
	pub view: VerificationRequestView,
	/// A single navigation. It may carry a one-time code. `None` when the App
	/// no longer has that address registered.
	pub redirect_to: Option<String>,
}

impl std::fmt::Debug for VerificationRequestAnswer {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("VerificationRequestAnswer")
			.field("view", &self.view)
			.finish_non_exhaustive()
	}
}

/// The registered partner and destination shown for this browser session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppLinkView {
	pub app_id: String,
	pub app_name: String,
	pub redirect_uri: String,
	pub state: Option<String>,
	pub session_id: String,
	/// The App already knows this person, from an earlier link.
	#[serde(default)]
	pub already_linked: bool,
}

/// A single navigation. The address may contain a one-time code.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct AppLinkRedirect {
	pub redirect_to: String,
}

impl std::fmt::Debug for AppLinkRedirect {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("AppLinkRedirect([redacted])")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_app_and_its_calls_are_read_from_an_older_server() {
		let app: VerilyAppRow = serde_json::from_value(serde_json::json!({
			"id":"one", "name":"Hiker", "slug":"hiker", "active":true, "key_prefix":"vly_",
			"webhook_url":"https://hiker.example/verily", "keys":[], "redirect_uris":[]
		}))
		.unwrap();
		// That server can't send a test, so nothing offers one.
		assert!(!app.webhook_signed);
		assert_eq!(app.signing_secret_state, None);
		assert!(!app.stopped);
		let call: VerilyAppDeliveryRow = serde_json::from_value(serde_json::json!({
			"id":"one", "event_type":"attempt.verified", "status":"failed", "attempts":12,
			"last_status_code":null
		}))
		.unwrap();
		assert_eq!(call.failure, None);
		assert_eq!(call.answer, None);
	}

	#[test]
	fn a_secret_in_a_newer_state_offers_nothing() {
		for (sent, read) in [
			("signs", SigningSecretState::Signs),
			("not_issued", SigningSecretState::NotIssued),
			("unavailable", SigningSecretState::Unavailable),
			("a_state_of_tomorrow", SigningSecretState::Unavailable),
		] {
			let state: SigningSecretState = serde_json::from_value(sent.into()).unwrap();
			assert_eq!(state, read, "{sent}");
		}
		let sent = serde_json::to_value(SigningSecretState::Unavailable).unwrap();
		assert_eq!(sent, "unavailable");
	}

	#[test]
	fn an_appeal_from_an_older_server_promises_no_reviewer() {
		let mut appeal = serde_json::json!({
			"id":"one", "attempt_id":"two", "action_title":"River", "reason":"Look again.",
			"status":"pending", "resolution_note":null, "accept_blocked":true
		});
		let old: AppealItem = serde_json::from_value(appeal.clone()).unwrap();
		assert!(old.accept_blocked && !old.reviewer_can_accept);
		// It doesn't say when it was sent, what accepting it pays, or whether more
		// follow either.
		assert_eq!((old.sent_at_unix, old.proof_until_unix), (None, None));
		assert_eq!(old.reward_label, None);
		assert!(!old.more_follow);
		appeal["reviewer_can_accept"] = serde_json::json!(true);
		appeal["sent_at_unix"] = serde_json::json!(1);
		appeal["proof_until_unix"] = serde_json::json!(2);
		appeal["reward_label"] = serde_json::json!("2 USDC");
		appeal["more_follow"] = serde_json::json!(true);
		let new: AppealItem = serde_json::from_value(appeal.clone()).unwrap();
		assert!(new.accept_blocked && new.reviewer_can_accept);
		// An older app still reads the field it knows, and it stays true.
		assert_eq!(serde_json::to_value(&new).unwrap(), appeal);
	}

	#[test]
	fn an_older_build_still_reads_a_request_of_a_newer_kind() {
		let request = |change: serde_json::Value, outcome: &str| {
			serde_json::json!({
				"id":"one", "agent_name":"Claude", "status":"confirmed", "title":"Fill a bag",
				"change":change, "action_id":"act", "outcome":outcome,
				"created_at_unix":0, "expires_at_unix":1
			})
		};
		let known = serde_json::json!({"kind":"pause", "action_id":"act", "title":"Fill a bag"});
		let requests: Vec<AgentRequestView> = serde_json::from_value(serde_json::json!([
			request(
				serde_json::json!({"kind":"transfer", "to":"someone"}),
				"transferred"
			),
			request(known, "paused"),
		]))
		.unwrap();
		assert_eq!(requests[0].title, "Fill a bag");
		assert_eq!((&requests[0].change, requests[0].outcome), (&None, None));
		assert_eq!(requests[1].outcome, Some(AgentRequestOutcome::Paused));
		assert!(matches!(
			requests[1].change,
			Some(AgentChange::Pause { .. })
		));
	}

	#[test]
	fn the_server_names_the_action_a_change_is_about() {
		let pause = |id: &str, title: &str| AgentChange::Pause {
			action_id: id.into(),
			title: title.into(),
		};
		let mut change = pause("ACT", "First words");
		change.set_action("act".into(), "Better words".into());
		assert_eq!(change, pause("act", "Better words"));
	}

	#[test]
	fn older_action_answers_still_parse_and_say_nothing_they_do_not_know() {
		let old = serde_json::json!({
			"id": "river", "title": "River", "summary": "", "creator": "Verily",
			"place_name": "", "radius_meters": 0,
			"proofs": [{"id": "photo", "kind": "photo", "title": "Photo", "live": true}],
			"reward_label": "2 USDC", "rewarded": true, "funded": true
		});
		let detail: ActionDetail = serde_json::from_value(old.clone()).unwrap();
		assert_eq!(detail.payouts_remaining, None);
		assert_eq!(detail.proofs[0].instructions, None);
		assert_eq!(detail.availability, None);
		assert_eq!((&detail.opens_at, &detail.closes_at), (&None, &None));
		assert_eq!(detail.recurrence, None);
		assert_eq!(detail.uptake, None);
		assert!(!detail.viewer_is_creator);

		// Every field an older client reads keeps its name and value.
		let new = serde_json::to_value(&detail).unwrap();
		for (field, value) in old.as_object().unwrap() {
			assert_eq!(&new[field], value, "{field}");
		}
	}

	#[test]
	fn an_older_row_says_nothing_it_does_not_know_and_a_missing_count_is_zero() {
		let mut row = serde_json::json!({
			"id": "river", "title": "River", "rewarded": false, "funded": false, "live": true
		});
		let old: DraftRow = serde_json::from_value(row.clone()).unwrap();
		assert_eq!(old.uptake, None);
		assert!(!old.has_escrow);
		assert_eq!((old.availability, old.opens_at_unix), (None, None));
		assert!(!old.closed_for_good);
		assert_eq!(old.blocked_by, None);
		let sent = serde_json::to_value(&old).unwrap();
		for field in [
			"uptake",
			"availability",
			"closed_for_good",
			"blocked_by",
			"opens_at_unix",
		] {
			assert!(sent.get(field).is_none(), "{field}");
		}

		for (reason, block) in [
			("closed", DraftBlock::Closed),
			("reward_ended", DraftBlock::RewardEnded),
			("app_unavailable", DraftBlock::AppUnavailable),
			("app_unavailable_locked", DraftBlock::AppUnavailableLocked),
			("funding_unsettled", DraftBlock::FundingUnsettled),
			// One reason nobody knows here doesn't lose the whole list.
			("a_later_reason", DraftBlock::Other),
		] {
			row["blocked_by"] = serde_json::json!(reason);
			let new: DraftRow = serde_json::from_value(row.clone()).unwrap();
			assert_eq!(new.blocked_by, Some(block));
		}
		row["closed_for_good"] = serde_json::json!(true);
		row["availability"] = serde_json::json!("not_yet_open");
		row["opens_at_unix"] = serde_json::json!(1_798_318_800);
		row["uptake"] = serde_json::json!({"people_started": 2, "later": true});
		let new: DraftRow = serde_json::from_value(row).unwrap();
		assert_eq!(
			(new.availability, new.opens_at_unix),
			(Some(ActionAvailability::NotYetOpen), Some(1_798_318_800))
		);
		assert!(new.closed_for_good);
		assert_eq!(
			new.uptake,
			Some(ActionUptake {
				people_started: 2,
				..ActionUptake::default()
			})
		);
	}

	#[test]
	fn legacy_drafts_have_no_rules_and_checks_refuse_arbitrary_parameters() {
		let json = serde_json::to_value(DraftInput::blank()).unwrap();
		assert!(json.get("proof_rules").is_none());
		assert!(
			serde_json::from_value::<DraftInput>(json)
				.unwrap()
				.proof_rules
				.is_empty()
		);
		for bad in [
			serde_json::json!({"type":"standard", "prompt":"Use a different prompt."}),
			serde_json::json!({"type":"media", "prompt":"Show the gate."}),
			serde_json::json!({"type":"media", "prompt":"Show the gate.", "local_check":null, "model":"override"}),
			serde_json::json!({"type":"media", "prompt":"Show the gate.", "local_check":null, "tools":[]}),
			serde_json::json!({"type":"media", "prompt":"Show the gate.", "local_check":{
				"task":"gesture", "label":"Thumb_Up", "min_score":0.8, "min_frames":1,
				"url":"https://invalid.example/model"
			}}),
			serde_json::json!({"type":"repetitions", "movement":"squats", "repetitions":10, "prompt":"Replace this check."}),
			serde_json::json!({"type":"partner", "app_id":"abc", "mode":"unknown"}),
		] {
			assert!(serde_json::from_value::<ProofCheck>(bad).is_err());
		}
		assert!(
			serde_json::from_value::<RecordingRule>(serde_json::json!({
				"min_seconds":3,"max_seconds":10,"spoken_word":true,"word":"chosen"
			}))
			.is_err()
		);
	}

	#[test]
	fn phone_motion_is_optional_on_older_records_and_strict_when_present() {
		let draft = DraftInput::blank();
		let json = serde_json::to_value(&draft).unwrap();
		assert!(json.get("motion").is_none());
		assert_eq!(serde_json::from_value::<DraftInput>(json).unwrap(), draft);
		for invalid in [
			serde_json::json!({"kind":"rotation","repetitions":-1}),
			serde_json::json!({"kind":"shake","repetitions":1.5}),
			serde_json::json!({"kind":"stillness","seconds":10,"repetitions":2}),
			serde_json::json!({"kind":"phone_toss","repetitions":1}),
		] {
			assert!(serde_json::from_value::<PhoneMotion>(invalid).is_err());
		}
	}

	#[test]
	fn a_draft_keeps_its_older_shape_and_a_published_action_says_where_it_stands() {
		let json = serde_json::to_value(DraftInput::blank()).unwrap();
		assert!(json.get("status").is_none());
		assert_eq!(
			serde_json::from_value::<DraftInput>(json).unwrap().status,
			DraftStatus::Draft
		);
		for (status, name) in [
			(DraftStatus::Live, "live"),
			(DraftStatus::Paused, "paused"),
			(DraftStatus::Completed, "completed"),
		] {
			let draft = DraftInput {
				status,
				..DraftInput::blank()
			};
			let json = serde_json::to_value(&draft).unwrap();
			assert_eq!(json["status"], name);
			assert_eq!(serde_json::from_value::<DraftInput>(json).unwrap(), draft);
		}
	}

	#[test]
	fn older_attempt_records_do_not_offer_an_appeal() {
		let row: AttemptRow = serde_json::from_value(serde_json::json!({
			"id": "attempt", "action_title": "Visit the market", "status": "rejected"
		}))
		.unwrap();
		assert_eq!(row.appeal, AppealStatus::Unavailable);
	}

	#[test]
	fn a_report_or_an_appeal_needs_enough_words_and_not_too_many() {
		assert_eq!(safety_text("  0123456789\n", 500), Some("0123456789"));
		assert_eq!(safety_text("  012345678  ", 500), None);
		let most = "é".repeat(MAX_SAFETY_APPEAL_CHARS);
		assert_eq!(safety_text(&most, MAX_SAFETY_APPEAL_CHARS), Some(&*most));
		assert_eq!(
			safety_text(&format!("{most}é"), MAX_SAFETY_APPEAL_CHARS),
			None
		);
	}

	#[test]
	fn appeal_reasons_are_bounded_by_characters_and_allow_paragraphs() {
		assert!(valid_appeal_reason(
			"  Please check the last ten seconds.\nThank you.  "
		));
		assert!(valid_appeal_reason(&"é".repeat(MAX_APPEAL_REASON_CHARS)));
		assert!(!valid_appeal_reason(
			&"é".repeat(MAX_APPEAL_REASON_CHARS + 1)
		));
		for reason in [
			"",
			" \n\t ",
			"please\0look",
			"please\rlook",
			"please\u{7f}look",
		] {
			assert!(!valid_appeal_reason(reason), "{reason:?}");
		}
	}

	#[test]
	fn a_text_that_cannot_be_sent_says_why() {
		for (text, problem) in [
			("  four\n\t ", None),
			(" \r\n ", Some(TextProblem::Empty)),
			("ééééé", Some(TextProblem::TooLong { by: 1 })),
			("a\0b", Some(TextProblem::Unsendable)),
			// Both are wrong, and the length is said first.
			("a\0bcd", Some(TextProblem::TooLong { by: 1 })),
		] {
			assert_eq!(text_problem(text, 4), problem, "{text:?}");
		}
	}
}
