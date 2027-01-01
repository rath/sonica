use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sonica"))
        .current_dir(dir)
        .args(["--config", "config.toml"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn output_collisions_fail_before_decoding_and_preserve_sources() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("config.toml"), "").unwrap();
    fs::write(dir.path().join("audio.wav"), b"original audio").unwrap();
    fs::write(dir.path().join("captions.srt"), b"original captions").unwrap();
    for args in [
        vec![
            "audio.wav",
            "--write-subtitles",
            "audio.wav",
            "--transcribe-only",
        ],
        vec!["audio.wav", "--write-subtitles", "./audio.wav"],
        vec![
            "audio.wav",
            "--write-subtitles",
            "out.mp4",
            "-o",
            "./out.mp4",
        ],
        vec![
            "audio.wav",
            "--subtitle-file",
            "captions.srt",
            "-o",
            "captions.srt",
        ],
    ] {
        let output = run(dir.path(), &args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(error.contains("must differ"), "{args:?}: {error}");
        assert!(!error.contains("Decoding audio"), "{error}");
        assert_eq!(
            fs::read(dir.path().join("audio.wav")).unwrap(),
            b"original audio"
        );
        assert_eq!(
            fs::read(dir.path().join("captions.srt")).unwrap(),
            b"original captions"
        );
    }
}

#[test]
fn malformed_parameters_and_nonfinite_sizes_fail_before_decoding() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("config.toml"), "").unwrap();
    fs::write(dir.path().join("audio.wav"), b"not a valid recording").unwrap();
    for (args, expected) in [
        (
            vec!["audio.wav", "--param", "bar_count"],
            "expected KEY=VALUE",
        ),
        (
            vec!["audio.wav", "--subtitle-font-size", "NaN"],
            "must be finite",
        ),
        (
            vec!["audio.wav", "--palette", "not-a-palette"],
            "Unknown palette",
        ),
        (
            vec!["audio.wav", "--palette", "#ffffff,#gggggg,#000000"],
            "Invalid palette color",
        ),
    ] {
        let output = run(dir.path(), &args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("Decoding audio"), "{error}");
    }
}
