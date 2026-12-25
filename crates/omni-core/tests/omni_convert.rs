//! `omni-convert` as a script sees it (#647): real subprocesses over temporary
//! fixtures.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct Box_ {
    dir: tempfile::TempDir,
}

impl Box_ {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn png(&self, name: &str, side: u32) -> PathBuf {
        let path = self.path(name);
        image::RgbaImage::from_fn(side, side, |x, y| {
            image::Rgba([(x % 251) as u8, (y % 241) as u8, ((x * y) % 239) as u8, 255])
        })
        .save(&path)
        .unwrap();
        path
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// Every entry, hidden staging folders included.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omni-convert"));
        command
            .args(args)
            .current_dir(self.dir.path())
            // Never the user's own presets.
            .env("HOME", self.path("home"));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Run with `--json`, asserting the exit code.
    fn json(&self, code: i32, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        let output = self.run(&args);
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}\n{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
        assert_eq!(value["exit_code"], code);
        value
    }
}

fn format_of(path: &Path) -> image::ImageFormat {
    image::ImageReader::open(path)
        .unwrap()
        .with_guessed_format()
        .unwrap()
        .format()
        .unwrap()
}

#[test]
fn lists_formats_engines_and_presets() {
    let fx = Box_::new();
    let formats = fx.json(0, &["list-formats"]);
    let formats = formats["formats"].as_array().unwrap();
    let png = formats.iter().find(|f| f["key"] == "png").unwrap();
    assert!(png["targets"].as_array().unwrap().contains(&"jpg".into()));
    assert!(formats.iter().any(|f| f["key"] == "alac"));

    let engines = fx.json(0, &["list-engines"]);
    assert_eq!(engines["engines"].as_array().unwrap().len(), 11);

    let presets = fx.json(0, &["list-presets"]);
    let names: Vec<&str> = presets["presets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Lossless WebP") && names.contains(&"Images to PDF"));

    let plain = fx.run(&["list-presets"]);
    assert!(String::from_utf8_lossy(&plain.stdout).contains("Lossless WebP"));
    assert!(fx.names().is_empty(), "listing writes nothing");
}

#[test]
fn a_corrupt_presets_file_falls_back_to_builtins_and_is_left_alone() {
    let fx = Box_::new();
    let file = fx.write("presets.toml", "not [ toml");
    let presets = fx.json(0, &["list-presets", "--presets", "presets.toml"]);
    assert!(!presets["presets"].as_array().unwrap().is_empty());
    assert!(
        presets["warnings"][0]
            .as_str()
            .unwrap()
            .contains("presets.toml")
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "not [ toml");
}

#[test]
fn dry_run_names_outputs_and_notes_without_writing() {
    let fx = Box_::new();
    fx.png("a.png", 16);
    fx.png("b.png", 16);
    let before = fx.names();
    let value = fx.json(
        0,
        &["convert", "a.png", "b.png", "--to", "jpg", "--dry-run"],
    );
    let planned = value["planned"].as_array().unwrap();
    assert_eq!(planned.len(), 2);
    assert!(planned[0]["output"].as_str().unwrap().ends_with("a.jpg"));
    assert!(!value["notes"].as_array().unwrap().is_empty());
    assert_eq!(fx.names(), before);
}

#[test]
fn converts_one_file_and_a_batch_with_options_and_an_output_folder() {
    let fx = Box_::new();
    fx.png("a.png", 64);
    let value = fx.json(0, &["convert", "a.png", "--to", "jpg"]);
    assert_eq!(value["results"][0]["status"], "written");
    assert_eq!(format_of(&fx.path("a.jpg")), image::ImageFormat::Jpeg);

    fx.png("b.png", 64);
    std::fs::create_dir(fx.path("out")).unwrap();
    fx.json(
        0,
        &[
            "convert",
            "a.png",
            "b.png",
            "--to",
            "jpg",
            "--output-dir",
            "out",
            "--opt",
            "fit=max",
            "--opt",
            "fit_size=20x20",
        ],
    );
    for name in ["out/a.jpg", "out/b.jpg"] {
        assert_eq!(image::image_dimensions(fx.path(name)).unwrap(), (20, 20));
    }
    assert_eq!(fx.names(), ["a.jpg", "a.png", "b.png", "out"]);
}

#[test]
fn converts_svg_like_the_app() {
    let fx = Box_::new();
    fx.write(
        "a.svg",
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"20\"/>",
    );
    fx.json(0, &["convert", "a.svg", "--to", "png"]);
    fx.json(0, &["convert", "a.svg", "--to", "pdf"]);
    assert!(
        std::fs::read(fx.path("a.pdf"))
            .unwrap()
            .starts_with(b"%PDF-")
    );
}

#[test]
fn an_existing_destination_refuses_the_whole_run() {
    let fx = Box_::new();
    fx.png("a.png", 16);
    fx.png("b.png", 16);
    fx.write("b.jpg", "mine");
    for extra in [&["--dry-run"][..], &[]] {
        let mut args = vec!["convert", "a.png", "b.png", "--to", "jpg"];
        args.extend(extra);
        let value = fx.json(4, &args);
        assert!(
            value["error"].as_str().unwrap().contains("b.jpg"),
            "{value}"
        );
    }
    assert_eq!(std::fs::read_to_string(fx.path("b.jpg")).unwrap(), "mine");
    assert_eq!(fx.names(), ["a.png", "b.jpg", "b.png"]);

    // The app's numbering is opt-in.
    fx.json(
        0,
        &["convert", "b.png", "--to", "jpg", "--number-collisions"],
    );
    assert!(fx.path("b-1.jpg").is_file());
    assert_eq!(std::fs::read_to_string(fx.path("b.jpg")).unwrap(), "mine");
}

#[test]
fn two_inputs_wanting_one_name_are_refused() {
    let fx = Box_::new();
    fx.png("a.png", 16);
    image::open(fx.path("a.png"))
        .unwrap()
        .save(fx.path("a.bmp"))
        .unwrap();
    fx.json(4, &["convert", "a.png", "a.bmp", "--to", "jpg"]);
    assert!(!fx.path("a.jpg").exists());
}

#[test]
fn bad_requests_exit_2_and_write_nothing() {
    let fx = Box_::new();
    fx.png("a.png", 16);
    for args in [
        &["convert", "a.png"][..],
        &["convert", "--to", "jpg"],
        &["convert", "a.png", "--to", "nope"],
        &["convert", "a.png", "--to", "jpg", "--opt", "bogus=1"],
        &["convert", "a.png", "--to", "jpg", "--opt", "quality=high"],
        &["convert", "a.png", "--to", "jpg", "--opt", "quality=900"],
        &["convert", "a.png", "--to", "jpg", "--opt", "quality"],
        &["convert", "a.png", "--to", "jpg", "--output-dir", "missing"],
        &["convert", "a.png", "--to", "jpg", "--frobnicate"],
        &["run-preset", "No Such Preset", "a.png"],
        &["explode"],
    ] {
        let value = fx.json(2, args);
        assert!(!value["error"].as_str().unwrap().is_empty());
    }
    assert_eq!(fx.names(), ["a.png"]);
    let plain = fx.run(&["convert", "a.png", "--to", "nope"]);
    assert_eq!(plain.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&plain.stderr).contains("nope"));
}

#[test]
fn a_partial_batch_failure_exits_1_and_names_the_file() {
    let fx = Box_::new();
    fx.png("good.png", 16);
    fx.write("bad.png", "not a picture");
    let value = fx.json(
        1,
        &["convert", "good.png", "bad.png", "gone.png", "--to", "jpg"],
    );
    assert!(fx.path("good.jpg").is_file());
    let results = value["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    for name in ["bad.png", "gone.png"] {
        let row = results
            .iter()
            .find(|r| r["source"].as_str().unwrap().ends_with(name))
            .unwrap();
        assert_ne!(row["status"], "written");
        assert!(!row["message"].as_str().unwrap().is_empty());
    }
}

#[test]
fn a_missing_engine_exits_3() {
    let fx = Box_::new();
    let engines = fx.json(0, &["list-engines"]);
    let ready = engines["engines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["name"] == "Inkscape" && e["status"] == "ready");
    if ready {
        eprintln!("skipped: Inkscape is installed");
        return;
    }
    fx.write("a.wmf", "placeholder");
    let value = fx.json(3, &["convert", "a.wmf", "--to", "svg"]);
    assert!(
        value["error"].as_str().unwrap().contains("Inkscape"),
        "{value}"
    );
    fx.write(
        "my.toml",
        "[[pipeline]]\nid = \"wmf\"\nname = \"Wmf\"\nsteps = [{ step = \"convert\", target = \"svg\" }]\n",
    );
    fx.json(3, &["run-preset", "Wmf", "a.wmf", "--presets", "my.toml"]);
    assert_eq!(fx.names(), ["a.wmf", "my.toml"]);
}

#[test]
fn runs_builtin_and_saved_presets() {
    let fx = Box_::new();
    fx.png("a.png", 32);
    fx.json(0, &["run-preset", "lossless webp", "a.png"]);
    assert_eq!(format_of(&fx.path("a.webp")), image::ImageFormat::WebP);

    fx.write(
        "my.toml",
        "[[preset]]\nid = \"tiny\"\nname = \"Tiny\"\ntarget = \"jpg\"\nsuffix = \"-tiny\"\n\
         [preset.options]\nfit = \"max\"\nfit_size = { width = 8, height = 8 }\n",
    );
    fx.json(0, &["run-preset", "tiny", "a.png", "--presets", "my.toml"]);
    assert_eq!(
        image::image_dimensions(fx.path("a-tiny.jpg")).unwrap(),
        (8, 8)
    );
    fx.json(4, &["run-preset", "Tiny", "a.png", "--presets", "my.toml"]);

    // The default location is the app's.
    let support = fx.path("home/Library/Application Support/Omni Pane");
    std::fs::create_dir_all(&support).unwrap();
    std::fs::copy(fx.path("my.toml"), support.join("presets.toml")).unwrap();
    fx.png("b.png", 32);
    fx.json(0, &["run-preset", "Tiny", "b.png"]);
    assert!(fx.path("b-tiny.jpg").is_file());
}

#[test]
fn runs_pipelines_leaving_only_final_outputs() {
    let fx = Box_::new();
    fx.png("a.png", 32);
    fx.png("b.png", 32);
    let dry = fx.json(
        0,
        &[
            "run-preset",
            "Web Photos ZIP",
            "a.png",
            "b.png",
            "--dry-run",
        ],
    );
    assert!(
        dry["planned"][0]["output"]
            .as_str()
            .unwrap()
            .ends_with("Web Photos ZIP.zip")
    );
    assert_eq!(fx.names(), ["a.png", "b.png"]);

    fx.json(0, &["run-preset", "Web Photos ZIP", "a.png", "b.png"]);
    fx.json(0, &["run-preset", "Images to PDF", "a.png", "b.png"]);
    assert_eq!(
        fx.names(),
        ["Images to PDF.pdf", "Web Photos ZIP.zip", "a.png", "b.png"]
    );
    fx.json(4, &["run-preset", "Images to PDF", "a.png", "b.png"]);
}

#[test]
fn an_encrypted_pipeline_takes_its_password_on_stdin() {
    use std::io::Write as _;
    let fx = Box_::new();
    fx.png("a.png", 16);
    fx.write(
        "my.toml",
        "[[pipeline]]\nid = \"vault\"\nname = \"Vault\"\nsteps = [{ step = \"zip\", encrypt = true }]\n",
    );
    let args = ["run-preset", "Vault", "a.png", "--presets", "my.toml"];
    fx.json(2, &args);
    let mut child = fx
        .command(&args)
        .arg("--password-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hunter2\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("hunter2"));
    let file = std::fs::File::open(fx.path("Vault.zip")).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    assert!(zip.by_index(0).is_err(), "needs the password");
    assert!(zip.by_index_decrypt(0, b"hunter2").is_ok());
}

#[cfg(unix)]
#[test]
fn ctrl_c_cancels_and_removes_the_staging_folders() {
    use std::time::{Duration, Instant};
    let fx = Box_::new();
    fx.png("p0.png", 1500);
    let mut args = vec!["convert".to_owned(), "p0.png".to_owned()];
    for n in 1..30 {
        let name = format!("p{n}.png");
        std::fs::copy(fx.path("p0.png"), fx.path(&name)).unwrap();
        args.push(name);
    }
    args.extend(["--to".into(), "webp".into(), "--json".into()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let child = fx.command(&args).stdout(Stdio::piped()).spawn().unwrap();
    let start = Instant::now();
    while !fx.names().iter().any(|n| n.starts_with('.')) {
        assert!(start.elapsed() < Duration::from_secs(60), "never started");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130), "{:?}", output.status);
    let names = fx.names();
    assert!(!names.iter().any(|n| n.starts_with('.')), "{names:?}");
    assert!(names.iter().filter(|n| n.ends_with(".webp")).count() < 30);
}

#[test]
fn list_formats_offers_only_what_convert_runs() {
    let dir = Box_::new();
    let listed = dir.json(0, &["list-formats"]);
    let row = |key: &str| {
        listed["formats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == key)
            .unwrap()["targets"]
            .clone()
    };
    // Web PDF and image-to-PDF need the desktop app.
    for source in ["html", "png"] {
        let targets = row(source);
        assert!(
            !targets.as_array().unwrap().iter().any(|t| t == "pdf"),
            "{source}: {targets}"
        );
    }
}
