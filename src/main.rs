mod download;
mod providers;
#[cfg(test)]
mod tests;

use std::{env, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use reqwest::blocking::Client;

#[derive(Clone, Copy, ValueEnum)]
enum Provider {
    X,
    Instagram,
    Flickr,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
enum Quality {
    Small,
    Medium,
    Large,
    #[default]
    Original,
}

impl Quality {
    fn max_side(self) -> u32 {
        match self {
            Self::Small => 240,
            Self::Medium => 500,
            Self::Large => 1024,
            Self::Original => 8192,
        }
    }
}

#[derive(Parser)]
#[command(
    version,
    about = "Search for photos and download them to a local directory.",
    after_help = "X needs X_BEARER_TOKEN. Instagram needs INSTAGRAM_USER_ID and INSTAGRAM_ACCESS_TOKEN. Flickr's public feed needs no credentials."
)]
struct Cli {
    /// Search text for X, one Instagram hashtag, or Flickr tags
    #[arg(value_parser = parse_term)]
    term: String,

    /// Image source
    #[arg(short, long, value_enum, default_value = "x")]
    provider: Provider,

    /// Flickr only. Maximum long edge 240, 500, 1024 px or best available (default original)
    #[arg(long, value_enum)]
    quality: Option<Quality>,

    /// Maximum unique photos to try (1–1000)
    #[arg(short, long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..=1000))]
    limit: u16,

    /// Destination directory (default images/<term>)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Parallel downloads (1–16)
    #[arg(short, long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=16))]
    concurrency: u8,
}

fn parse_term(raw: &str) -> Result<String, &'static str> {
    let term = raw.trim();
    if term.trim_start_matches('#').trim().is_empty() {
        return Err("enter a search term");
    }
    Ok(term.to_owned())
}

impl Cli {
    fn directory(&self) -> PathBuf {
        if let Some(path) = &self.output {
            return path.clone();
        }
        let safe: String = self
            .term
            .trim_start_matches('#')
            .chars()
            .take(60)
            .map(|c| {
                if c.is_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        PathBuf::from("images").join(safe)
    }
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("twitimagescrape/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn credential(key: &str) -> Result<String> {
    let value = env::var(key).with_context(|| format!("set {key} in the environment"))?;
    ensure!(!value.trim().is_empty(), "set {key} in the environment");
    Ok(value)
}

fn main() -> Result<std::process::ExitCode> {
    let cli = Cli::parse();
    let client = client()?;
    let search = providers::API.search(&client, &cli, credential)?;
    let dir = cli.directory();
    let mut summary = download::run(&client, &search.photos, &dir, usize::from(cli.concurrency))?;
    summary.skipped += search.skipped;
    summary.failed += search.failed;
    println!(
        "Saved {}, skipped {}, failed {} in {}",
        summary.saved,
        summary.skipped,
        summary.failed,
        dir.display()
    );
    Ok(summary.exit_code())
}
