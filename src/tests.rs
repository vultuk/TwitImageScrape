//! Real HTTP against local fixtures. No account, internet connection or real token required.
use super::*;
use anyhow::bail;
use reqwest::Url;
use serde_json::{Value, json};
use std::{collections::HashMap, thread};
use tiny_http::{Response, Server};

struct Request {
    path: String,
    query: HashMap<String, String>,
    authorization: Option<String>,
}

impl Request {
    fn bearer(&self) {
        assert_eq!(self.authorization.as_deref(), Some("Bearer dummy-secret"));
        assert!(!self.query.values().any(|v| v.contains("dummy-secret")));
    }
}

fn dummy(key: &str) -> Result<String> {
    match key {
        "X_BEARER_TOKEN" | "INSTAGRAM_ACCESS_TOKEN" => Ok("dummy-secret".into()),
        "INSTAGRAM_USER_ID" => Ok("42".into()),
        _ => panic!("unknown credential"),
    }
}

fn fixture<T>(
    count: usize,
    respond: impl Fn(&str, usize) -> (u16, Vec<u8>) + Sync,
    run: impl FnOnce(&providers::Endpoints, &Client) -> T,
) -> (T, Vec<Request>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let endpoints = providers::Endpoints {
        x: &format!("{base}/x"),
        flickr: &format!("{base}/feed"),
        instagram: &base,
    };
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut seen = Vec::new();
            for i in 0..count {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .expect("missing request");
                let url = Url::parse(&format!("{base}{}", req.url())).unwrap();
                seen.push(Request {
                    path: url.path().to_owned(),
                    query: url.query_pairs().into_owned().collect(),
                    authorization: req
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("Authorization"))
                        .map(|h| h.value.to_string()),
                });
                let (status, body) = respond(&base, i);
                req.respond(Response::from_data(body).with_status_code(status))
                    .unwrap();
            }
            seen
        });
        let result = run(&endpoints, &client);
        let seen = worker.join().unwrap();
        assert!(
            server.try_recv().unwrap().is_none(),
            "unexpected extra request"
        );
        (result, seen)
    })
}

fn single_urls(result: providers::Search) -> Vec<String> {
    result
        .photos
        .into_iter()
        .map(|p| {
            assert_eq!(p.urls.len(), 1);
            p.urls.into_iter().next().unwrap()
        })
        .collect()
}

fn search(args: &[&str], replies: &[&str]) -> (Result<Vec<String>>, Vec<Request>) {
    let cli = Cli::parse_from(["test"].into_iter().chain(args.iter().copied()));
    fixture(
        replies.len(),
        |_, i| (200, replies[i].as_bytes().to_vec()),
        |api, client| api.search(client, &cli, dummy).map(single_urls),
    )
}

#[test]
fn cli_options_and_bounds() {
    let cli = Cli::parse_from(["test", " #sunset "]);
    assert_eq!(cli.term, "#sunset");
    assert!(matches!(cli.provider, Provider::X));
    assert_eq!(cli.directory(), PathBuf::from("images/sunset"));
    let cli = Cli::parse_from([
        "test",
        "sun set",
        "-l",
        "1000",
        "-c",
        "16",
        "-o",
        "path/with space",
    ]);
    assert_eq!(cli.directory(), PathBuf::from("path/with space"));
    for args in [
        vec!["test"],
        vec!["test", "  "],
        vec!["test", "#"],
        vec!["test", "term", "-l", "0"],
        vec!["test", "term", "-l", "1001"],
        vec!["test", "term", "-c", "0"],
        vec!["test", "term", "-c", "17"],
        vec!["test", "term", "-o", ""],
    ] {
        assert!(Cli::try_parse_from(&args).is_err(), "accepted {args:?}");
    }
}

#[test]
fn flickr_one_page() {
    let args = ["--provider", "flickr", "#café & art,summer"];
    let cli = Cli::parse_from(["test", "-c", "1", "-l", "2"].into_iter().chain(args));
    let (urls, reqs) = fixture(
        3,
        |base, i| match i {
            0 => (200, feed(base, &[1, 2])),
            _ => (200, photo_page(i, json!({}), true)),
        },
        |api, client| single_urls(api.search(client, &cli, dummy).unwrap()),
    );
    assert_eq!(
        urls,
        [
            "https://live.staticflickr.com/12/1_a_m.jpg",
            "https://live.staticflickr.com/12/2_a_m.jpg"
        ]
    );
    assert_eq!(reqs[0].path, "/feed");
    assert!(reqs[0].authorization.is_none());
    let q = &reqs[0].query;
    assert_eq!(q["tags"], "café & art,summer");
    assert_eq!(q["format"], "json");
    assert_eq!(q["nojsoncallback"], "1");
    assert!(search(&args, &[r#"{"items":[]}"#]).0.unwrap().is_empty());
    assert!(search(&args, &[r#"{"items":[{}]}"#]).0.is_err());
}

#[test]
fn x_search_photos_and_pagination() {
    let (urls, reqs) = search(
        &["#art & sky", "-l", "3"],
        &[
            r#"{"includes":{"media":[{"type":"photo","url":"https://img/1"},{"type":"video","url":"https://img/2"},{"type":"photo"}]},"meta":{"next_token":"a&b"}}"#,
            r#"{"includes":{"media":[{"type":"photo","url":"https://img/1"},{"type":"photo","url":"https://img/3"}]},"meta":{"next_token":"a&b"}}"#,
        ],
    );
    assert_eq!(urls.unwrap(), ["https://img/1", "https://img/3"]);
    for req in &reqs {
        req.bearer();
        assert_eq!(req.path, "/x");
        assert_eq!(req.query["query"], "(#art & sky) has:images");
        assert_eq!(req.query["expansions"], "attachments.media_keys");
        assert_eq!(req.query["media.fields"], "url,type");
        assert_eq!(req.query["max_results"], "10");
    }
    assert!(!reqs[0].query.contains_key("next_token"));
    assert_eq!(reqs[1].query["next_token"], "a&b");
    let (empty, reqs) = search(&["tag", "-l", "1000"], &[r#"{"meta":{"result_count":0}}"#]);
    assert!(empty.unwrap().is_empty());
    assert_eq!(reqs[0].query["max_results"], "100");
    assert!(search(&["tag"], &[r#"{"data":[]}"#]).0.unwrap().is_empty());
    assert!(
        search(&["tag"], &["<html>"])
            .0
            .unwrap_err()
            .to_string()
            .contains("invalid JSON")
    );
}

#[test]
fn x_search_missing_credentials_and_redaction() {
    let cli = Cli::parse_from(["test", "tag"]);
    let err = providers::API
        .search(&client().unwrap(), &cli, |key| bail!("set {key}"))
        .unwrap_err();
    assert!(err.to_string().contains("X_BEARER_TOKEN"));
    for status in [401, 429] {
        let (result, _) = fixture(
            1,
            |_, _| (status, b"dummy-secret".to_vec()),
            |api, client| api.search(client, &cli, dummy).map(single_urls),
        );
        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains(&status.to_string()));
        assert!(!err.contains("dummy-secret"));
    }
}

#[test]
fn instagram_hashtag_and_carousel() {
    let args = ["#sún_set", "-p", "instagram"];
    let (urls, reqs) = search(
        &args,
        &[
            r#"{"data":[{"id":"123"}]}"#,
            r#"{"data":[{"media_type":"IMAGE","media_url":"https://img/a"},{"media_type":"VIDEO","media_url":"https://img/v"},{"media_type":"CAROUSEL_ALBUM","children":{"data":[{"media_type":"IMAGE","media_url":"https://img/b"},{"media_type":"VIDEO","media_url":"https://img/c"}]}}],"paging":{"next":"https://untrusted.invalid","cursors":{"after":"next"}}}"#,
            r#"{"data":[]}"#,
        ],
    );
    assert_eq!(urls.unwrap(), ["https://img/a", "https://img/b"]);
    for req in &reqs {
        req.bearer();
        assert_eq!(req.query["user_id"], "42");
    }
    assert_eq!(reqs[0].path, "/ig_hashtag_search");
    assert_eq!(reqs[0].query["q"], "sún_set");
    for req in &reqs[1..] {
        assert_eq!(req.path, "/123/recent_media");
        assert!(req.query["fields"].contains("children{media_type,media_url}"));
    }
    assert_eq!(reqs[2].query["after"], "next");
    assert!(search(&args, &[r#"{"data":[]}"#]).0.unwrap().is_empty());
    assert!(search(&["-p", "instagram", "a b"], &[]).0.is_err());
}

#[test]
fn instagram_pagination_has_a_page_budget() {
    let cli = Cli::parse_from(["test", "-p", "instagram", "sunset"]);
    let (urls, reqs) = fixture(
        11,
        |_, i| {
            let body = if i == 0 {
                serde_json::json!({"data":[{"id":"123"}]})
            } else {
                serde_json::json!({
                    "data":[{"media_type":"IMAGE","media_url": format!("https://img/{}",i%2)}],
                    "paging":{"next":"https://untrusted.invalid","cursors":{"after":"same"}}
                })
            };
            (200, body.to_string().into_bytes())
        },
        |api, client| api.search(client, &cli, dummy).map(single_urls),
    );
    assert_eq!(urls.unwrap(), ["https://img/1", "https://img/0"]);
    assert_eq!(reqs.len(), 11);
    for req in &reqs[2..] {
        assert_eq!(req.query["after"], "same");
    }
}

fn png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(1, 1)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[test]
fn download_exact_images_without_credentials_or_overwriting() {
    use sha2::{Digest, Sha256};
    use std::{fs, process::ExitCode};
    let dir = tempfile::tempdir().unwrap();
    let cli = Cli::parse_from(["test", "sunset", "-l", "2"]);
    let (_, seen) = fixture(
        3,
        |base, i| {
            if i != 0 {
                return (200, png());
            }
            let body = serde_json::json!({"includes":{"media":[
                {"type":"photo","url":format!("{base}/a.jpg")},
                {"type":"photo","url":format!("{base}/a.jpg")},
                {"type":"photo","url":format!("{base}/b")},
                {"type":"photo","url":format!("{base}/extra")}
            ]}});
            (200, body.to_string().into_bytes())
        },
        |api, client| {
            let photos = api.search(client, &cli, dummy).unwrap().photos;
            let run = || download::run(client, &photos, dir.path(), 2).unwrap();
            let first = run();
            assert_eq!((first.saved, first.skipped, first.failed), (2, 0, 0));
            assert_eq!(first.exit_code(), ExitCode::SUCCESS);
            let path = |url: &str| dir.path().join(format!("{:x}.png", Sha256::digest(url)));
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
            for photo in &photos {
                assert_eq!(fs::read(path(&photo.urls[0])).unwrap(), png());
            }
            let existing = path(&photos[0].urls[0]);
            fs::write(&existing, b"original").unwrap();
            let second = run();
            assert_eq!((second.saved, second.skipped, second.failed), (0, 2, 0));
            assert_eq!(fs::read(existing).unwrap(), b"original");
        },
    );
    seen[0].bearer();
    for request in &seen[1..] {
        assert!(request.authorization.is_none());
        assert!(matches!(request.path.as_str(), "/a.jpg" | "/b"));
    }
}

#[test]
fn download_failure_keeps_output_clean() {
    let cli = Cli::parse_from(["test", "../../evil\\path"]);
    assert_eq!(cli.directory(), PathBuf::from("images/______evil_path"));
    let dir = tempfile::tempdir().unwrap();
    let (summary, _) = fixture(
        4,
        |_, i| match i {
            0 => (404, png()),
            1 => (200, b"<html>not an image".to_vec()),
            2 => (200, png()[..12].to_vec()),
            _ => {
                let mut bytes = png();
                bytes.resize(20 * 1024 * 1024 + 1, 0);
                (200, bytes)
            }
        },
        |api, client| {
            let urls = [
                api.x.to_owned(),
                api.flickr.to_owned(),
                api.instagram.to_owned(),
                format!("{}/large", api.instagram),
                "file:///etc/passwd".to_owned(),
                "https://name:password@example.invalid/".to_owned(),
            ];
            download::run(client, &urls.map(providers::Photo::single), dir.path(), 1).unwrap()
        },
    );
    assert_eq!((summary.saved, summary.skipped, summary.failed), (0, 0, 6));
    assert_eq!(summary.exit_code(), std::process::ExitCode::FAILURE);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn feed(base: &str, ids: &[usize]) -> Vec<u8> {
    let items: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({
                "link": format!("{base}/photos/owner/{id}/"),
                "media": {"m": format!("https://live.staticflickr.com/12/{id}_a_m.jpg")}
            })
        })
        .collect();
    json!({"items":items}).to_string().into_bytes()
}

fn photo_page(id: usize, sizes: Value, allowed: bool) -> Vec<u8> {
    let data = json!({
        "photoId": id.to_string(),
        "photoModel":{"id":id.to_string(),"sizes":sizes,"engagement":{"canDownload":allowed}}
    });
    format!("initialView: {{ name:'photo-page-scrappy-view', params: {data} }}, trailing: true")
        .into_bytes()
}

#[test]
fn quality_cli() {
    let base = ["test", "-p", "flickr", "mountains"];
    assert_eq!(
        Cli::parse_from(base).quality.unwrap_or_default(),
        Quality::Original
    );
    for (arg, expected) in [
        ("small", Quality::Small),
        ("medium", Quality::Medium),
        ("large", Quality::Large),
        ("original", Quality::Original),
    ] {
        let cli = Cli::parse_from(base.into_iter().chain(["--quality", arg]));
        assert_eq!(cli.quality, Some(expected));
    }
    assert!(Cli::try_parse_from(base.into_iter().chain(["--quality", "max"])).is_err());
    for provider in ["x", "instagram"] {
        let cli = Cli::parse_from(["test", "-p", provider, "--quality", "original", "tag"]);
        let err = providers::API
            .search(&client().unwrap(), &cli, |_| {
                panic!("must validate before login")
            })
            .unwrap_err();
        assert!(err.to_string().contains("--provider flickr"));
    }
}

#[test]
fn quality_permission_checks_each_photo_before_selecting() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "-l", "1", "mountains"]);
    let (result, requests) = fixture(
        10,
        |base, i| match i {
            0 => (200, feed(base, &[1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10])),
            1 => (200, photo_page(1, json!({}), false)),
            2 => (200, photo_page(22, json!({}), true)),
            3 => (200, b"no permission data".to_vec()),
            4 => (500, photo_page(4, json!({}), true)),
            5 => {
                let no_permission =
                    br#"initialView: {params: {"photoId":"5","photoModel":{"id":"5"}}"#;
                (200, no_permission.to_vec())
            }
            6 => {
                let partial = br#"initialView: {params: {"photoId":"6",
                    "photoModel":{"id":"6","engagement":{"canDownload":true}"#;
                (200, partial.to_vec())
            }
            7 | 8 => {
                let flag = if i == 7 {
                    "needsInterstitial"
                } else {
                    "isVideo"
                };
                let data = json!({
                    "photoId": i.to_string(),
                    "photoModel": {
                        "id": i.to_string(),
                        flag: true,
                        "engagement": {"canDownload": true}
                    }
                });
                (200, format!("initialView: {{params: {data}").into_bytes())
            }
            _ => (200, photo_page(i, json!({}), true)),
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!((result.skipped, result.failed), (3, 5));
    assert_eq!(
        single_urls(result),
        ["https://live.staticflickr.com/12/9_a_m.jpg"]
    );
    for (i, request) in requests.iter().enumerate().skip(1) {
        assert_eq!(request.path, format!("/photos/owner/{i}/"));
        assert!(request.authorization.is_none());
    }
}

#[test]
fn quality_permission_rejects_untrusted_links_and_mismatched_feed_urls() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "mountains"]);
    let (result, _) = fixture(
        1,
        |_, _| {
            let body = json!({"items": [
                {
                    "link": "https://www.flickr.com.invalid/photos/me/1/",
                    "media": {"m": "https://live.staticflickr.com/12/1_a_m.jpg"}
                },
                {
                    "link": "https://www.flickr.com/photos/me/2/",
                    "media": {"m": "https://live.staticflickr.com/12/3_a_m.jpg"}
                }
            ]});
            (200, body.to_string().into_bytes())
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert!(result.photos.is_empty());
    assert_eq!(result.failed, 2);
}

#[test]
fn quality_download_falls_back_in_order_once_per_photo() {
    use sha2::{Digest, Sha256};
    use std::fs;
    let cli = Cli::parse_from(["test", "-p", "flickr", "-l", "1", "mountains"]);
    let dir = tempfile::tempdir().unwrap();
    let (_, requests) = fixture(
        6,
        |base, i| match i {
            0 => (200, feed(base, &[1, 2])),
            1 => (
                200,
                photo_page(
                    1,
                    json!({
                        "s":{"width":240,"height":160,"url":format!("{base}/12/1_a_m.jpg")},
                        "m":{"width":500,"height":300,"url":format!("{base}/12/1_a.jpg")},
                        "z":{"width":640,"height":480,"url":format!("{base}/12/1_a_z.jpg")},
                        "o":{"width":3000,"height":2100,"url":format!("{base}/12/1_other_o.jpg")},
                        "t":{"width":100,"height":70,"url":format!("{base}/12/1_a_t.jpg")}
                    }),
                    true,
                ),
            ),
            2 => (404, png()),
            3 => (200, b"<html>".to_vec()),
            4 => (200, vec![0; 20 * 1024 * 1024 + 1]),
            _ => (200, png()),
        },
        |api, client| {
            let result = api.search(client, &cli, dummy).unwrap();
            assert_eq!(result.photos.len(), 1);
            let stats = download::run(client, &result.photos, dir.path(), 2).unwrap();
            assert_eq!((stats.saved, stats.failed, stats.skipped), (1, 0, 0));
            let path = dir.path().join(format!(
                "{:x}.png",
                Sha256::digest(&result.photos[0].urls[3])
            ));
            assert_eq!(fs::read(&path).unwrap(), png());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            fs::write(&path, b"preserve").unwrap();
            let existing = providers::Photo {
                urls: result.photos[0].urls[3..].to_vec(),
                max_side: 240,
            };
            let stats = download::run(client, &[existing], dir.path(), 2).unwrap();
            assert_eq!(stats.skipped, 1);
            assert_eq!(fs::read(path).unwrap(), b"preserve");
        },
    );
    assert!(requests.iter().all(|req| req.authorization.is_none()));
    assert_eq!(
        requests
            .iter()
            .map(|req| req.path.as_str())
            .collect::<Vec<_>>(),
        [
            "/feed",
            "/photos/owner/1/",
            "/12/1_other_o.jpg",
            "/12/1_a_z.jpg",
            "/12/1_a.jpg",
            "/12/1_a_m.jpg"
        ]
    );
}

#[test]
fn quality_download_stops_on_denial_throttling_or_disk_error() {
    use sha2::{Digest, Sha256};
    use std::fs;
    for status in [401, 403, 429, 200, 404] {
        let dir = tempfile::tempdir().unwrap();
        let (stats, _) = fixture(
            if status == 404 { 2 } else { 1 },
            |_, _| (status, png()),
            |api, client| {
                let photo = providers::Photo {
                    urls: vec![api.x.into(), api.flickr.into()],
                    max_side: 240,
                };
                if status == 200 {
                    // Force a disk error at publication with a directory at the target file path.
                    fs::create_dir(dir.path().join(format!("{:x}.png", Sha256::digest(api.x))))
                        .unwrap();
                }
                download::run(client, &[photo], dir.path(), 1).unwrap()
            },
        );
        assert_eq!((stats.saved, stats.failed, stats.skipped), (0, 1, 0));
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            usize::from(status == 200)
        );
    }
}

#[test]
fn quality_permission_stops_new_batches_on_throttling() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "-c", "1", "mountains"]);
    let (result, requests) = fixture(
        3,
        |base, i| match i {
            0 => {
                let mut body: Value = serde_json::from_slice(&feed(base, &[1, 1, 2, 3])).unwrap();
                body["items"][1]["link"] = json!(format!("{base}/photos/another-owner/1/"));
                (200, body.to_string().into_bytes())
            }
            1 => (403, photo_page(1, json!({}), true)),
            _ => (429, photo_page(2, json!({}), true)),
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!(requests[2].path, "/photos/owner/2/");
    assert!(result.photos.is_empty());
    assert_eq!((result.failed, result.skipped), (1, 1));
}

#[test]
fn quality_download_checks_actual_dimensions() {
    let cli = Cli::parse_from([
        "test",
        "-p",
        "flickr",
        "--quality",
        "small",
        "-l",
        "1",
        "mountains",
    ]);
    let dir = tempfile::tempdir().unwrap();
    let (stats, reqs) = fixture(
        4,
        |base, i| match i {
            0 => (200, feed(base, &[1])),
            1 => (
                200,
                photo_page(
                    1,
                    json!({
                        "m":{"width":500,"height":300,"url":format!("{base}/12/1_a.jpg")},
                        "s":{"width":240,"height":160,"url":format!("{base}/12/1_a_m.jpg")},
                        "t":{"width":100,"height":70,"url":format!("{base}/12/1_a_t.jpg")}
                    }),
                    true,
                ),
            ),
            2 => {
                let mut data = std::io::Cursor::new(Vec::new());
                image::GrayImage::new(10, 241)
                    .write_to(&mut data, image::ImageFormat::Png)
                    .unwrap();
                (200, data.into_inner())
            }
            _ => (200, png()),
        },
        |api, client| {
            let result = api.search(client, &cli, dummy).unwrap();
            download::run(client, &result.photos, dir.path(), 1).unwrap()
        },
    );
    assert_eq!(reqs[2].path, "/12/1_a_m.jpg");
    assert_eq!(reqs[3].path, "/12/1_a_t.jpg");
    assert_eq!((stats.saved, stats.failed), (1, 0));
}

#[test]
fn flickr_filter_feed() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "-l", "1", "-c", "1", "portrait"]);
    let original = "https://live.staticflickr.com/12/3_a_o.jpg";
    let (result, requests) = fixture(
        3,
        |base, i| match i {
            0 => {
                let mut feed: Value = serde_json::from_slice(&feed(base, &[1, 2, 3, 4])).unwrap();
                feed["items"][0]["tags"] = json!("portrait secondlife firestorm");
                feed["items"][2]["tags"] = json!("art digital model firestorm");
                (200, feed.to_string().into_bytes())
            }
            1 => (200, photo_page(2, json!({}), false)),
            _ => {
                let page = json!({
                    "photoId":"3",
                    "photoModel":{
                        "id":"3","mediaType":"photo","contentType":0,
                        "engagement":{"canDownload":true},
                        "sizes":{"o":{"width":2000,"height":3000,"url":original}}
                    }
                });
                (200, format!("initialView: {{params: {page}}}").into_bytes())
            }
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!(requests[0].path, "/feed");
    assert_eq!(requests[1].path, "/photos/owner/2/");
    assert_eq!(requests[2].path, "/photos/owner/3/");
    assert_eq!((result.skipped, result.failed), (2, 0));
    assert_eq!(single_urls(result), [original]);
}

#[test]
fn flickr_filter_empty() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "-c", "1", "portrait"]);
    let (result, requests) = fixture(
        6,
        |base, i| match i {
            0 => {
                let mut feed: Value =
                    serde_json::from_slice(&feed(base, &[1, 2, 3, 4, 5, 6])).unwrap();
                feed["items"][0]["tags"] = json!("portrait ai-art");
                feed["items"][1]["tags"] = json!("virtualPhotography");
                (200, feed.to_string().into_bytes())
            }
            1 => (200, photo_page(3, json!({}), false)),
            5 => (200, public_page(vec![])),
            _ => {
                let id = (i + 2).to_string();
                let mut page = json!({
                    "photoId":id,
                    "photoModel":{"id":id,"engagement":{"canDownload":true}}
                });
                if i == 2 {
                    page["photoModel"]["contentType"] = json!(2);
                } else if i == 3 {
                    page["photoModel"]["mediaType"] = json!("video");
                } else {
                    page["photoModel"]["description"] =
                        json!(r#"<a href="https://maps.secondlife.com/">link</a>"#);
                }
                (200, format!("initialView: {{params: {page}}}").into_bytes())
            }
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!(requests[1].path, "/photos/owner/3/");
    assert_eq!(requests[5].path, "/search/");
    assert_eq!((result.skipped, result.failed), (6, 0));
    assert!(result.photos.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let stats = download::run(&client().unwrap(), &result.photos, dir.path(), 1).unwrap();
    assert_eq!((stats.saved, stats.failed), (0, 0));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn public_page(entries: Vec<Value>) -> Vec<u8> {
    let data = json!({"main":{"search-photos-lite-models":[
        {"data":{"photos":{"data":{"_data":entries}}}}
    ]}});
    format!("<script>data={data};</script>").into_bytes()
}

fn public_entry(id: usize) -> Value {
    json!({"data":{
        "id":id.to_string(), "isPublic":true, "license":4, "pathAlias":"artist",
        "ownerNsid":"123@N00",
        "sizes":{"data":{"s":{"data":{
            "url":format!("//live.staticflickr.com/12/{id}_a_m.jpg")
        }}}}
    }})
}

fn search_photo(id: usize) -> Value {
    json!({
        "id":id.to_string(),"mediaType":"photo","contentType":0,"license":4,
        "engagement":{"canDownload":true},
        "sizes":{"o":{"width":2000,"height":3000,"url":format!("//live.staticflickr.com/12/{id}_a_o.jpg")}}
    })
}

#[test]
fn flickr_filter_fallback() {
    let cli = Cli::parse_from([
        "test",
        "-p",
        "flickr",
        "-l",
        "1",
        "-c",
        "1",
        "#café,portrait",
    ]);
    let (result, reqs) = fixture(
        8,
        |base, i| match i {
            0 => (200, feed(base, &[1])),
            1 => (200, photo_page(1, json!({}), false)),
            2 => {
                let mut entries: Vec<_> = (1..=9).map(public_entry).collect();
                entries[1]["data"]["title"] = json!("Poser animation");
                entries[2]["data"]["pathAlias"] = Value::Null;
                entries[6]["data"]["license"] = json!(1);
                (200, public_page(entries))
            }
            _ => {
                let mut photo = search_photo(i);
                match i {
                    3 => photo["engagement"]["canDownload"] = json!(false),
                    4 => photo["description"] = json!("Made in Second Life."),
                    5 => photo["license"] = json!(5),
                    6 => photo["sizes"] = json!({}),
                    7 => photo["license"] = json!(1),
                    _ => {}
                }
                let page = json!({"photoId":i.to_string(),"photoModel":photo});
                (200, format!("initialView: {{params: {page}}}").into_bytes())
            }
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!(
        reqs.iter()
            .map(|request| request.path.as_str())
            .collect::<Vec<_>>(),
        [
            "/feed",
            "/photos/owner/1/",
            "/search/",
            "/photos/123@N00/3/",
            "/photos/artist/4/",
            "/photos/artist/5/",
            "/photos/artist/6/",
            "/photos/artist/7/"
        ]
    );
    assert!(reqs.iter().all(|request| request.authorization.is_none()));
    let query = &reqs[2].query;
    assert_eq!(query.len(), 6);
    assert_eq!(query["page"], "1");
    assert_eq!(query["tags"], "café,portrait");
    assert_eq!(query["tag_mode"], "all");
    assert_eq!(query["content_type"], "1");
    assert_eq!(query["safe_search"], "1");
    assert_eq!(query["license"], "1,2,3,4,5,6,9,10");
    assert_eq!((result.skipped, result.failed), (6, 0));
    assert_eq!(
        single_urls(result),
        ["https://live.staticflickr.com/12/7_a_o.jpg"]
    );
}

#[test]
fn flickr_filter_stop_after_empty_full_or_failed_feed() {
    for (limit, status) in [("1", 200), ("3", 401), ("3", 403), ("3", 429), ("3", 500)] {
        let cli = Cli::parse_from(["test", "-p", "flickr", "-l", limit, "portrait"]);
        let (result, _) = fixture(
            2,
            |base, i| match i {
                0 => (200, feed(base, &[1])),
                _ => (status, photo_page(1, json!({}), true)),
            },
            |api, client| api.search(client, &cli, dummy).unwrap(),
        );
        assert_eq!(result.photos.len(), usize::from(status == 200));
        assert_eq!(result.failed, usize::from(status == 429 || status == 500));
    }
    assert!(
        search(&["-p", "flickr", "portrait"], &[r#"{"items":[]}"#])
            .0
            .unwrap()
            .is_empty()
    );
}

#[test]
fn flickr_filter_stop_on_malformed_or_untrusted_public_results() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "portrait"]);
    for status in [200, 403, 429] {
        let (result, _) = fixture(
            3,
            |base, i| match i {
                0 => (200, feed(base, &[1])),
                1 => (200, photo_page(1, json!({}), false)),
                _ => (
                    status,
                    br#"{"main":{"search-photos-lite-models":["#.to_vec(),
                ),
            },
            |api, client| api.search(client, &cli, dummy),
        );
        assert!(result.is_err());
    }
    let (result, _) = fixture(
        3,
        |base, i| match i {
            0 => (200, feed(base, &[1])),
            1 => (200, photo_page(1, json!({}), false)),
            _ => {
                let mut entries = vec![public_entry(2); 26];
                entries[0]["data"]["pathAlias"] = json!("../../outside");
                entries[1]["data"]["sizes"]["data"]["s"]["data"]["url"] =
                    json!("https://bad.invalid/12/2_a_m.jpg");
                entries[2]["data"]["isPublic"] = json!(false);
                for item in &mut entries[3..25] {
                    item["data"]["license"] = json!(0);
                }
                (200, public_page(entries))
            }
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert!(result.photos.is_empty());
    assert_eq!(result.failed, 2);
}

fn numbered_page(number: usize, entries: Vec<Value>, end: bool) -> Vec<u8> {
    let mut rows = vec![Value::Null; (number - 1) * 25];
    rows.extend(entries);
    let data = json!({"main":{"search-photos-lite-models":[{"data":{
        "apiParams":{"page":number.to_string()},
        "photos":{"data":{"_data":rows,"fetchedEnd":end,"totalItems":4000}}
    }}]}});
    format!("<script>data={data};</script>").into_bytes()
}

fn licensed_photo(id: usize) -> Vec<u8> {
    let page = json!({"photoId":id.to_string(),"photoModel":search_photo(id)});
    format!("initialView: {{params: {page}}}").into_bytes()
}

#[test]
fn flickr_pagination_fill() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "-c", "1", "-l", "26", "#café,sky"]);
    let (result, requests) = fixture(
        29,
        |base, i| match i {
            0 => (200, feed(base, &[1])),
            1 => (200, photo_page(1, json!({}), true)),
            2 => (
                200,
                numbered_page(1, (1..=25).map(public_entry).collect(), false),
            ),
            3..=26 => (200, licensed_photo(i - 1)),
            27 => (
                200,
                numbered_page(2, (25..=27).map(public_entry).collect(), false),
            ),
            _ => (200, licensed_photo(26)),
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!((result.photos.len(), result.failed), (26, 0));
    assert_eq!(
        result.photos[0].urls[0],
        "https://live.staticflickr.com/12/1_a_m.jpg"
    );
    assert!(requests.iter().all(|req| req.authorization.is_none()));
    for (page, idx) in [(1, 2), (2, 27)] {
        let req = &requests[idx];
        assert_eq!(req.path, "/search/");
        assert_eq!(req.query.len(), 6);
        assert_eq!(req.query["page"], page.to_string());
        assert_eq!(req.query["tags"], "café,sky");
        assert_eq!(req.query["tag_mode"], "all");
        assert_eq!(req.query["content_type"], "1");
        assert_eq!(req.query["safe_search"], "1");
        assert_eq!(req.query["license"], "1,2,3,4,5,6,9,10");
    }
    for id in 2..=26 {
        let req = &requests[if id == 26 { 28 } else { id + 1 }];
        assert_eq!(req.path, format!("/photos/artist/{id}/"));
        assert_eq!(
            result.photos[id - 1].urls[0],
            format!("https://live.staticflickr.com/12/{id}_a_o.jpg")
        );
    }
}

#[test]
fn flickr_pagination_stop_after_filtered_and_short_pages() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "-c", "1", "portrait"]);
    let (result, requests) = fixture(
        7,
        |base, i| match i {
            0 => (200, feed(base, &[1])),
            1 => (200, photo_page(1, json!({}), false)),
            2 => {
                let mut entry = public_entry(2);
                entry["data"]["license"] = json!(0);
                (200, numbered_page(1, vec![entry], false))
            }
            3 => (200, numbered_page(2, vec![public_entry(3)], false)),
            4 => (404, vec![]),
            5 => (200, numbered_page(3, vec![public_entry(4)], true)),
            _ => (200, licensed_photo(4)),
        },
        |api, client| api.search(client, &cli, dummy).unwrap(),
    );
    assert_eq!(requests[5].query["page"], "3");
    assert_eq!((result.skipped, result.failed), (2, 0));
    assert_eq!(
        single_urls(result),
        ["https://live.staticflickr.com/12/4_a_o.jpg"]
    );
}

#[test]
fn flickr_pagination_stop_on_empty_repeat_cap_or_satisfied_limit() {
    for (mode, pages) in [("empty", 1), ("repeat", 2), ("cap", 20), ("satisfied", 0)] {
        let cli = Cli::parse_from(["test", "-p", "flickr", "-l", "1", "portrait"]);
        let (result, requests) = fixture(
            pages + 2,
            |base, i| match i {
                0 => (200, feed(base, &[1])),
                1 => (200, photo_page(1, json!({}), mode == "satisfied")),
                _ => {
                    let mut entry = public_entry(if mode == "repeat" { 2 } else { i });
                    entry["data"]["title"] = json!("Digital art");
                    let rows = if mode == "empty" { vec![] } else { vec![entry] };
                    (200, numbered_page(i - 1, rows, false))
                }
            },
            |api, client| api.search(client, &cli, dummy).unwrap(),
        );
        assert_eq!(result.failed, 0);
        assert_eq!(result.photos.len(), usize::from(mode == "satisfied"));
        assert_eq!(
            requests.iter().filter(|req| req.path == "/search/").count(),
            pages
        );
    }
}

#[test]
fn flickr_pagination_error_preserves_previous_pages() {
    let cli = Cli::parse_from(["test", "-p", "flickr", "portrait"]);
    for failure in [
        (200, numbered_page(3, vec![public_entry(3)], true)),
        (200, b"<html>unexpected response".to_vec()),
        (403, vec![]),
        (429, vec![]),
        (500, vec![]),
    ] {
        let (result, reqs) = fixture(
            5,
            |base, i| match i {
                0 => (200, feed(base, &[1])),
                1 => (200, photo_page(1, json!({}), true)),
                2 => (200, numbered_page(1, vec![public_entry(2)], false)),
                3 => (200, licensed_photo(2)),
                _ => failure.clone(),
            },
            |api, client| api.search(client, &cli, dummy).unwrap(),
        );
        assert_eq!(reqs[4].query["page"], "2");
        assert_eq!(result.failed, 1);
        assert_eq!(
            single_urls(result),
            [
                "https://live.staticflickr.com/12/1_a_m.jpg",
                "https://live.staticflickr.com/12/2_a_o.jpg"
            ]
        );
    }
}
