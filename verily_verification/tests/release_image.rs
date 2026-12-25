//! The release image carries what the server's replay looks for.

use std::fs;
use std::path::PathBuf;

use mediapipe::native::NATIVE_ARTIFACTS;
use verily_shared::LocalCheckTask;
use verily_verification::local_check::model_pin_for;

fn repository_file(path: &str) -> String {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
	fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

#[test]
fn the_install_script_pins_the_library_this_version_was_built_for() {
	let script = repository_file("tool/install_mediapipe.sh");
	for target in ["linux-x64", "macos-arm64"] {
		let artifact = NATIVE_ARTIFACTS
			.iter()
			.find(|artifact| artifact.target == target)
			.unwrap();
		let (release, archive) = artifact.url.rsplit_once('/').unwrap();
		assert!(script.contains(&format!("release=\"{release}\"\n")));
		assert!(
			script.contains(&format!(
				"archive=\"{archive}\"\n\tchecksum=\"{}\"\n",
				artifact.sha256
			)),
			"tool/install_mediapipe.sh must install {} with SHA-256 {}",
			artifact.url,
			artifact.sha256
		);
	}
}

#[test]
fn the_image_holds_every_model_under_the_name_the_server_opens() {
	let dockerfile = repository_file("Dockerfile");
	for task in [
		LocalCheckTask::Gesture,
		LocalCheckTask::Object,
		LocalCheckTask::Sound,
	] {
		let pin = model_pin_for(task);
		assert!(
			dockerfile.contains(&format!(
				"--output {}.model \\\n       {} \\\n",
				pin.sha256, pin.url
			)),
			"the Dockerfile must save {} as {}.model",
			pin.url,
			pin.sha256
		);
	}
	assert!(dockerfile.contains("VERILY_LOCAL_CHECK_MODEL_CACHE=/app/local-check-models"));
	assert!(dockerfile.contains("MEDIAPIPE_LIBRARY_PATH=/opt/mediapipe/libmediapipe.so"));
}
