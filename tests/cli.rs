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
        (vec!["audio.wav", "--seed", "4294967296"], "invalid value"),
    ] {
        let output = run(dir.path(), &args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("Decoding audio"), "{error}");
    }
}

#[test]
fn relocated_binary_discovers_modern_templates_effects_and_local_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let project = dir.path().join("project");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&project).unwrap();
    let installed = bin.join(format!("sonica{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_sonica"), &installed).unwrap();
    fs::write(project.join("config.toml"), "").unwrap();

    // Exercise an installed-style executable with no neighboring resources,
    // while preserving the user's ability to add templates in the working
    // directory. Embedded-loader unit tests separately cover source-free loads;
    // the build's absolute development fallback may still exist during CI.
    let local = project.join("templates").join("local_fixture");
    fs::create_dir_all(&local).unwrap();
    fs::write(
        local.join("manifest.json"),
        r#"{"name":"local_fixture","display_name":"Local Fixture","description":"Local extension fixture","shaders":{"fragment":"main.wgsl"}}"#,
    )
    .unwrap();
    fs::write(local.join("main.wgsl"), "// Local extension fixture\n").unwrap();

    for (flag, expected) in [
        (
            "--list-templates",
            &[
                "spectral_relief",
                "living_membrane",
                "refractive_object",
                "kinetic_poster",
                "granular_sculpture",
                "ink_flow",
                "local_fixture",
            ][..],
        ),
        (
            "--list-effects",
            &[
                "palette_map",
                "soft_refraction",
                "surface_relief",
                "temporal_trails",
                "soft_diffusion",
                "print_texture",
                "paper",
                "glass",
                "echo",
            ][..],
        ),
    ] {
        let output = Command::new(&installed)
            .current_dir(&project)
            .args(["--config", "config.toml", flag])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{flag}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let listing = String::from_utf8(output.stdout).unwrap();
        for &name in expected {
            let entry = listing
                .lines()
                .find(|line| line.split_whitespace().next() == Some(name))
                .unwrap_or_else(|| panic!("missing {name} from {flag}: {listing}"));
            assert!(
                !entry
                    .trim_start()
                    .strip_prefix(name)
                    .unwrap()
                    .trim()
                    .is_empty(),
                "{name} has no loaded description"
            );
        }
    }
}

#[test]
fn explicit_palette_overrides_configuration_before_validation() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("config.toml"),
        "[visuals]\npalette = 'missing-palette'\n",
    )
    .unwrap();
    fs::write(dir.path().join("audio.wav"), b"not a recording").unwrap();
    let invalid = run(dir.path(), &["audio.wav"]);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("Unknown palette"));

    let overridden = run(dir.path(), &["audio.wav", "--palette", "ivory"]);
    let error = String::from_utf8_lossy(&overridden.stderr);
    assert!(!overridden.status.success());
    // Decoding this deliberately invalid file fails, but only after a valid
    // explicit palette has replaced the configuration value.
    assert!(error.contains("Decoding audio"), "{error}");
    assert!(!error.contains("Unknown palette"), "{error}");
}
