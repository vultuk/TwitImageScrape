# TwitImageScrape

Search X (Twitter) posts, Instagram hashtags or the Flickr public feed and save images locally. Each command searches one provider and exits. X is the default. The program never switches providers automatically.

## Try it without an API key

Install [stable Rust and Cargo](https://rustup.rs/). Linux builds need OpenSSL development headers and pkg-config (on Debian or Ubuntu, install `libssl-dev` and `pkg-config`). Run these commands from the repository root.

```sh
cargo run --locked -- --provider flickr --limit 3 '#sunset'
cargo run --locked -- --help
```

Look in `images/sunset/` for up to three photos. Quote hashtags so the shell passes the `#` through. [Flickr's public feed](https://www.flickr.com/services/feeds/docs/photos_public/) returns one page of recent tagged images, usually up to 20. It provides small feed images. You can also pass comma-separated tags like `'sunset,beach'`.

For repeated use, run `cargo install --locked --path .` to put `twitimagescrape` on your Cargo binary path.

## X and Instagram

Set credentials in the process environment using your shell or secret manager. Keep tokens out of command arguments, source files and commits. Check each provider's access requirements, quotas and costs before running a search.

### X

Set `X_BEARER_TOKEN` to an app bearer token with access to [X recent search](https://docs.x.com/x-api/posts/search/introduction). X may charge for posts read, including posts without downloadable photos. Each request asks for 10–100 posts even if your image limit is smaller.

```sh
twitimagescrape '#sunset' --limit 5
twitimagescrape --provider x 'northern lights' --output ./aurora --concurrency 2
```

The search applies `has:images` to your query and downloads attached photos from recent posts. It skips videos and animated GIF posts.

### Instagram

Use the [Instagram API with Facebook Login](https://developers.facebook.com/docs/instagram-platform/instagram-api-with-facebook-login/hashtag-search/) and a professional Instagram account linked to a Facebook Page. Your app needs hashtag search access, including the relevant Meta permissions and public content access. Set `INSTAGRAM_USER_ID` to the numeric professional account ID and `INSTAGRAM_ACCESS_TOKEN` to a Facebook user access token for that account.

```sh
twitimagescrape --provider instagram '#sunset' --limit 12
```

Supply one hashtag, with or without `#`, using letters, numbers and underscores. The program looks up the hashtag ID, then requests recent public media through Graph API v27.0. It saves photos and image slides in carousels. Meta limits recent media to the last 24 hours and allows up to 30 unique hashtags per account in a rolling seven-day period.

## Downloads and limits

- `--limit` counts unique image URLs to try, including existing files and failed downloads. The default is 10 and the range is 1–1000. X and Instagram each stop after at most 10 pages of results. A search may return fewer images than requested.
- `--concurrency` controls simultaneous downloads. The default is 4 and the range is 1–16. Each request times out after 30 seconds. Redirects are disabled.
- `--output` selects the exact destination directory. By default, the program creates a safe directory under `images/` from the first 60 characters of the term after removing leading hashes. Punctuation other than hyphens becomes underscores.
- Files use the SHA-256 hash of the full URL and the detected image extension. Identical URLs are downloaded once. Changed or renewed URLs can produce separate files for the same picture. Existing files are preserved.
- The downloader accepts HTTPS images up to 20 MiB and 8192 pixels per side. It checks that JPEG, PNG, GIF or WebP data can be decoded before saving the original bytes.
- The summary reports saved, skipped and failed downloads. Successful runs return 0, including empty searches. Setup, search and download failures return 1, as does invalid provider input such as a multi-word Instagram hashtag. CLI parsing errors such as `--limit 0` return 2. For HTTP 401 or 403 check API access and credentials. For 429 wait for the provider's quota to reset.

Only download and reuse images as allowed by the provider's terms and the rights holder.

## Migration and development

This Rust CLI replaces the interactive Python 3 scraper. The old Twitter timeline endpoint and TwitPic HTML extraction no longer work. Vine has shut down. Existing files in `images/` stay in place, though the new filenames differ.

Tests use local HTTP fixtures and temporary directories. No live API credentials are needed.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
```
