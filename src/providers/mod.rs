mod flickr;
mod instagram;
mod x;

use std::{collections::HashSet, io::Read};

use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{
    StatusCode,
    blocking::{Client, RequestBuilder},
};
use serde::de::DeserializeOwned;

use crate::{Cli, Provider, Quality};

pub struct Endpoints<'a> {
    pub x: &'a str,
    pub instagram: &'a str,
    pub flickr: &'a str,
}

pub const API: Endpoints = Endpoints {
    x: "https://api.x.com/2/tweets/search/recent",
    instagram: "https://graph.facebook.com/v27.0",
    flickr: "https://www.flickr.com/services/feeds/photos_public.gne",
};

type Credential = fn(&str) -> Result<String>;

#[derive(Debug)]
pub struct Photo {
    pub urls: Vec<String>,
    pub max_side: u32,
}

impl Photo {
    pub fn single(url: String) -> Self {
        Self {
            urls: vec![url],
            max_side: Quality::Original.max_side(),
        }
    }
}

#[derive(Default, Debug)]
pub struct Search {
    pub photos: Vec<Photo>,
    pub skipped: usize,
    pub failed: usize,
}

impl Endpoints<'_> {
    pub fn search(&self, client: &Client, cli: &Cli, credential: Credential) -> Result<Search> {
        ensure!(
            matches!(cli.provider, Provider::Flickr) || cli.quality.is_none(),
            "--quality requires --provider flickr"
        );
        let limit = usize::from(cli.limit);
        let urls = match cli.provider {
            Provider::X => x::search(
                client,
                self.x,
                &cli.term,
                limit,
                &credential("X_BEARER_TOKEN")?,
            ),
            Provider::Instagram => {
                instagram::search(client, self.instagram, &cli.term, limit, credential)
            }
            Provider::Flickr => return flickr::search(client, self.flickr, cli),
        }?;
        Ok(Search {
            photos: urls.into_iter().map(Photo::single).collect(),
            ..Search::default()
        })
    }
}

// Keep signed URLs, echoed queries, provider responses and credentials out of errors.
fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    const MAX_BYTES: u64 = 4 * 1024 * 1024;
    let response = request
        .send()
        .map_err(|_| anyhow!("search request failed, check the network and credentials"))?;
    let status = response.status();
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            bail!("search returned {status}, check credentials and API permissions")
        }
        StatusCode::TOO_MANY_REQUESTS => bail!("search rate limited ({status}), try again later"),
        _ => ensure!(status.is_success(), "search returned {status}"),
    }
    let mut body = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut body)?;
    ensure!(
        body.len() as u64 <= MAX_BYTES,
        "search response exceeds 4 MiB"
    );
    serde_json::from_slice(&body).map_err(|_| anyhow!("invalid JSON or unexpected search response"))
}

struct Page {
    urls: Vec<String>,
    next: Option<String>,
}

fn pages(
    limit: usize,
    provider: Provider,
    mut fetch: impl FnMut(Option<&str>) -> Result<Page>,
) -> Result<Vec<String>> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor = None;
    // Instagram's cursor can repeat while the results change. Cap requests even on fresh cursors.
    for _ in 0..10 {
        let page = fetch(cursor.as_deref())?;
        for url in page.urls {
            if seen.insert(url.clone()) {
                urls.push(url);
                if urls.len() == limit {
                    return Ok(urls);
                }
            }
        }
        let Some(next) = page.next.filter(|value| !value.is_empty()) else {
            break;
        };
        if matches!(provider, Provider::X) && !cursors.insert(next.clone()) {
            break;
        }
        cursor = Some(next);
    }
    Ok(urls)
}
