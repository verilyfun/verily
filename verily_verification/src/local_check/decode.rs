//! Turns a proof into model input with `ffmpeg` and `ffprobe`.
//!
//! The file came from a participant, so each run gets an argument list and no
//! shell, no secrets in its environment, local files only, and a limit on its
//! time, its output and the size of the pictures it decodes.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use mediapipe::MpImage;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::time::Instant;
use tokio::time::timeout_at;

use super::MAX_FRAMES;
use super::Unavailable;

/// What the sound model listens at.
pub(super) const SAMPLE_RATE: u32 = 16_000;
/// Past the five minutes a rule may ask for, so that a recording that is too
/// long is measured as too long.
const MAX_AUDIO_SECONDS: usize = 302;
/// The first video track that is not a cover picture. The track that is
/// measured has to be the track that is judged, and left alone `ffmpeg` picks
/// the one with the most pixels.
const VIDEO_TRACK: &str = "V:0";
/// The longest side of a frame the picture models see.
const MAX_SIDE: usize = 640;
/// The largest picture that is decoded at all, above any phone's camera.
const MAX_PIXELS: &str = "210000000";
/// Room for the packet times of a five-minute video.
const MAX_TIMES_BYTES: usize = 2 * 1024 * 1024;
/// One run of a decoder.
const RUN_LIMIT: Duration = Duration::from_secs(20);
/// Every run for one proof, well inside the ten minutes a check may take.
const TOTAL_LIMIT: Duration = Duration::from_secs(90);

/// The photo, upright and at most 640 pixels on the longer side.
pub(super) async fn photo(media: &Path) -> Result<MpImage, Unavailable> {
	// A phone can store one photo as many tiles, so `ffmpeg` chooses here.
	frame_at(media, None, Instant::now() + TOTAL_LIMIT)
		.await?
		.ok_or(Unavailable::MediaDecode)
}

/// Frames spread evenly over the whole video, upright and at most 640 pixels
/// on the longer side, and its length.
pub(super) async fn video(media: &Path) -> Result<(Vec<MpImage>, Duration), Unavailable> {
	let deadline = Instant::now() + TOTAL_LIMIT;
	let length = video_length(media, deadline).await?;
	let times = sample_times(length.as_secs_f64());
	let mut frames = Vec::with_capacity(times.len());
	for time in times {
		// A video can still end before its last packet says it does.
		if let Some(frame) = frame_at(media, Some(time), deadline).await? {
			frames.push(frame);
		}
	}
	if frames.is_empty() {
		return Err(Unavailable::MediaDecode);
	}
	Ok((frames, length))
}

/// Mono sound at [`SAMPLE_RATE`], and its length. Sound after
/// [`MAX_AUDIO_SECONDS`] is not read.
pub(super) async fn audio(media: &Path) -> Result<(Vec<f32>, Duration), Unavailable> {
	let seconds = MAX_AUDIO_SECONDS.to_string();
	let rate = SAMPLE_RATE.to_string();
	let mut arguments = input(media);
	arguments.extend(["-t", &seconds, "-vn", "-ac", "1", "-ar", &rate].map(OsStr::new));
	arguments.extend(["-f", "f32le", "pipe:1"].map(OsStr::new));
	let limit = MAX_AUDIO_SECONDS * SAMPLE_RATE as usize * size_of::<f32>();
	let pcm = run("ffmpeg", &arguments, limit, Instant::now() + TOTAL_LIMIT).await?;
	let (samples, _) = pcm.as_chunks::<4>();
	if samples.is_empty() {
		return Err(Unavailable::MediaDecode);
	}
	let length = Duration::from_secs(samples.len() as u64) / SAMPLE_RATE;
	let samples = samples.iter().map(|bytes| f32::from_le_bytes(*bytes));
	Ok((samples.collect(), length))
}

fn input(media: &Path) -> Vec<&OsStr> {
	let mut arguments = [
		"-nostdin",
		"-v",
		"error",
		"-protocol_whitelist",
		"file,pipe",
	]
	.map(OsStr::new)
	.to_vec();
	arguments.extend([OsStr::new("-max_pixels"), OsStr::new(MAX_PIXELS)]);
	arguments.extend([OsStr::new("-i"), media.as_os_str()]);
	arguments
}

/// The middle of each of [`MAX_FRAMES`] equal parts of the video, so that the
/// beginning and the end both count and a dark first frame does not.
fn sample_times(seconds: f64) -> Vec<f64> {
	if seconds <= 0.0 {
		return vec![0.0];
	}
	(0..MAX_FRAMES)
		.map(|part| seconds * (part as f64 + 0.5) / MAX_FRAMES as f64)
		.collect()
}

/// The time from the first frame to the last. A recording from a browser has
/// no length in its header, so this reads the packets instead.
async fn video_length(media: &Path, deadline: Instant) -> Result<Duration, Unavailable> {
	let mut arguments = ["-v", "error", "-protocol_whitelist", "file"]
		.map(OsStr::new)
		.to_vec();
	arguments.extend(["-select_streams", VIDEO_TRACK].map(OsStr::new));
	arguments.extend(["-show_entries", "packet=pts_time"].map(OsStr::new));
	arguments.extend(["-of", "csv=print_section=0"].map(OsStr::new));
	arguments.push(media.as_os_str());
	let listed = run("ffprobe", &arguments, MAX_TIMES_BYTES, deadline).await?;
	let listed = String::from_utf8(listed).map_err(|_| Unavailable::MediaDecode)?;
	let (first, last) = listed
		.split(['\n', ','])
		.filter_map(|time| time.trim().parse::<f64>().ok())
		.filter(|time| time.is_finite())
		.fold((f64::INFINITY, f64::NEG_INFINITY), |(first, last), time| {
			(first.min(time), last.max(time))
		});
	// Without a single packet the last is before the first, which is no length.
	Duration::try_from_secs_f64(last - first).map_err(|_| Unavailable::MediaDecode)
}

/// The frame at `time` in a video, or the photo. `ffmpeg` turns the picture
/// upright and says how large it came out, which the size stored in the file
/// does not when a phone was held sideways.
async fn frame_at(
	media: &Path,
	time: Option<f64>,
	deadline: Instant,
) -> Result<Option<MpImage>, Unavailable> {
	let time = time.map(|time| format!("{time:.3}"));
	let track = format!("0:{VIDEO_TRACK}");
	let scale = format!(
		"scale=w='min({MAX_SIDE},iw)':h='min({MAX_SIDE},ih)':\
		 force_original_aspect_ratio=decrease:force_divisible_by=2"
	);
	let mut arguments = Vec::new();
	if let Some(time) = &time {
		arguments.extend(["-ss", time].map(OsStr::new));
	}
	arguments.extend(input(media));
	if time.is_some() {
		arguments.extend(["-map", &track].map(OsStr::new));
	}
	arguments.extend(["-frames:v", "1", "-an", "-vf", &scale].map(OsStr::new));
	arguments.extend(["-c:v", "ppm", "-pix_fmt", "rgb24"].map(OsStr::new));
	arguments.extend(["-f", "image2pipe", "pipe:1"].map(OsStr::new));
	let picture = run("ffmpeg", &arguments, MAX_SIDE * MAX_SIDE * 3 + 64, deadline).await?;
	if picture.is_empty() {
		return Ok(None);
	}
	parse_ppm(&picture)
		.map(Some)
		.ok_or(Unavailable::MediaDecode)
}

/// `P6`, the size, `255`, then the pixels.
fn parse_ppm(picture: &[u8]) -> Option<MpImage> {
	let mut parts = picture.splitn(4, |byte| *byte == b'\n');
	if parts.next()? != b"P6" {
		return None;
	}
	let (width, height) = std::str::from_utf8(parts.next()?).ok()?.split_once(' ')?;
	if parts.next()? != b"255" {
		return None;
	}
	let pixels = parts.next()?.to_vec();
	MpImage::from_srgb(width.parse().ok()?, height.parse().ok()?, pixels).ok()
}

/// Runs a decoder and returns what it wrote. The process is killed when it
/// takes too long or writes more than `limit` bytes. Its messages are thrown
/// away, because they can repeat text from the file.
async fn run(
	program: &str,
	arguments: &[&OsStr],
	limit: usize,
	deadline: Instant,
) -> Result<Vec<u8>, Unavailable> {
	let mut command = Command::new(program);
	command
		.args(arguments)
		.env_clear()
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.kill_on_drop(true);
	if let Some(path) = std::env::var_os("PATH") {
		command.env("PATH", path);
	}
	let mut child = command.spawn().map_err(|_| Unavailable::Decoder)?;
	let stdout = child.stdout.take().ok_or(Unavailable::Decoder)?;
	let deadline = deadline.min(Instant::now() + RUN_LIMIT);
	timeout_at(deadline, async {
		let mut written = Vec::new();
		let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
		stdout.take(cap).read_to_end(&mut written).await.ok()?;
		if written.len() > limit {
			return None;
		}
		child.wait().await.ok()?.success().then_some(written)
	})
	.await
	.ok()
	.flatten()
	.ok_or(Unavailable::MediaDecode)
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;

	/// A folder of its own for each test, removed afterwards.
	struct Folder(PathBuf);

	impl Folder {
		fn new(name: &str) -> Self {
			let path = std::env::temp_dir().join(format!(
				"verily-decode-{name}-{}-{:?}",
				std::process::id(),
				std::thread::current().id()
			));
			std::fs::create_dir_all(&path).unwrap();
			Self(path)
		}

		/// Renders a file with `ffmpeg`, which every supported host has.
		fn render(&self, name: &str, arguments: &[&str]) -> PathBuf {
			let path = self.0.join(name);
			let done = std::process::Command::new("ffmpeg")
				.args(["-nostdin", "-v", "error", "-y"])
				.args(arguments)
				.arg(&path)
				.status()
				.expect("ffmpeg must be installed to run these tests");
			assert!(done.success());
			path
		}
	}

	impl Drop for Folder {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	/// A few frames of a video, which can go missing at its end.
	const FRAMES: Duration = Duration::from_millis(200);
	const PATTERN: &str = "testsrc=size=1280x720:rate=15:duration=3";

	fn size(frame: &MpImage) -> (u32, u32) {
		(frame.width(), frame.height())
	}

	#[tokio::test]
	async fn a_video_is_sampled_from_its_start_to_its_end() {
		let folder = Folder::new("samples");
		// Black for its first two thirds, white for the last one.
		let video = folder.render(
			"late.mp4",
			&[
				"-f",
				"lavfi",
				"-i",
				"color=black:size=320x240:rate=15:duration=20",
				"-f",
				"lavfi",
				"-i",
				"color=white:size=320x240:rate=15:duration=10",
				"-filter_complex",
				"[0][1]concat",
				"-pix_fmt",
				"yuv420p",
			],
		);
		let (seen, length) = super::video(&video).await.unwrap();
		assert_eq!(seen.len(), 30);
		assert!(
			length.abs_diff(Duration::from_secs(30)) < FRAMES,
			"{length:?}"
		);
		let bright = seen.iter().filter(|frame| frame.data()[0] > 200).count();
		assert_eq!(bright, 10, "a third of the video is white");
	}

	#[tokio::test]
	async fn a_browser_recording_has_no_length_and_is_sampled_all_the_same() {
		let folder = Folder::new("browser");
		let video = folder.render(
			"live.webm",
			&[
				"-f",
				"lavfi",
				"-i",
				"testsrc=size=160x120:rate=15:duration=3",
				"-c:v",
				"libvpx",
				"-live",
				"1",
				"-f",
				"webm",
			],
		);
		let (seen, length) = super::video(&video).await.unwrap();
		assert_eq!(seen.len(), 30);
		assert!(
			length.abs_diff(Duration::from_secs(3)) < FRAMES,
			"{length:?}"
		);
	}

	/// A file can hold a short plain track beside a long, larger one. Judging
	/// one and measuring the other would let the second stand in for the first.
	#[tokio::test]
	async fn the_track_that_is_measured_is_the_track_that_is_judged() {
		let folder = Folder::new("tracks");
		let two = folder.render(
			"two.mp4",
			&[
				"-f",
				"lavfi",
				"-i",
				"color=black:size=160x120:rate=15:duration=2",
				"-f",
				"lavfi",
				"-i",
				"color=white:size=640x480:rate=15:duration=8",
				"-map",
				"0:v",
				"-map",
				"1:v",
				"-pix_fmt",
				"yuv420p",
			],
		);
		let (seen, length) = super::video(&two).await.unwrap();
		assert!(
			length.abs_diff(Duration::from_secs(2)) < FRAMES,
			"{length:?}"
		);
		assert!(seen.iter().all(|frame| size(frame) == (160, 120)));
		assert!(seen.iter().all(|frame| frame.data()[0] < 50));
	}

	#[tokio::test]
	async fn frames_keep_their_shape_and_stand_upright() {
		let folder = Folder::new("upright");
		let wide = folder.render(
			"wide.mp4",
			&["-f", "lavfi", "-i", PATTERN, "-pix_fmt", "yuv420p"],
		);
		assert_eq!(size(&super::video(&wide).await.unwrap().0[0]), (640, 360));

		// A phone held upright stores a sideways picture and a note to turn it.
		let turned = folder.render(
			"turned.mp4",
			&[
				"-display_rotation",
				"90",
				"-i",
				wide.to_str().unwrap(),
				"-c",
				"copy",
			],
		);
		assert_eq!(size(&super::video(&turned).await.unwrap().0[0]), (360, 640));

		let small = folder.render(
			"small.png",
			&[
				"-f",
				"lavfi",
				"-i",
				"testsrc=size=200x100:rate=1:duration=1",
				"-frames:v",
				"1",
			],
		);
		let photo = photo(&small).await.unwrap();
		assert_eq!(size(&photo), (200, 100), "a small photo is not enlarged");
	}

	#[tokio::test]
	async fn sound_is_mono_at_the_models_rate_and_knows_when_it_is_too_long() {
		let folder = Folder::new("sound");
		let short = folder.render(
			"short.wav",
			&[
				"-f",
				"lavfi",
				"-i",
				"sine=frequency=440:sample_rate=44100:duration=2",
				"-ac",
				"2",
			],
		);
		let (samples, length) = audio(&short).await.unwrap();
		assert_eq!((samples.len(), length.as_secs()), (32_000, 2));

		let long = folder.render(
			"long.m4a",
			&[
				"-f",
				"lavfi",
				"-i",
				"sine=frequency=440:sample_rate=16000:duration=310",
			],
		);
		let (samples, length) = audio(&long).await.unwrap();
		assert_eq!((samples.len(), length.as_secs()), (302 * 16_000, 302));
	}

	#[tokio::test]
	async fn a_file_that_is_not_media_or_points_elsewhere_is_never_judged() {
		let folder = Folder::new("hostile");
		let junk = folder.0.join("junk.mp4");
		std::fs::write(&junk, b"not a video").unwrap();
		assert_eq!(video(&junk).await, Err(Unavailable::MediaDecode));
		assert_eq!(photo(&junk).await, Err(Unavailable::MediaDecode));
		assert_eq!(audio(&junk).await, Err(Unavailable::MediaDecode));

		// A playlist would have the decoder fetch whatever address it names.
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		listener.set_nonblocking(true).unwrap();
		let playlist = folder.0.join("list.m3u8");
		let address = listener.local_addr().unwrap();
		std::fs::write(
			&playlist,
			format!("#EXTM3U\n#EXTINF:1,\nhttp://{address}/secret.ts\n#EXT-X-ENDLIST\n"),
		)
		.unwrap();
		assert!(video(&playlist).await.is_err());
		assert!(photo(&playlist).await.is_err());
		assert!(listener.accept().is_err(), "the decoder called out");
	}

	#[tokio::test]
	async fn a_decoder_is_stopped_when_it_writes_too_much_or_takes_too_long() {
		let folder = Folder::new("limits");
		let sound = folder.render(
			"tone.wav",
			&["-f", "lavfi", "-i", "sine=frequency=440:duration=1"],
		);
		let mut arguments = input(&sound);
		arguments.extend(["-f", "f32le", "pipe:1"].map(OsStr::new));
		let soon = Instant::now() + RUN_LIMIT;
		assert_eq!(
			run("ffmpeg", &arguments, 100, soon).await,
			Err(Unavailable::MediaDecode)
		);
		assert_eq!(
			run("sleep", &[OsStr::new("30")], 100, Instant::now()).await,
			Err(Unavailable::MediaDecode)
		);
		assert_eq!(
			run("verily-no-such-decoder", &[], 100, soon).await,
			Err(Unavailable::Decoder)
		);
	}

	#[test]
	fn samples_sit_inside_the_video() {
		let times = sample_times(30.0);
		assert_eq!(times.len(), 30);
		assert!((times[0] - 0.5).abs() < 1e-9 && (times[29] - 29.5).abs() < 1e-9);
		assert_eq!(sample_times(0.0), [0.0]);
	}
}
