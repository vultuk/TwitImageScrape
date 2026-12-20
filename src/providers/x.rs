use anyhow::{Result, ensure};
use reqwest::blocking::Client;
use serde::Deserialize;

use super::{Page, Provider, json, pages};

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    includes: Includes,
    #[serde(default)]
    meta: Meta,
    errors: Option<Vec<serde::de::IgnoredAny>>,
}

#[derive(Default, Deserialize)]
struct Includes {
    #[serde(default)]
    media: Vec<Media>,
}

#[derive(Deserialize)]
struct Media {
    r#type: String,
    url: Option<String>,
}

#[derive(Default, Deserialize)]
struct Meta {
    next_token: Option<String>,
}

pub fn search(
    client: &Client,
    endpoint: &str,
    term: &str,
    limit: usize,
    token: &str,
) -> Result<Vec<String>> {
    let query = format!("({term}) has:images");
    let count = limit.clamp(10, 100).to_string();
    pages(limit, Provider::X, |cursor| {
        let mut request = client.get(endpoint).bearer_auth(token).query(&[
            ("query", query.as_str()),
            ("expansions", "attachments.media_keys"),
            ("media.fields", "url,type"),
            ("max_results", count.as_str()),
        ]);
        if let Some(next) = cursor {
            request = request.query(&[("next_token", next)]);
        }
        let result: Search = json(request)?;
        ensure!(
            result.errors.is_none_or(|errors| errors.is_empty())
                || !result.includes.media.is_empty(),
            "X returned search errors, check the query and API access"
        );
        Ok(Page {
            urls: result
                .includes
                .media
                .into_iter()
                .filter(|m| m.r#type == "photo")
                .filter_map(|m| m.url)
                .collect(),
            next: result.meta.next_token,
        })
    })
}
