use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Known Whisper model sizes and their HuggingFace filenames.
const KNOWN_MODELS: &[(&str, &str)] = &[
    ("tiny", "ggml-tiny.bin"),
    ("tiny.en", "ggml-tiny.en.bin"),
    ("base", "ggml-base.bin"),
    ("base.en", "ggml-base.en.bin"),
    ("small", "ggml-small.bin"),
    ("small.en", "ggml-small.en.bin"),
    ("medium", "ggml-medium.bin"),
    ("medium.en", "ggml-medium.en.bin"),
    ("large", "ggml-large-v3-turbo.bin"),
];

/// Resolve a model input string to an actual file path.
///
/// - If `input` is an existing file path, return it directly.
/// - If `input` is a known model name (tiny/base/small/medium/large),
///   check the cache directory and download from HuggingFace if missing.
pub fn resolve_model_path(input: &str) -> Result<PathBuf> {
    let as_path = Path::new(input);
    if as_path.exists() {
        log::info!("Using Whisper model from path: {}", as_path.display());
        return Ok(as_path.to_path_buf());
    }

    let (model_name, filename) = KNOWN_MODELS
        .iter()
        .find(|(name, _)| *name == input)
        .copied()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Unknown Whisper model '{}'. Valid names: {}. Or provide a file path.",
                input,
                KNOWN_MODELS
                    .iter()
                    .map(|(n, _)| *n)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;

    if model_name == "large" {
        // Not the full large-v3: a distilled turbo model (better speed, lower
        // accuracy). Log it so quality expectations match what downloads.
        log::info!("'large' resolves to ggml-large-v3-turbo (distilled model, faster but slightly lower accuracy than full large-v3)");
    }

    let cache_dir = model_cache_dir()?;
    let cached_path = cache_dir.join(filename);

    if cached_path.exists() {
        log::info!(
            "Using cached Whisper model '{}': {}",
            model_name,
            cached_path.display()
        );
        return Ok(cached_path);
    }

    log::info!(
        "Downloading Whisper model '{}' from HuggingFace...",
        model_name
    );
    download_model(filename, &cached_path)?;
    log::info!("Model saved to {}", cached_path.display());

    Ok(cached_path)
}

fn model_cache_dir() -> Result<PathBuf> {
    let base = dirs::cache_dir()
        .or_else(dirs::home_dir)
        .context("Cannot determine cache directory")?;
    let dir = base.join("sonica").join("models");
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create model cache dir: {}", dir.display()))?;
    Ok(dir)
}

fn download_model(filename: &str, dest: &Path) -> Result<()> {
    use hf_hub::HFClientSync;

    let client = HFClientSync::new().context("Failed to initialize HuggingFace Hub client")?;
    let repo = client.model("ggerganov", "whisper.cpp");
    let downloaded = repo
        .download_file()
        .filename(filename)
        .send()
        .with_context(|| {
            format!(
                "Failed to download model file '{}' from HuggingFace",
                filename
            )
        })?;

    // hf-hub downloads to its own cache. Use an independently owned staging
    // file so concurrent first runs cannot truncate or rename each other's copy.
    if downloaded != dest {
        publish_model(&downloaded, dest)?;
    }

    Ok(())
}

fn publish_model(source: &Path, destination: &Path) -> Result<()> {
    let mut input = std::fs::File::open(source)
        .with_context(|| format!("Cannot open downloaded model {}", source.display()))?;
    crate::files::atomic_write(destination, |output| {
        let copied = std::io::copy(&mut input, output)?;
        anyhow::ensure!(
            copied > 0,
            "Downloaded model is empty: {}",
            source.display()
        );
        Ok(())
    })
    .with_context(|| format!("Cannot publish model {}", destination.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_model_copies_publish_complete_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let destination = dir.path().join("model.bin");
        let source = dir.path().join("download.bin");
        let contents = vec![42u8; 512 * 1024];
        std::fs::write(&source, &contents)?;
        let start = Arc::new(Barrier::new(8));
        std::thread::scope(|scope| -> Result<()> {
            let jobs: Vec<_> = (0..8)
                .map(|_| {
                    let start = start.clone();
                    let source = &source;
                    let destination = &destination;
                    scope.spawn(move || {
                        start.wait();
                        publish_model(source, destination)
                    })
                })
                .collect();
            for job in jobs {
                job.join().expect("model publisher panicked")?;
            }
            Ok(())
        })?;
        assert_eq!(std::fs::read(destination)?, contents);
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn empty_download_preserves_existing_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("empty.bin");
        let destination = dir.path().join("model.bin");
        std::fs::write(&source, [])?;
        std::fs::write(&destination, b"existing model")?;
        assert!(publish_model(&source, &destination).is_err());
        assert_eq!(std::fs::read(destination)?, b"existing model");
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }
}
