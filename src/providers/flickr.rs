use std::{cmp::Reverse, collections::HashSet, io::Read, thread, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{StatusCode, Url, blocking::Client};
use serde::Deserialize;
use serde_json::Value;

use super::{Photo, Search, json};
use crate::{Cli, Quality};

#[derive(Deserialize)]
struct Feed {
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    link: String,
    media: Media,
    tags: Option<String>,
}

#[derive(Deserialize)]
struct Media {
    m: String,
}

struct Source {
    id: String,
    link: Url,
    feed: String,
    artwork: bool,
    search_license: Option<u64>,
}

enum Resolution {
    Allowed(Photo),
    Skipped(&'static str),
    AccessDenied,
    RateLimited,
}

const MAX_SEARCH_PAGES: usize = 20;
const PAGE_SIZE: usize = 25;

struct PublicPage {
    ids: Vec<String>,
    entries: Vec<Result<Source>>,
    has_more: bool,
}

pub fn search(client: &Client, endpoint: &str, cli: &Cli) -> Result<Search> {
    let tags = cli.term.strip_prefix('#').unwrap_or(&cli.term);
    let feed: Feed = json(client.get(endpoint).query(&[
        ("tags", tags),
        ("format", "json"),
        ("nojsoncallback", "1"),
    ]))?;
    let mut result = Search::default();
    let mut seen = HashSet::new();
    if feed.items.is_empty() {
        return Ok(result);
    }
    let entries = feed.items.into_iter().take(20).map(source);
    let blocked = collect_photos(client, cli, entries, &mut seen, &mut result);
    if blocked || result.failed > 0 {
        return Ok(result);
    }

    let mut pages = HashSet::new();
    for number in 1..=MAX_SEARCH_PAGES {
        if result.photos.len() >= usize::from(cli.limit) {
            break;
        }
        eprintln!("Checking Flickr search page {number}");
        let page = match public_search(client, endpoint, tags, number) {
            Ok(page) => page,
            Err(error) if result.photos.is_empty() => return Err(error),
            Err(error) => {
                eprintln!("Flickr search page {number} failed: {error}");
                result.failed += 1;
                break;
            }
        };
        if page.ids.is_empty() || !pages.insert(page.ids) {
            break;
        }
        let blocked = collect_photos(
            client,
            cli,
            page.entries.into_iter(),
            &mut seen,
            &mut result,
        );
        if blocked || !page.has_more {
            break;
        }
    }
    Ok(result)
}

// HTTP denial or throttling stops pagination. A creator disabling downloads only skips that photo.
fn collect_photos(
    client: &Client,
    cli: &Cli,
    entries: impl Iterator<Item = Result<Source>>,
    seen: &mut HashSet<String>,
    result: &mut Search,
) -> bool {
    let quality = cli.quality.unwrap_or_default();
    let limit = usize::from(cli.limit);
    let mut denied = false;
    let mut items = entries.filter(|item| match item {
        Ok(photo) => seen.insert(photo.id.clone()),
        Err(_) => true,
    });
    let mut throttled = false;
    // Request only as many pages as we still need, preserving feed order within each batch.
    while !throttled && result.photos.len() < limit {
        let count = (limit - result.photos.len()).min(usize::from(cli.concurrency));
        let batch: Vec<_> = items.by_ref().take(count).collect();
        if batch.is_empty() {
            break;
        }
        thread::scope(|scope| {
            let tasks: Vec<_> = batch
                .into_iter()
                .map(|item| scope.spawn(move || resolve(client, item?, quality)))
                .collect();
            for task in tasks {
                match task.join().unwrap() {
                    Ok(Resolution::Allowed(photo)) => result.photos.push(photo),
                    Ok(Resolution::Skipped(reason)) => {
                        eprintln!("Skipping Flickr photo: {reason}");
                        result.skipped += 1;
                    }
                    Ok(Resolution::AccessDenied) => {
                        eprintln!("Skipping Flickr photo: access denied");
                        denied = true;
                        result.skipped += 1;
                    }
                    Ok(Resolution::RateLimited) => {
                        eprintln!("Flickr rate limited photo requests (429), try again later");
                        result.failed += 1;
                        throttled = true;
                    }
                    Err(error) => {
                        eprintln!("Flickr photo failed: {error}");
                        result.failed += 1;
                    }
                }
            }
        });
    }
    denied || throttled
}

fn public_search(client: &Client, endpoint: &str, tags: &str, number: usize) -> Result<PublicPage> {
    // Both the search and each photo page stay on the configured Flickr origin.
    let origin = Url::parse(endpoint)?.origin().ascii_serialization();
    let response = client
        .get(format!("{origin}/search/"))
        .query(&[
            ("tags", tags),
            ("tag_mode", "all"),
            ("content_type", "1"),
            ("safe_search", "1"),
            ("license", "1,2,3,4,5,6,9,10"),
            ("page", &number.to_string()),
        ])
        .timeout(Duration::from_secs(10))
        .send()
        .map_err(|_| anyhow!("public Flickr search failed"))?;
    ensure!(
        response.status() == StatusCode::OK,
        "public Flickr search returned {}",
        response.status()
    );
    let mut html = Vec::new();
    response
        .take(2 * 1024 * 1024)
        .read_to_end(&mut html)
        .context("incomplete public Flickr search page")?;
    let html = String::from_utf8_lossy(&html);
    let main = html
        .split_once(r#""main":"#)
        .map(|(_, body)| body.trim_start())
        .filter(|body| body.starts_with(r#"{"search-photos-lite-models""#))
        .context("missing public Flickr search metadata")?;
    let data = Value::deserialize(&mut serde_json::Deserializer::from_str(main))
        .map_err(|_| anyhow!("invalid public Flickr search metadata"))?;
    let model = &data["search-photos-lite-models"][0]["data"];
    if let Some(returned) = model["apiParams"].get("page") {
        ensure!(
            returned == number || returned == &number.to_string(),
            "Flickr returned the wrong search page"
        );
    }
    let photos = &model["photos"]["data"];
    let rows = photos["_data"]
        .as_array()
        .context("missing public Flickr photo list")?;
    // Flickr pads later pages with nulls for earlier positions. Real pages may
    // also be short even when there are additional results.
    let mut ids = Vec::new();
    let mut entries = Vec::new();
    for row in rows.iter().filter(|entry| !entry.is_null()).take(PAGE_SIZE) {
        let photo = &row["data"];
        let id = photo["id"]
            .as_str()
            .context("missing public Flickr photo ID")?;
        ids.push(id.to_owned());
        if photo["isPublic"] == true && matches!(photo["license"].as_u64(), Some(1..=6 | 9 | 10)) {
            entries.push(search_source(&origin, photo));
        }
    }
    // Compare unfiltered page IDs so a page of excluded photos still advances.
    ids.sort_unstable();
    ids.dedup();
    let has_more = photos["fetchedEnd"] == false;
    Ok(PublicPage {
        ids,
        entries,
        has_more,
    })
}

fn search_source(origin: &str, photo: &Value) -> Result<Source> {
    let id = photo["id"].as_str().context("missing search ID")?;
    let owner = photo["pathAlias"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| photo["ownerNsid"].as_str())
        .context("missing search owner")?;
    ensure!(
        !matches!(owner, "" | "." | "..")
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._-".contains(&b))
            && !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit()),
        "invalid Flickr search path"
    );
    let small = photo
        .pointer("/sizes/data/s/data/url")
        .and_then(Value::as_str)
        .context("missing public Flickr preview")?;
    let mut candidate = source(Item {
        link: format!("{origin}/photos/{owner}/{id}/"),
        media: Media {
            m: small.to_owned(),
        },
        tags: None,
    })?;
    candidate.search_license = photo["license"].as_u64();
    candidate.artwork = artwork_text(photo);
    Ok(candidate)
}

fn artwork_text(photo: &Value) -> bool {
    ["title", "description"]
        .iter()
        .filter_map(|key| photo[*key].as_str())
        .any(|text| {
            let text = text.to_ascii_lowercase();
            let words: Vec<_> = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect();
            words.iter().any(|word| artwork_tags(word))
                || words.windows(2).any(|pair| {
                    matches!(
                        pair,
                        ["poser", "animation"]
                            | ["second", "life"]
                            | ["virtual", "photography"]
                            | ["digital", "art" | "painting" | "illustration"]
                            | ["3d", "render" | "rendering" | "art"]
                            | ["ai", "generated" | "art"]
                    )
                })
        })
}

fn trusted(raw: &str, host: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let local = cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    let public = url.scheme() == "https" && url.host_str() == Some(host) && url.port().is_none();
    ((public || local)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn media_url(raw: &str, id: &str) -> Option<String> {
    let absolute = if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_owned()
    };
    let url = trusted(&absolute, "live.staticflickr.com")?;
    let (server, file) = url.path().strip_prefix('/')?.split_once('/')?;
    let (photo_id, name) = file.split_once('_')?;
    if server.is_empty()
        || !server.bytes().all(|b| b.is_ascii_digit())
        || photo_id != id
        || name.contains('/')
    {
        return None;
    }
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.ends_with("_s")
        || stem.ends_with("_q")
        || !matches!(ext, "jpg" | "jpeg" | "png" | "gif" | "webp")
    {
        return None;
    }
    Some(url.to_string())
}

// Flickr can label virtual-world captures as photos. Match whole tags to avoid
// rejecting ordinary terms like "art", "digital" or "model".
fn artwork_tags(tags: &str) -> bool {
    tags.split_whitespace().any(|tag| {
        matches!(
            tag.to_ascii_lowercase().replace(['-', '_'], "").as_str(),
            "secondlife"
                | "virtualphotography"
                | "digitalart"
                | "digitalpainting"
                | "digitalillustration"
                | "3drender"
                | "3drendering"
                | "3dart"
                | "aigenerated"
                | "aigeneratedart"
                | "aiart"
                | "screenshot"
        )
    })
}

fn source(item: Item) -> Result<Source> {
    let link = trusted(&item.link, "www.flickr.com").context("invalid Flickr page link")?;
    let parts: Vec<_> = link.path().trim_matches('/').split('/').collect();
    let ["photos", owner, id] = parts.as_slice() else {
        bail!("invalid Flickr page path")
    };
    ensure!(
        !owner.is_empty() && !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()),
        "invalid Flickr photo ID"
    );
    let feed = media_url(&item.media.m, id).context("invalid or mismatched feed image")?;
    ensure!(feed.ends_with("_m.jpg"), "unexpected Flickr feed size");
    Ok(Source {
        id: id.to_string(),
        link,
        feed,
        artwork: item.tags.as_deref().is_some_and(artwork_tags),
        search_license: None,
    })
}

fn resolve(client: &Client, source: Source, quality: Quality) -> Result<Resolution> {
    if source.artwork {
        return Ok(Resolution::Skipped("digital artwork or screenshot"));
    }
    let id = source.id.as_str();
    let response = client
        .get(source.link)
        .timeout(Duration::from_secs(10))
        .send()
        .map_err(|_| anyhow!("could not fetch photo permissions"))?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::TOO_MANY_REQUESTS => return Ok(Resolution::RateLimited),
        StatusCode::NOT_FOUND | StatusCode::GONE => {
            return Ok(Resolution::Skipped("photo unavailable"));
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Ok(Resolution::AccessDenied);
        }
        status => bail!("photo page returned {status}"),
    }
    // A page may end early. Accept only a complete JSON object, never a partial permission check.
    let mut html = Vec::new();
    let _ = response.take(2 * 1024 * 1024).read_to_end(&mut html);
    let html = String::from_utf8_lossy(&html);
    let params = html
        .split_once("initialView:")
        .and_then(|(_, view)| view.split_once("params:"))
        .context("missing Flickr photo metadata")?
        .1;
    let data = Value::deserialize(&mut serde_json::Deserializer::from_str(params))
        .map_err(|_| anyhow!("incomplete Flickr photo metadata"))?;
    let model = &data["photoModel"];
    ensure!(
        data["photoId"] == id && model["id"] == id,
        "mismatched Flickr photo ID"
    );
    if model["isVideo"] == true || model["needsInterstitial"] == true {
        return Ok(Resolution::Skipped("restricted content or video"));
    }
    // Public photo pages use contentType 0 for photographs. Pages
    // may omit either field, so only filter explicitly classified items.
    if model["mediaType"]
        .as_str()
        .is_some_and(|kind| !kind.eq_ignore_ascii_case("photo"))
        || model["contentType"].as_u64().is_some_and(|kind| kind != 0)
    {
        return Ok(Resolution::Skipped(
            "Flickr identifies this item as a non-photo",
        ));
    }
    if let Some(license) = source.search_license
        && (model["mediaType"] != "photo"
            || model["contentType"] != 0
            || model["isPublic"] == false
            || model["license"] != license)
    {
        return Ok(Resolution::Skipped(
            "photo classification or license changed",
        ));
    }
    if artwork_text(model) {
        return Ok(Resolution::Skipped("digital artwork or screenshot"));
    }
    if model["engagement"]["canDownload"] == false {
        return Ok(Resolution::Skipped("downloads disabled"));
    }
    ensure!(
        model["engagement"]["canDownload"] == true,
        "missing Flickr download permission"
    );
    let mut urls = sizes(&model["sizes"], id, quality);
    if urls.is_empty() {
        if source.search_license.is_some() {
            return Ok(Resolution::Skipped("no permitted photo size listed"));
        }
        eprintln!("Flickr photo {id}: no matching size listed, using the public feed image");
        urls.push(source.feed);
    }
    Ok(Resolution::Allowed(Photo {
        urls,
        max_side: quality.max_side(),
    }))
}

fn sizes(sizes: &Value, id: &str, quality: Quality) -> Vec<String> {
    let maximum = quality.max_side();
    let mut choices = Vec::new();
    for (key, size) in sizes.as_object().into_iter().flatten() {
        if matches!(key.as_str(), "sq" | "q") {
            continue;
        }
        let (Some(w), Some(h), Some(raw)) = (
            size["width"].as_u64(),
            size["height"].as_u64(),
            size["url"].as_str(),
        ) else {
            continue;
        };
        if w.min(h) == 0 || w.max(h) > u64::from(maximum) {
            continue;
        }
        if let Some(url) = media_url(raw, id) {
            choices.push((Reverse((w.max(h), w * h, key == "o")), url, w, h));
        }
    }
    choices.sort_unstable();
    if let Some((_, _, width, height)) = choices.first() {
        eprintln!("Flickr photo {id}: selected advertised size {width} × {height} px");
    }
    let mut seen = HashSet::new();
    choices
        .into_iter()
        .map(|(_, url, _, _)| url)
        .filter(|url| seen.insert(url.clone()))
        .take(20)
        .collect()
}

#[test]
fn quality_sizes() {
    use serde_json::json;
    let mut advertised = json!({
        "m":{"width":320,"height":500,"url":"//live.staticflickr.com/12/1_a.jpg"},
        "o":{"width":2700,"height":4500,"url":"https://live.staticflickr.com/12/1_other_o.jpg"},
        "l":{"width":700,"height":1024,"url":"//live.staticflickr.com/12/1_a_b.jpg"},
        "s":{"width":160,"height":240,"url":"//live.staticflickr.com/12/1_a_m.jpg"},
        "dup":{"width":160,"height":240,"url":"https://live.staticflickr.com/12/1_a_m.jpg"},
        "sq":{"width":75,"height":75,"url":"//live.staticflickr.com/12/1_a_s.jpg"},
        "q":{"width":150,"height":150,"url":"//live.staticflickr.com/12/1_a_q.jpg"},
        "wrong":{"width":600,"height":700,"url":"//live.staticflickr.com/12/10_a_z.jpg"},
        "unsafe":{"width":1200,"height":1900,"url":"//untrusted.invalid/12/1_a_z.jpg"},
        "bad":{"width":1400,"height":2100,"url":"https://token@live.staticflickr.com/12/1_a_z.jpg"}
    });
    let expected = [
        "https://live.staticflickr.com/12/1_other_o.jpg",
        "https://live.staticflickr.com/12/1_a_b.jpg",
        "https://live.staticflickr.com/12/1_a.jpg",
        "https://live.staticflickr.com/12/1_a_m.jpg",
    ];
    for (i, quality) in [
        Quality::Original,
        Quality::Large,
        Quality::Medium,
        Quality::Small,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(sizes(&advertised, "1", quality), expected[i..]);
    }
    advertised["o"]["height"] = json!(8193);
    assert_eq!(sizes(&advertised, "1", Quality::Original), expected[1..]);
    advertised.as_object_mut().unwrap().remove("o");
    assert_eq!(sizes(&advertised, "1", Quality::Original), expected[1..]);
    advertised.as_object_mut().unwrap().remove("l");
    assert_eq!(sizes(&advertised, "1", Quality::Large), expected[2..]);
}

#[test]
fn flickr_filter_tags() {
    for tags in [
        "secondlife firestorm",
        "model SECOND-LIFE",
        "VirtualPhotography",
        "digital_art",
        "3D-render",
        "AIgenerated",
        "AI_ART",
        "portrait screenshot",
    ] {
        assert!(artwork_tags(tags), "missed {tags}");
    }
    for tags in [
        "",
        "art digital model sl ai firestorm",
        "secondlifestyle digitalartist aiartwork",
        "digital photography",
    ] {
        assert!(!artwork_tags(tags), "excluded {tags}");
    }
    let item: Item = serde_json::from_str(
        r#"{
            "link":"https://www.flickr.com/photos/owner/1/",
            "media":{"m":"https://live.staticflickr.com/12/1_a_m.jpg"}
        }"#,
    )
    .unwrap();
    assert!(!source(item).unwrap().artwork);
}

#[test]
fn flickr_filter_artwork_phrases() {
    for field in ["title", "description"] {
        for phrase in ["Digital illustration", "3D rendering", "3D art"] {
            let photo = serde_json::json!({field: format!("Portrait ({phrase})")});
            assert!(artwork_text(&photo), "missed {phrase} in {field}");
        }
    }
}
