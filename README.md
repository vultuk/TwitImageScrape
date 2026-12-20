# TwitImageScrape

Search X (Twitter) posts, Instagram hashtags or public Flickr photos and save images locally. Each command searches one provider and exits. X is the default. The program never switches providers automatically.

## Try it without an API key

Install [stable Rust and Cargo](https://rustup.rs/). Linux builds need OpenSSL development headers and pkg-config (on Debian or Ubuntu, install `libssl-dev` and `pkg-config`). Run these commands from the repository root.

```sh
cargo run --locked -- --provider flickr --limit 3 '#sunset'
cargo run --locked -- --help
```

Look in `images/sunset/` for up to three photos. Quote hashtags so the shell passes the `#` through. [Flickr's public feed](https://www.flickr.com/services/feeds/docs/photos_public/) returns one page of recent tagged images, usually up to 20. You can also pass comma-separated tags like `'sunset,beach'`.

For repeated use, run `cargo install --locked --path .` to put `twitimagescrape` on your Cargo binary path.

## Flickr photo filter

Flickr searches automatically skip items classified as non-photos and entries with tags that indicate digital artwork, virtual worlds, AI-generated images or screenshots. The filter matches whole tags such as `secondlife`, `virtualphotography`, `digitalart` and `aiart`. It also checks titles and descriptions for phrases such as “Second Life” and “Poser animation”. These metadata checks can miss artwork or skip a mislabeled photograph.

Filtered items count as skipped and leave room for more photos under `--limit`. The CLI starts with up to 20 entries from the public feed. If a nonempty feed yields fewer eligible photos than requested and its checks succeed, the CLI searches Flickr for all the same tags. It checks up to 20 search pages of 25 results each and ignores duplicate photo IDs across the feed and search pages.

```sh
twitimagescrape --provider flickr --limit 100 mountains,sky
```

The limit is an upper bound. Flickr can return short pages or several pages of filtered results. The CLI prints each page number and stops when it reaches the limit, the page cap, an empty or repeated page, or Flickr stops indicating more results. It also stops requesting new pages on access denial, rate limits or a search page error. If a later page fails, the CLI still tries the eligible photos it already found and exits with status 1.

The extra search requests photos only, with SafeSearch enabled and [Creative Commons and public domain filters](https://www.flickr.com/creativecommons/). Each result still needs matching license information and explicit download permission on its photo page. Check the license before reuse. It may require attribution, noncommercial use, sharing adaptations under the same license or distributing only unchanged copies.

A search can return fewer photos than requested or none at all. Earlier downloads stay in place. Use `--output` with a new directory to keep the new results separate.

## Flickr image quality

By default, Flickr searches select the largest permitted size advertised on each public photo page. Use `--quality` to set a maximum long edge. This option applies only to Flickr.

```sh
twitimagescrape --provider flickr --quality medium --limit 5 mountains
```

| Quality | Maximum long edge |
| --- | --- |
| `small` | 240 px |
| `medium` | 500 px |
| `large` | 1024 px |
| `original` (default) | Best available up to 8192 px |

Flickr may offer only a reduced copy of the upload. The CLI reports the advertised dimensions of the selected size, ignores square thumbnail crops and never guesses original URLs. It tries a smaller listed size if the selected image is missing (HTTP 404), invalid or too large. If no listed size fits, the CLI can use the small image from the feed after confirming permission. Extra search results require an advertised size on the photo page. It stops trying sizes for a photo on access denial, rate limiting or a disk error.

The CLI skips photos with downloads disabled, restricted content and videos. If it cannot verify the photo ID or download permission, it counts a failure and leaves that photo untouched. Changes to Flickr’s page format can prevent these checks. A rate limit on photo pages stops further batches of checks.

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

- `--limit` counts unique photos to try, including existing files and failed downloads. Flickr counts multiple sizes of one photo once. Skips and failures during permission checks are reported separately from this limit. The default is 10 and the range is 1–1000. X and Instagram each stop after at most 10 pages of results. A search may return fewer images than requested.
- `--concurrency` bounds concurrent photo-page checks and downloads. The default is 4 and the range is 1–16. Each Flickr photo or search page request times out after 10 seconds and reads up to 2 MiB. Other requests time out after 30 seconds. Redirects are disabled.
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
