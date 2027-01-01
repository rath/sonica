use anyhow::{ensure, Context, Result};
#[cfg(feature = "subtitles")]
use std::fs::File;
use std::io;
#[cfg(feature = "subtitles")]
use std::io::Write;
use std::path::{Path, PathBuf};

/// Resolve the parent even when the destination does not exist yet. In
/// particular, aliases through symlinked directories must compare equal.
pub fn destination_path(path: &Path) -> Result<PathBuf> {
    match path.symlink_metadata() {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "Expected a regular output file: {}",
                path.display()
            );
            // Resolving the existing entry also normalizes case and Unicode
            // aliases on filesystems that treat those spellings as identical.
            return path
                .canonicalize()
                .with_context(|| format!("Cannot resolve output {}", path.display()));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", path.display()))
        }
    }
    let name = path.file_name().context("Output path must name a file")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent
        .canonicalize()
        .with_context(|| format!("Cannot resolve output directory {}", parent.display()))?
        .join(name))
}

/// Validate every active destination before decoding or transcription can
/// perform expensive work or replace a source file.
pub fn validate_outputs(
    audio: &Path,
    video: Option<&Path>,
    subtitles: Option<&Path>,
    subtitle_input: Option<&Path>,
) -> Result<()> {
    let mut sources = vec![("input audio", audio.canonicalize()?)];
    if let Some(path) = subtitle_input {
        sources.push((
            "input subtitles",
            path.canonicalize()
                .with_context(|| format!("Cannot resolve subtitles {}", path.display()))?,
        ));
    }
    let mut destinations = Vec::new();
    for (label, path) in [("video output", video), ("subtitle output", subtitles)] {
        let Some(path) = path else { continue };
        let resolved = destination_path(path)?;
        for (source_label, source) in &sources {
            ensure!(
                resolved != *source,
                "{label} must differ from {source_label}: {}",
                path.display()
            );
        }
        for (other_label, other) in &destinations {
            ensure!(
                resolved != *other,
                "{label} must differ from {other_label}: {}",
                path.display()
            );
        }
        destinations.push((label, resolved));
    }
    Ok(())
}

/// Each writer owns a unique temporary file. Failed writes leave the previous
/// destination intact, and readers never observe a partially written file.
#[cfg(feature = "subtitles")]
pub fn atomic_write(path: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let destination = destination_path(path)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".sonica-")
        .tempfile_in(destination.parent().context("Missing output directory")?)?;
    write(temporary.as_file_mut())?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(&destination)
        .with_context(|| format!("Cannot publish {}", destination.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_source_and_destination_aliases_before_writing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let audio = dir.path().join("audio.wav");
        let captions = dir.path().join("captions.srt");
        std::fs::write(&audio, b"original audio")?;
        std::fs::write(&captions, b"original captions")?;
        assert!(validate_outputs(&audio, None, Some(&audio), None).is_err());
        assert!(validate_outputs(&audio, Some(&audio), None, None).is_err());
        assert!(validate_outputs(&audio, Some(&captions), None, Some(&captions)).is_err());
        let output = dir.path().join("new.mp4");
        let alias = dir.path().join(".").join("new.mp4");
        assert!(validate_outputs(&audio, Some(&output), Some(&alias), None).is_err());
        validate_outputs(
            &audio,
            Some(&output),
            Some(&dir.path().join("new.srt")),
            Some(&captions),
        )?;
        assert_eq!(std::fs::read(&audio)?, b"original audio");
        assert_eq!(std::fs::read(&captions)?, b"original captions");
        Ok(())
    }

    #[test]
    fn catches_filesystem_case_aliases_once_a_destination_exists() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let audio = dir.path().join("Audio.wav");
        let audio_alias = dir.path().join("audio.wav");
        std::fs::write(&audio, b"original")?;
        if audio_alias.exists() {
            assert!(validate_outputs(&audio, None, Some(&audio_alias), None).is_err());
        }
        let subtitles = dir.path().join("Caption.mp4");
        let video = dir.path().join("caption.mp4");
        validate_outputs(&audio, Some(&video), Some(&subtitles), None)?;
        std::fs::write(&subtitles, b"captions")?;
        let result = validate_outputs(&audio, Some(&video), Some(&subtitles), None);
        assert_eq!(result.is_err(), video.exists());
        assert_eq!(std::fs::read(&audio)?, b"original");
        assert_eq!(std::fs::read(&subtitles)?, b"captions");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_and_resolves_parent_aliases() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let audio = dir.path().join("audio.wav");
        std::fs::write(&audio, b"audio")?;
        let link = dir.path().join("link.srt");
        std::os::unix::fs::symlink(&audio, &link)?;
        assert!(destination_path(&link).is_err());
        let parent_alias = dir.path().join("alias");
        std::os::unix::fs::symlink(dir.path(), &parent_alias)?;
        assert!(
            validate_outputs(&audio, None, Some(&parent_alias.join("audio.wav")), None).is_err()
        );
        Ok(())
    }

    #[cfg(feature = "subtitles")]
    #[test]
    fn failed_atomic_write_keeps_existing_file_and_cleans_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let output = dir.path().join("captions.srt");
        std::fs::write(&output, b"previous")?;
        let result = atomic_write(&output, |file| {
            file.write_all(b"incomplete")?;
            anyhow::bail!("simulated disk failure")
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&output)?, b"previous");
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        atomic_write(&output, |file| Ok(file.write_all(b"complete")?))?;
        assert_eq!(std::fs::read(&output)?, b"complete");
        Ok(())
    }
}
