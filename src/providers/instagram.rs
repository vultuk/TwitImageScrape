use anyhow::{Result, ensure};
use reqwest::blocking::Client;
use serde::Deserialize;

use super::{Credential, Page, Provider, json, pages};

#[derive(Deserialize)]
struct Lookup {
    data: Vec<Hashtag>,
}

#[derive(Deserialize)]
struct Hashtag {
    id: String,
}

#[derive(Deserialize)]
struct Recent {
    data: Vec<Media>,
    paging: Option<Paging>,
}

#[derive(Deserialize)]
struct Paging {
    next: Option<String>,
    cursors: Option<Cursors>,
}

#[derive(Deserialize)]
struct Cursors {
    after: Option<String>,
}

#[derive(Deserialize)]
struct Media {
    media_type: String,
    media_url: Option<String>,
    children: Option<Children>,
}

#[derive(Deserialize)]
struct Children {
    data: Vec<Media>,
}

impl Media {
    fn image(self) -> Option<String> {
        self.media_url.filter(|_| self.media_type == "IMAGE")
    }
}

fn numeric(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit())
}

pub fn search(
    client: &Client,
    base: &str,
    term: &str,
    limit: usize,
    credential: Credential,
) -> Result<Vec<String>> {
    let tag = term.strip_prefix('#').unwrap_or(term);
    ensure!(
        tag.chars().all(|c| c.is_alphanumeric() || c == '_') && !tag.is_empty(),
        "Instagram requires a single hashtag"
    );
    let user = credential("INSTAGRAM_USER_ID")?;
    ensure!(numeric(&user), "INSTAGRAM_USER_ID must be numeric");
    let token = credential("INSTAGRAM_ACCESS_TOKEN")?;
    let get = |path: &str| {
        client
            .get(format!("{base}/{path}"))
            .bearer_auth(&token)
            .query(&[("user_id", &user)])
    };
    let lookup: Lookup = json(get("ig_hashtag_search").query(&[("q", tag)]))?;
    let Some(hashtag) = lookup.data.first() else {
        return Ok(Vec::new());
    };
    ensure!(
        numeric(&hashtag.id),
        "expected a numeric Instagram hashtag ID"
    );
    pages(limit, Provider::Instagram, |cursor| {
        let mut request = get(&format!("{}/recent_media", hashtag.id)).query(&[(
            "fields",
            "media_type,media_url,children{media_type,media_url}",
        )]);
        if let Some(after) = cursor {
            request = request.query(&[("after", after)]);
        }
        let result: Recent = json(request)?;
        let mut urls = Vec::new();
        for media in result.data {
            if media.media_type == "CAROUSEL_ALBUM" {
                if let Some(children) = media.children {
                    urls.extend(children.data.into_iter().filter_map(Media::image));
                }
            } else if let Some(url) = media.image() {
                urls.push(url);
            }
        }
        // Never follow a server-provided URL with a bearer token.
        let next = result.paging.and_then(|p| {
            p.next?;
            p.cursors?.after
        });
        Ok(Page { urls, next })
    })
}
