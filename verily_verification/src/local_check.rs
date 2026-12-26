//! `MediaPipe` local checks: what a creator may ask for, and the server's
//! replay of it over the sealed proof.
//!
//! The replay uses the models that `mediapipe::models` pins by SHA-256,
//! `libmediapipe`, and `ffmpeg`. A host without one of them answers
//! [`LocalCheckReplay::Unavailable`], and the AI policy or a person decides.

mod decode;
mod models;

use std::future::Future;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

use mediapipe::AudioBuffer;
use mediapipe::AudioClassifierOptions;
use mediapipe::Category;
use mediapipe::ClassifierOptions;
use mediapipe::GestureRecognizerOptions;
use mediapipe::MpImage;
use mediapipe::ObjectDetectorOptions;
use mediapipe::RunningMode;
use mediapipe::models::ModelPin;
use mediapipe::models::efficientdet_lite0_pin;
use mediapipe::models::gesture_recognizer_pin;
use mediapipe::models::yamnet_pin;
use mediapipe::native::NativeRuntime;
use verily_shared::ActionLocalCheck;
use verily_shared::LocalCheckModelView;
use verily_shared::LocalCheckTask;

use self::models::ModelStore;

/// `verifier_type` of a decision that the replay made, and `provider_name` of
/// its vote.
pub const VERIFIER: &str = "mediapipe-local-check";
/// The replay found what the rule asks for.
pub const MATCHED: &str = "local_check_matched";
/// The replay ran and did not find it.
pub const NOT_MATCHED: &str = "local_check_not_matched";
/// The replay could not run or could not tell, so a person decides.
pub const REPLAY_UNAVAILABLE: &str = "mp_replay_unavailable";
/// The replay's own vote, when frames it could not read would have decided.
pub const FRAMES_MISSING: &str = "mp_frames_missing";

pub const MIN_SCORE: f64 = 0.3;
pub const MAX_SCORE: f64 = 0.99;
pub const MIN_FRAMES: i64 = 1;
pub const MAX_FRAMES: i64 = 30;

pub const GESTURE_LABELS: &[&str] = &[
	"Closed_Fist",
	"Open_Palm",
	"Pointing_Up",
	"Thumb_Down",
	"Thumb_Up",
	"Victory",
	"ILoveYou",
];

pub const OBJECT_LABELS: &[&str] = &[
	"person",
	"bicycle",
	"car",
	"motorcycle",
	"airplane",
	"bus",
	"train",
	"truck",
	"boat",
	"traffic light",
	"fire hydrant",
	"stop sign",
	"parking meter",
	"bench",
	"bird",
	"cat",
	"dog",
	"horse",
	"sheep",
	"cow",
	"elephant",
	"bear",
	"zebra",
	"giraffe",
	"backpack",
	"umbrella",
	"handbag",
	"tie",
	"suitcase",
	"frisbee",
	"skis",
	"snowboard",
	"sports ball",
	"kite",
	"baseball bat",
	"baseball glove",
	"skateboard",
	"surfboard",
	"tennis racket",
	"bottle",
	"wine glass",
	"cup",
	"fork",
	"knife",
	"spoon",
	"bowl",
	"banana",
	"apple",
	"sandwich",
	"orange",
	"broccoli",
	"carrot",
	"hot dog",
	"pizza",
	"donut",
	"cake",
	"chair",
	"couch",
	"potted plant",
	"bed",
	"dining table",
	"toilet",
	"tv",
	"laptop",
	"mouse",
	"remote",
	"keyboard",
	"cell phone",
	"microwave",
	"oven",
	"toaster",
	"sink",
	"refrigerator",
	"book",
	"clock",
	"vase",
	"scissors",
	"teddy bear",
	"hair drier",
	"toothbrush",
];

pub const SOUND_LABELS: &[&str] = &[
	"Clapping",
	"Finger snapping",
	"Whistling",
	"Applause",
	"Laughter",
	"Cough",
	"Sneeze",
	"Bell",
	"Doorbell",
	"Knock",
	"Dog",
	"Bark",
	"Cat",
	"Meow",
	"Bird",
	"Chirp, tweet",
	"Crowing, cock-a-doodle-doo",
	"Siren",
	"Alarm clock",
	"Typing",
	"Water tap, faucet",
	"Guitar",
	"Piano",
	"Drum",
	"Whistle",
];

/// Pinned MediaPipe model metadata for a [`LocalCheckTask`].
#[must_use]
pub fn model_pin_for(task: LocalCheckTask) -> ModelPin {
	match task {
		LocalCheckTask::Gesture => gesture_recognizer_pin(),
		LocalCheckTask::Object => efficientdet_lite0_pin(),
		LocalCheckTask::Sound => yamnet_pin(),
	}
}

/// Allowed category labels for a [`LocalCheckTask`].
#[must_use]
pub const fn allowed_labels_for(task: LocalCheckTask) -> &'static [&'static str] {
	match task {
		LocalCheckTask::Gesture => GESTURE_LABELS,
		LocalCheckTask::Object => OBJECT_LABELS,
		LocalCheckTask::Sound => SOUND_LABELS,
	}
}

/// Server-published model descriptor sent to phones for on-device guidance.
#[must_use]
pub fn model_view_for(task: LocalCheckTask) -> LocalCheckModelView {
	let pin = model_pin_for(task);
	LocalCheckModelView {
		model_id: pin.id,
		url: pin.url,
		sha256: pin.sha256,
		byte_length: pin.byte_length as i64,
	}
}

/// Validate a creator-configured local check against bounds and allowlisted labels.
pub fn validate_local_check(check: &ActionLocalCheck) -> Result<(), &'static str> {
	if !allowed_labels_for(check.task).contains(&check.label.as_str()) {
		return Err("local_check_label_not_allowed");
	}
	if !check.min_score.is_finite() || check.min_score < MIN_SCORE || check.min_score > MAX_SCORE {
		return Err("local_check_score_out_of_bounds");
	}
	if check.min_frames < MIN_FRAMES || check.min_frames > MAX_FRAMES {
		return Err("local_check_frames_out_of_bounds");
	}
	Ok(())
}

/// The verifier text the server writes for a check whose creator added no
/// words. Labels come from the allow-list, so no creator text reaches a model.
#[must_use]
pub fn verification_prompt(check: &ActionLocalCheck) -> String {
	let label = check.label.replace('_', " ").to_lowercase();
	match check.task {
		LocalCheckTask::Gesture => format!(
			"Verify that a real hand clearly makes the \"{label}\" gesture in this live capture."
		),
		LocalCheckTask::Object => {
			format!("Verify that a real {label} is clearly visible in this live capture.")
		}
		LocalCheckTask::Sound => {
			format!("Verify that this live recording clearly contains the sound: {label}.")
		}
	}
}

/// Why a replay could not run. The code is stable and safe to persist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
	/// `libmediapipe` is not installed here, or refused the model.
	Runtime,
	ModelDownload,
	ModelDigest,
	/// The proof could not be copied where the decoder can read it.
	Evidence,
	/// `ffmpeg` or `ffprobe` is not installed here.
	Decoder,
	MediaDecode,
	Replay,
}

impl Unavailable {
	#[must_use]
	pub const fn code(self) -> &'static str {
		match self {
			Self::Runtime => "mp_runtime_unavailable",
			Self::ModelDownload => "mp_model_download_failed",
			Self::ModelDigest => "mp_model_digest_mismatch",
			Self::Evidence => "mp_evidence_unreadable",
			Self::Decoder => "mp_decoder_unavailable",
			Self::MediaDecode => "mp_media_decode_failed",
			Self::Replay => "mp_replay_failed",
		}
	}
}

/// What one replay produced.
#[derive(Debug, Clone, PartialEq)]
pub enum LocalCheckReplay {
	Scored {
		/// The label's best score in each sampled frame or audio window, in order.
		scores: Vec<f32>,
		/// How many of the moments it looks at had no frame to score.
		missing: usize,
		/// How long the recording runs. `None` for a photo.
		length: Option<Duration>,
	},
	/// Nothing was judged.
	Unavailable(Unavailable),
}

impl LocalCheckReplay {
	/// Whether enough frames or windows reached the rule's score. `None` when
	/// the replay could not run, or when the missing frames could have made the
	/// difference.
	#[must_use]
	pub fn matched(&self, check: &ActionLocalCheck) -> Option<bool> {
		let Self::Scored {
			scores, missing, ..
		} = self
		else {
			return None;
		};
		// An empty rule would accept anything, so it accepts nothing.
		let Some(needed) = usize::try_from(check.min_frames).ok().filter(|n| *n > 0) else {
			return Some(false);
		};
		let matching = scores
			.iter()
			.filter(|score| f64::from(**score) >= check.min_score)
			.count();
		if matching < needed && matching + missing >= needed {
			return None;
		}
		Some(matching >= needed)
	}

	/// The highest score. `None` when the replay could not run.
	#[must_use]
	pub fn confidence(&self) -> Option<f64> {
		let Self::Scored { scores, .. } = self else {
			return None;
		};
		let best = scores.iter().copied().fold(0.0_f32, f32::max);
		Some(f64::from(best).clamp(0.0, 1.0))
	}

	/// How long the recording runs. `None` for a photo, or when the replay
	/// could not run.
	#[must_use]
	pub const fn length(&self) -> Option<Duration> {
		match self {
			Self::Scored { length, .. } => *length,
			Self::Unavailable(_) => None,
		}
	}
}

/// The answer of a [`LocalCheckReplayer`].
pub type ReplayFuture<'a> = Pin<Box<dyn Future<Output = LocalCheckReplay> + Send + 'a>>;

/// Runs a pinned model over a copy of the sealed proof. A trait so that tests
/// can script what the model saw.
pub trait LocalCheckReplayer: Send + Sync {
	/// Scores `check`'s label in every sampled frame or window of `media`.
	/// A missing runtime, model or decoder is an answer, never a verdict.
	fn replay<'a>(
		&'a self,
		check: &'a ActionLocalCheck,
		media: &'a Path,
		mime_type: &'a str,
	) -> ReplayFuture<'a>;
}

/// Replays with `libmediapipe` and `ffmpeg`, using exactly the pinned models.
#[derive(Debug)]
pub struct MediaPipeReplayer {
	models: ModelStore,
	runtime: Option<NativeRuntime>,
}

impl MediaPipeReplayer {
	/// Loads `libmediapipe` from `MEDIAPIPE_LIBRARY_PATH` or the system's
	/// library folders, and keeps models in `model_dir`.
	#[must_use]
	pub fn new(model_dir: impl Into<PathBuf>) -> Self {
		Self {
			models: ModelStore::new(model_dir),
			runtime: runtime(),
		}
	}

	/// Whether `libmediapipe` is loaded on this host.
	#[must_use]
	pub const fn is_runtime_available(&self) -> bool {
		self.runtime.is_some()
	}

	async fn scores(
		&self,
		check: &ActionLocalCheck,
		media: &Path,
		mime_type: &str,
	) -> Result<LocalCheckReplay, Unavailable> {
		validate_local_check(check).map_err(|_| Unavailable::Replay)?;
		let runtime = self.runtime.clone().ok_or(Unavailable::Runtime)?;
		let model = self.models.load(&model_pin_for(check.task)).await?;
		let photo = mime_type.trim().to_ascii_lowercase().starts_with("image/");
		let (input, missing, length) = match check.task {
			LocalCheckTask::Sound => {
				let (samples, length) = decode::audio(media).await?;
				(Input::Sound(samples), 0, Some(length))
			}
			LocalCheckTask::Gesture | LocalCheckTask::Object if photo => {
				(Input::Frames(vec![decode::photo(media).await?]), 0, None)
			}
			LocalCheckTask::Gesture | LocalCheckTask::Object => {
				let video = decode::video(media).await?;
				(
					Input::Frames(video.frames),
					video.missing,
					Some(video.length),
				)
			}
		};
		let check = check.clone();
		let scores = tokio::task::spawn_blocking(move || infer(&runtime, &model, &check, input))
			.await
			.map_err(|_| Unavailable::Replay)??;
		Ok(LocalCheckReplay::Scored {
			scores,
			missing,
			length,
		})
	}
}

impl LocalCheckReplayer for MediaPipeReplayer {
	fn replay<'a>(
		&'a self,
		check: &'a ActionLocalCheck,
		media: &'a Path,
		mime_type: &'a str,
	) -> ReplayFuture<'a> {
		Box::pin(async move {
			self.scores(check, media, mime_type)
				.await
				.unwrap_or_else(LocalCheckReplay::Unavailable)
		})
	}
}

/// The library, loaded once and never unloaded: its worker threads outlive the
/// tasks, and taking the code away from under them crashes the process.
fn runtime() -> Option<NativeRuntime> {
	static RUNTIME: OnceLock<Option<NativeRuntime>> = OnceLock::new();
	RUNTIME
		.get_or_init(|| NativeRuntime::load_default().ok())
		.clone()
}

enum Input {
	Frames(Vec<MpImage>),
	Sound(Vec<f32>),
}

/// Runs the model. It is created for one replay and closed afterwards. One
/// frame that fails leaves the whole replay without an answer, because a
/// missing score would count against the participant.
fn infer(
	runtime: &NativeRuntime,
	model: &Path,
	check: &ActionLocalCheck,
	input: Input,
) -> Result<Vec<f32>, Unavailable> {
	// No score threshold: the best score is worth keeping when nothing passes.
	let classifier = ClassifierOptions {
		category_allowlist: vec![check.label.clone()],
		..ClassifierOptions::default()
	};
	match (check.task, input) {
		(LocalCheckTask::Gesture, Input::Frames(frames)) => {
			let options = GestureRecognizerOptions {
				running_mode: RunningMode::Image,
				num_hands: 2,
				canned_gestures: classifier,
				..GestureRecognizerOptions::default()
			};
			let mut recognizer = runtime
				.create_gesture_recognizer(model, &options)
				.map_err(|_| Unavailable::Runtime)?;
			frames
				.iter()
				.map(|frame| {
					let seen = recognizer
						.recognize_image(frame, 0)
						.map_err(|_| Unavailable::Replay)?;
					Ok(best(seen.gestures.into_iter().flatten(), &check.label))
				})
				.collect()
		}
		(LocalCheckTask::Object, Input::Frames(frames)) => {
			let options = ObjectDetectorOptions {
				running_mode: RunningMode::Image,
				classifier: ClassifierOptions {
					max_results: 5,
					..classifier
				},
			};
			let mut detector = runtime
				.create_object_detector(model, &options)
				.map_err(|_| Unavailable::Runtime)?;
			frames
				.iter()
				.map(|frame| {
					let seen = detector
						.detect_image(frame, 0)
						.map_err(|_| Unavailable::Replay)?;
					let categories = seen.detections.into_iter().flat_map(|d| d.categories);
					Ok(best(categories, &check.label))
				})
				.collect()
		}
		(LocalCheckTask::Sound, Input::Sound(samples)) => {
			let mut listener = runtime
				.create_audio_classifier(model, &AudioClassifierOptions { classifier })
				.map_err(|_| Unavailable::Runtime)?;
			let heard = listener
				.classify(&AudioBuffer {
					sample_rate_hz: f64::from(decode::SAMPLE_RATE),
					channels: 1,
					samples,
				})
				.map_err(|_| Unavailable::Replay)?;
			let windows = heard.results.into_iter().map(|window| {
				let categories = window.heads.into_iter().flat_map(|head| head.categories);
				best(categories, &check.label)
			});
			Ok(windows.collect())
		}
		_ => Err(Unavailable::Replay),
	}
}

fn best(categories: impl IntoIterator<Item = Category>, label: &str) -> f32 {
	categories
		.into_iter()
		.filter(|category| category.category_name.as_deref() == Some(label))
		.map(|category| category.score)
		.fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn catalog_pins_and_label_counts_match_verily_evidence() {
		assert_eq!(GESTURE_LABELS.len(), 7);
		assert_eq!(OBJECT_LABELS.len(), 80);
		assert_eq!(SOUND_LABELS.len(), 25);
		for task in [
			LocalCheckTask::Gesture,
			LocalCheckTask::Object,
			LocalCheckTask::Sound,
		] {
			model_pin_for(task).validate().expect("valid pin");
		}
	}

	#[test]
	fn validation_rejects_unlisted_labels_and_out_of_range_bounds() {
		let ok = ActionLocalCheck {
			task: LocalCheckTask::Object,
			label: "sports ball".to_owned(),
			min_score: 0.5,
			min_frames: 3,
		};
		assert!(validate_local_check(&ok).is_ok());

		let bad_label = ActionLocalCheck {
			label: "unicorn".to_owned(),
			..ok.clone()
		};
		assert_eq!(
			validate_local_check(&bad_label),
			Err("local_check_label_not_allowed")
		);

		let bad_score = ActionLocalCheck {
			min_score: 0.1,
			..ok.clone()
		};
		assert_eq!(
			validate_local_check(&bad_score),
			Err("local_check_score_out_of_bounds")
		);
	}

	fn thumbs_up(min_score: f64, min_frames: i64) -> ActionLocalCheck {
		ActionLocalCheck {
			task: LocalCheckTask::Gesture,
			label: "Thumb_Up".to_owned(),
			min_score,
			min_frames,
		}
	}

	#[test]
	fn a_match_needs_enough_frames_at_the_score() {
		let replay = LocalCheckReplay::Scored {
			scores: vec![0.1, 0.61, 0.59, 0.9],
			missing: 0,
			length: Some(Duration::from_secs(4)),
		};
		assert_eq!(replay.matched(&thumbs_up(0.6, 2)), Some(true));
		assert_eq!(replay.matched(&thumbs_up(0.6, 3)), Some(false));
		assert_eq!(replay.matched(&thumbs_up(0.95, 1)), Some(false));
		assert_eq!(replay.matched(&thumbs_up(0.6, 0)), Some(false));
		assert!((replay.confidence().unwrap() - 0.9).abs() < 1e-6);
		assert_eq!(replay.length(), Some(Duration::from_secs(4)));
	}

	#[test]
	fn a_frame_that_is_missing_neither_counts_nor_costs_the_match() {
		let replay = LocalCheckReplay::Scored {
			scores: vec![0.9, 0.9, 0.1],
			missing: 2,
			length: Some(Duration::from_secs(4)),
		};
		for (frames, expected) in [
			(2, Some(true)),
			(3, None),
			(4, None),
			(5, Some(false)),
			(0, Some(false)),
		] {
			let check = thumbs_up(0.6, frames);
			assert_eq!(replay.matched(&check), expected, "{frames} frames");
		}
	}

	#[test]
	fn a_replay_that_did_not_run_has_no_opinion() {
		let replay = LocalCheckReplay::Unavailable(Unavailable::Runtime);
		assert_eq!(replay.matched(&thumbs_up(0.6, 1)), None);
		assert_eq!(replay.confidence(), None);
		assert_eq!(replay.length(), None);

		let silent = LocalCheckReplay::Scored {
			scores: Vec::new(),
			missing: 0,
			length: Some(Duration::from_secs(4)),
		};
		assert_eq!(silent.matched(&thumbs_up(0.6, 1)), Some(false));
	}

	#[test]
	fn the_servers_own_words_pass_the_policy_it_holds_creators_to() {
		for task in [
			LocalCheckTask::Gesture,
			LocalCheckTask::Object,
			LocalCheckTask::Sound,
		] {
			for label in allowed_labels_for(task) {
				let prompt = verification_prompt(&ActionLocalCheck {
					task,
					label: (*label).to_owned(),
					min_score: 0.5,
					min_frames: 1,
				});
				assert!(
					crate::model_input::validate_verification_policy(&prompt).is_ok(),
					"{prompt}"
				);
			}
		}
	}

	#[tokio::test]
	async fn a_host_without_the_library_never_gives_a_verdict() {
		let replayer = MediaPipeReplayer {
			models: ModelStore::new("/nonexistent"),
			runtime: None,
		};
		let check = thumbs_up(0.6, 1);
		let answer = replayer
			.replay(&check, Path::new("/nonexistent"), "image/jpeg")
			.await;
		assert_eq!(answer, LocalCheckReplay::Unavailable(Unavailable::Runtime));
	}
}
