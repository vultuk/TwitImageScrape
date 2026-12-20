//! Real HTTP against local fixtures. No account, internet connection or real token required.
use super::*;
use anyhow::bail;
use reqwest::Url;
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
        (run(&endpoints, &client), worker.join().unwrap())
    })
}

fn search(args: &[&str], replies: &[&str]) -> (Result<Vec<String>>, Vec<Request>) {
    let cli = Cli::parse_from(["test"].into_iter().chain(args.iter().copied()));
    fixture(
        replies.len(),
        |_, i| (200, replies[i].as_bytes().to_vec()),
        |api, client| api.search(client, &cli, dummy),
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
    let (urls, reqs) = search(
        &args,
        &[
            r#"{"items":[{"media":{"m":"https://img/a.jpg?x=2&y=1"}},{"media":{"m":"https://img/b.jpg"}}]}"#,
        ],
    );
    assert_eq!(
        urls.unwrap(),
        ["https://img/a.jpg?x=2&y=1", "https://img/b.jpg"]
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
            |api, client| api.search(client, &cli, dummy),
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
        |api, client| api.search(client, &cli, dummy),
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
            let urls = api.search(client, &cli, dummy).unwrap();
            let run = || download::run(client, &urls, dir.path(), 2).unwrap();
            let first = run();
            assert_eq!((first.saved, first.skipped, first.failed), (2, 0, 0));
            assert_eq!(first.exit_code(), ExitCode::SUCCESS);
            let path = |url: &str| dir.path().join(format!("{:x}.png", Sha256::digest(url)));
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
            for url in &urls {
                assert_eq!(fs::read(path(url)).unwrap(), png());
            }
            let existing = path(&urls[0]);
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
            download::run(client, &urls, dir.path(), 1).unwrap()
        },
    );
    assert_eq!((summary.saved, summary.skipped, summary.failed), (0, 0, 6));
    assert_eq!(summary.exit_code(), std::process::ExitCode::FAILURE);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
