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
}

#[derive(Deserialize)]
struct Media {
    m: String,
}

struct Source {
    id: String,
    link: Url,
    feed: String,
}

enum Resolution {
    Allowed(Photo),
    Skipped(&'static str),
    RateLimited,
}

pub fn search(client: &Client, endpoint: &str, cli: &Cli) -> Result<Search> {
    let feed: Feed = json(client.get(endpoint).query(&[
        ("tags", cli.term.strip_prefix('#').unwrap_or(&cli.term)),
        ("format", "json"),
        ("nojsoncallback", "1"),
    ]))?;
    let quality = cli.quality.unwrap_or_default();
    let limit = usize::from(cli.limit);
    let mut result = Search::default();
    let mut seen = HashSet::new();
    let mut items = feed
        .items
        .into_iter()
        .take(20)
        .map(source)
        .filter(|item| match item {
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
    Ok(result)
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
    })
}

fn resolve(client: &Client, source: Source, quality: Quality) -> Result<Resolution> {
    let id = source.id.as_str();
    let response = client
        .get(source.link)
        .timeout(Duration::from_secs(10))
        .send()
        .map_err(|_| anyhow!("could not fetch photo permissions"))?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::TOO_MANY_REQUESTS => return Ok(Resolution::RateLimited),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Ok(Resolution::Skipped("access denied"));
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
    if model["engagement"]["canDownload"] == false {
        return Ok(Resolution::Skipped("downloads disabled"));
    }
    ensure!(
        model["engagement"]["canDownload"] == true,
        "missing Flickr download permission"
    );
    let mut urls = sizes(&model["sizes"], id, quality);
    if urls.is_empty() {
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
