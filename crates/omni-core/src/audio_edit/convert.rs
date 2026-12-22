//! Optional local FFmpeg adapter. No shell, input playlists, network protocols,
//! or user-supplied filter expressions. Write into a private staging directory
//! and publish by hard link so existing files can never be replaced.
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    EditWav,
    Wav(u32),
    Flac,
    TaggedFlac,
    Aac,
    Mp3,
    Opus,
    ExtractAac,
    RemuxM4a,
    Artwork,
    Json,
}

impl Target {
    fn extension(self) -> &'static str {
        match self {
            Self::EditWav | Self::Wav(_) => "wav",
            Self::Flac | Self::TaggedFlac => "flac",
            Self::Aac | Self::RemuxM4a => "m4a",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::ExtractAac => "aac",
            Self::Artwork => "png",
            Self::Json => "json",
        }
    }
}

pub struct Stage(PathBuf);
impl Stage {
    pub fn new(parent: &Path) -> Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for _ in 0..100 {
            let path = parent.join(format!(
                ".omni-audio-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        bail!("Cannot create audio staging directory")
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        ensure!(
            Path::new(name).file_name() == Some(name.as_ref()),
            "Invalid staging name"
        );
        let path = self.0.join(name);
        fs::write(&path, bytes)?;
        Ok(path)
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn publish(staged: &Path, source: &Path, target: Target) -> Result<PathBuf> {
    let stem = source.file_stem().context("Missing source name")?;
    for serial in 1..=1000 {
        let mut name = OsString::from(stem);
        name.push("-copy");
        if serial > 1 {
            name.push(format!("-{serial}"));
        }
        name.push(format!(".{}", target.extension()));
        let dest = source.with_file_name(name);
        match fs::hard_link(staged, &dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("No available sibling filename")
}

pub fn available() -> bool {
    tool("ffmpeg").is_ok()
}

fn tool(name: &str) -> Result<Command> {
    let path = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        .into_iter()
        .map(|root| Path::new(root).join(name))
        .find(|path| path.is_file())
        .with_context(|| format!("{name} unavailable. Install FFmpeg for this format."))?;
    let mut cmd = Command::new(path);
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "wav,flac,mp3,ogg,mov,aac,aiff,caf",
        ]);
    Ok(cmd)
}

fn run(
    mut command: Command,
    output: &Path,
    max_bytes: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let start = Instant::now();
    let mut child = command.spawn()?;
    loop {
        let size = fs::metadata(output).map(|m| m.len()).unwrap_or(0);
        if size >= max_bytes || cancelled() || start.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Audio job cancelled or exceeded its time or size limit");
        }
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Audio tool could not process this stream");
            ensure!(
                (1..max_bytes).contains(&fs::metadata(output)?.len()),
                "Empty or oversized audio result"
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

pub fn probe(source: &Path, cancelled: &dyn Fn() -> bool) -> Result<serde_json::Value> {
    let stage = Stage::new(&std::env::temp_dir())?;
    let json = stage.0.join("probe.json");
    let mut cmd = tool("ffprobe")?;
    cmd.args([
        "-show_format",
        "-show_streams",
        "-show_chapters",
        "-of",
        "json",
        "-i",
    ])
    .arg(source.canonicalize()?)
    .stdout(fs::File::create(&json)?);
    run(cmd, &json, 2 * 1024 * 1024, cancelled)?;
    Ok(serde_json::from_slice(&fs::read(json)?)?)
}

pub struct Conversion {
    pub target: Target,
    pub stream: usize,
    pub solo: Option<usize>,
    pub range_ms: Option<(u64, u64)>,
    pub tags: Option<[String; 3]>,
}

impl Conversion {
    pub fn execute(
        &self,
        source: &Path,
        stage: &Stage,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PathBuf> {
        let mut cmd = tool("ffmpeg")?;
        let output = stage.0.join(format!("audio.{}", self.target.extension()));
        let limit = if self.target == Target::EditWav {
            super::MAX_EDIT_BYTES
        } else {
            512 * 1024 * 1024
        };
        cmd.args(["-nostdin", "-n", "-xerror", "-i"])
            .arg(source.canonicalize()?);
        if self.target == Target::Artwork {
            cmd.args(["-map", "0:v:0", "-frames:v", "1", "-c:v", "png"]);
        } else {
            cmd.arg("-map").arg(format!("0:a:{}", self.stream));
            if let Some(solo) = self.solo {
                cmd.arg("-af").arg(format!("pan=mono|c0=c{solo}"));
            }
            if let Some((a, b)) = self.range_ms {
                ensure!(a < b, "Empty clip");
                cmd.arg("-ss")
                    .arg(format!("{:.3}", a as f64 / 1000.0))
                    .arg("-t")
                    .arg(format!("{:.3}", (b - a) as f64 / 1000.0));
            }
            let encoder = match self.target {
                Target::EditWav | Target::Wav(0..=16) => "pcm_s16le",
                Target::Wav(17..=24) => "pcm_s24le",
                Target::Wav(_) => "pcm_s32le",
                Target::Flac | Target::TaggedFlac => "flac",
                Target::Aac => "aac",
                Target::Mp3 => "libmp3lame",
                Target::Opus => "libopus",
                Target::ExtractAac | Target::RemuxM4a => "copy",
                _ => bail!("Unsupported audio conversion"),
            };
            cmd.args(["-c:a", encoder]);
            if self.target == Target::RemuxM4a {
                cmd.args(["-bsf:a", "aac_adtstoasc"]);
            }
        }
        if let Some(values) = &self.tags {
            for (key, value) in ["title", "artist", "album"].into_iter().zip(values) {
                ensure!(value.len() <= 4096, "Tag exceeds 4096 bytes");
                cmd.arg("-metadata").arg(format!("{key}={value}"));
            }
        }
        cmd.args([
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-bitexact",
            "-fs",
        ])
        .arg(limit.to_string())
        .arg(&output);
        run(cmd, &output, limit, cancelled)?;
        if self.target == Target::EditWav {
            let info = super::WavInfo::inspect(fs::File::open(&output)?)?;
            info.check_edit(fs::metadata(&output)?.len())?;
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sibling_creation_never_replaces_a_source_or_previous_copy() {
        let root = Stage::new(&std::env::temp_dir()).unwrap();
        let input = root.write("sound.mp3", b"disk").unwrap();
        let staged = root.write("clip.wav", b"new").unwrap();
        let existing = root.write("sound-copy.wav", b"keep").unwrap();
        let out = publish(&staged, &input, Target::EditWav).unwrap();
        assert!(out.ends_with("sound-copy-2.wav"));
        assert_eq!(fs::read(input).unwrap(), b"disk");
        assert_eq!(fs::read(existing).unwrap(), b"keep");
        assert_eq!(fs::read(out).unwrap(), b"new");
    }

    #[test]
    #[ignore = "requires FFmpeg with the AAC, libopus, FLAC and libmp3lame encoders"]
    fn local_codec_round_trips_when_ffmpeg_is_installed() {
        let root = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = crate::audio_edit::AudioBuffer::new(48000, 1, vec![0.1; 24000])
            .encode_wav_pcm16()
            .unwrap();
        let input = root.write("misnamed.mp3", &wav).unwrap();
        for (target, codec) in [
            (Target::Flac, "flac"),
            (Target::Aac, "aac"),
            (Target::Mp3, "mp3"),
            (Target::Opus, "opus"),
        ] {
            let stage = Stage::new(&root.0).unwrap();
            let mut job = Conversion {
                target,
                stream: 0,
                solo: None,
                range_ms: None,
                tags: None,
            };
            let path = job.execute(&input, &stage, &|| false).unwrap();
            let report = probe(&path, &|| false).unwrap();
            assert_eq!(report["streams"][0]["codec_name"], codec);
            job.target = Target::EditWav;
            let result = job.execute(&path, &stage, &|| false).unwrap();
            assert!(
                crate::audio_edit::AudioBuffer::decode_wav_pcm16(&fs::read(result).unwrap())
                    .unwrap()
                    .frame_count()
                    > 20000
            );
        }
        assert_eq!(fs::read(input).unwrap(), wav);
    }
}
