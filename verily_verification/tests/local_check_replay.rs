//! Replays Google's public sample media with the real `MediaPipe` runtime.
//!
//! Run it on a host that has the runtime and `ffmpeg`:
//!
//! ```sh
//! tool/install_mediapipe.sh /tmp/mediapipe
//! MEDIAPIPE_LIBRARY_PATH=/tmp/mediapipe/libmediapipe.so \
//!   cargo test -p verily_verification --test local_check_replay -- --ignored
//! ```
//!
//! The models come from `VERILY_LOCAL_CHECK_MODEL_CACHE`, or are downloaded
//! once. The samples are pinned by SHA-256 and never committed.

use std::path::Path;
use std::path::PathBuf;

use verily_shared::ActionLocalCheck;
use verily_shared::LocalCheckTask;
use verily_verification::binding::sha256_hex;
use verily_verification::local_check::LocalCheckReplay;
use verily_verification::local_check::LocalCheckReplayer as _;
use verily_verification::local_check::MediaPipeReplayer;

const THUMBS_UP: (&str, &str) = (
	"https://storage.googleapis.com/mediapipe-tasks/gesture_recognizer/thumbs_up.jpg",
	"2aee0e3a69ba5f0d3287597e61d265f4f3ac2a44ccec198dddd2639b0c8ef7ba",
);
const CAT_AND_DOG: (&str, &str) = (
	"https://storage.googleapis.com/mediapipe-tasks/object_detector/cat_and_dog.jpg",
	"cfa90c34bb93021165e48bd22cfc20dbbb0440ff638a54878939bf30d362e824",
);
const SPEECH: (&str, &str) = (
	"https://storage.googleapis.com/mediapipe-assets/speech_16000_hz_mono.wav",
	"71caf50b8757d6ab9cad5eae4d36669d3c20c225a51660afd7fe0dc44cdb74f6",
);

fn folder() -> PathBuf {
	PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// The sample at `url`, downloaded once.
async fn sample((url, digest): (&str, &str)) -> PathBuf {
	let path = folder().join(digest);
	if std::fs::read(&path).is_ok_and(|bytes| sha256_hex(&bytes) == digest) {
		return path;
	}
	let bytes = reqwest::get(url).await.unwrap().bytes().await.unwrap();
	assert_eq!(
		sha256_hex(&bytes),
		digest,
		"{url} no longer matches its pin"
	);
	std::fs::write(&path, &bytes).unwrap();
	path
}

fn replayer() -> MediaPipeReplayer {
	let models = std::env::var_os("VERILY_LOCAL_CHECK_MODEL_CACHE")
		.map_or_else(|| folder().join("models"), PathBuf::from);
	let replayer = MediaPipeReplayer::new(models);
	assert!(
		replayer.is_runtime_available(),
		"set MEDIAPIPE_LIBRARY_PATH to the library that tool/install_mediapipe.sh installs"
	);
	replayer
}

fn rule(task: LocalCheckTask, label: &str, min_score: f64, min_frames: i64) -> ActionLocalCheck {
	ActionLocalCheck {
		task,
		label: label.to_owned(),
		min_score,
		min_frames,
	}
}

/// Replays, prints the scores for `docs/verification.md`, and says whether
/// the rule was met.
async fn matches(check: ActionLocalCheck, media: &Path, mime_type: &str) -> bool {
	let replay = replayer().replay(&check, media, mime_type).await;
	let LocalCheckReplay::Scored { scores, .. } = &replay else {
		panic!("the replay did not run: {replay:?}");
	};
	let passing = scores.iter().filter(|s| f64::from(**s) >= check.min_score);
	println!(
		"{:?} {}: best {:.2}, {} of {} at or above {}",
		check.task,
		check.label,
		replay.confidence().unwrap(),
		passing.count(),
		scores.len(),
		check.min_score,
	);
	replay.matched(&check).unwrap()
}

#[tokio::test]
#[ignore = "needs the MediaPipe runtime, ffmpeg and the network"]
async fn a_photo_is_matched_by_the_gesture_it_shows() {
	let photo = sample(THUMBS_UP).await;
	let gesture = |label| rule(LocalCheckTask::Gesture, label, 0.6, 1);
	assert!(matches(gesture("Thumb_Up"), &photo, "image/jpeg").await);
	assert!(!matches(gesture("Victory"), &photo, "image/jpeg").await);
}

#[tokio::test]
#[ignore = "needs the MediaPipe runtime, ffmpeg and the network"]
async fn every_sampled_frame_of_a_video_is_scored() {
	let photo = sample(THUMBS_UP).await;
	let video = folder().join("thumbs-up.mp4");
	let made = std::process::Command::new("ffmpeg")
		.args(["-nostdin", "-v", "error", "-y", "-loop", "1", "-i"])
		.arg(&photo)
		.args(["-t", "2", "-r", "15", "-pix_fmt", "yuv420p"])
		.arg(&video)
		.status()
		.unwrap();
	assert!(made.success());
	// All 30 moments a rule may ask for can be met.
	let gesture = rule(LocalCheckTask::Gesture, "Thumb_Up", 0.6, 30);
	assert!(matches(gesture, &video, "video/mp4").await);
}

#[tokio::test]
#[ignore = "needs the MediaPipe runtime, ffmpeg and the network"]
async fn a_photo_is_matched_by_the_things_in_it() {
	let photo = sample(CAT_AND_DOG).await;
	let thing = |label| rule(LocalCheckTask::Object, label, 0.5, 1);
	assert!(matches(thing("dog"), &photo, "image/jpeg").await);
	assert!(matches(thing("cat"), &photo, "image/jpeg").await);
	assert!(!matches(thing("bicycle"), &photo, "image/jpeg").await);
}

#[tokio::test]
#[ignore = "needs the MediaPipe runtime, ffmpeg and the network"]
async fn a_recording_of_speech_has_no_clapping_in_it() {
	let recording = sample(SPEECH).await;
	let sound = rule(LocalCheckTask::Sound, "Clapping", 0.3, 1);
	assert!(!matches(sound, &recording, "audio/wav").await);
}
