use std::{
    fs,
    io::{Cursor, ErrorKind, Read, Write},
    path::Path,
    process::ExitCode,
    sync::mpsc,
    thread,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use image::{ImageFormat, ImageReader, Limits};
use reqwest::{StatusCode, Url, blocking::Client};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::providers::Photo;

const MAX_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Default)]
pub struct Summary {
    pub saved: usize,
    pub skipped: usize,
    pub failed: usize,
}

impl Summary {
    pub fn exit_code(&self) -> ExitCode {
        if self.failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}

enum Outcome {
    Saved,
    Skipped,
}

pub fn run(client: &Client, photos: &[Photo], dir: &Path, workers: usize) -> Result<Summary> {
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let (sender, results) = mpsc::channel();
    thread::scope(|scope| {
        for start in 0..workers.min(photos.len()) {
            let sender = sender.clone();
            scope.spawn(move || {
                for i in (start..photos.len()).step_by(workers) {
                    sender.send((i, save(client, &photos[i], dir))).unwrap();
                }
            });
        }
        drop(sender);
        let mut summary = Summary::default();
        for (i, result) in results {
            match result {
                Ok(Outcome::Saved) => summary.saved += 1,
                Ok(Outcome::Skipped) => summary.skipped += 1,
                Err(error) => {
                    eprintln!("Image {} failed: {error}", i + 1);
                    summary.failed += 1;
                }
            }
        }
        Ok(summary)
    })
}

fn save(client: &Client, photo: &Photo, dir: &Path) -> Result<Outcome> {
    for (i, raw) in photo.urls.iter().enumerate() {
        let url = media_url(raw)?;
        let stem = dir.join(format!("{:x}", Sha256::digest(raw)));
        for ext in ["jpg", "png", "gif", "webp"] {
            if stem.with_extension(ext).is_file() {
                return Ok(Outcome::Skipped);
            }
        }

        let response = client
            .get(url)
            .send()
            .map_err(|_| anyhow!("media request failed"))?;
        let status = response.status();
        ensure!(
            matches!(status, StatusCode::OK | StatusCode::NOT_FOUND),
            "media returned {status}"
        );
        match read_image(response, photo.max_side) {
            Ok((bytes, ext)) => return publish(dir, &stem.with_extension(ext), &bytes),
            Err(e) if i + 1 < photo.urls.len() => {
                eprintln!("Image unavailable ({e}), trying a smaller size")
            }
            Err(e) => return Err(e),
        }
    }
    bail!("no image sizes available")
}

fn media_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("invalid media URL")?;
    let test_server = cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    ensure!(
        (url.scheme() == "https" || test_server)
            && url.username().is_empty()
            && url.password().is_none(),
        "expected an HTTPS media URL without credentials"
    );
    Ok(url)
}

fn read_image(
    response: reqwest::blocking::Response,
    max_side: u32,
) -> Result<(Vec<u8>, &'static str)> {
    ensure!(
        response.status() == StatusCode::OK,
        "media returned {}",
        response.status()
    );
    let mut bytes = Vec::new();
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("could not read media"))?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "image exceeds 20 MiB");
    let ext = validate(&bytes, max_side)?;

    Ok((bytes, ext))
}

fn publish(dir: &Path, path: &Path, bytes: &[u8]) -> Result<Outcome> {
    // Publish only complete images. A simultaneous run may have saved this URL first.
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(Outcome::Saved),
        Err(err) if err.error.kind() == ErrorKind::AlreadyExists && path.is_file() => {
            Ok(Outcome::Skipped)
        }
        Err(err) => Err(err.error.into()),
    }
}

fn validate(bytes: &[u8], max_side: u32) -> Result<&'static str> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let ext = match reader.format() {
        Some(ImageFormat::Jpeg) => "jpg",
        Some(ImageFormat::Png) => "png",
        Some(ImageFormat::Gif) => "gif",
        Some(ImageFormat::WebP) => "webp",
        _ => bail!("unsupported image format"),
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().context("corrupt or oversized image")?;
    Ok(ext)
}
