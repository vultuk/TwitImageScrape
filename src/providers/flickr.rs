use anyhow::Result;
use reqwest::blocking::Client;
use serde::Deserialize;

use super::{Page, Provider, json, pages};

#[derive(Deserialize)]
struct Feed {
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    media: Media,
}

#[derive(Deserialize)]
struct Media {
    m: String,
}

pub fn search(client: &Client, endpoint: &str, term: &str, limit: usize) -> Result<Vec<String>> {
    pages(limit, Provider::Flickr, |_| {
        let feed: Feed = json(client.get(endpoint).query(&[
            ("tags", term.strip_prefix('#').unwrap_or(term)),
            ("format", "json"),
            ("nojsoncallback", "1"),
        ]))?;
        Ok(Page {
            urls: feed.items.into_iter().map(|item| item.media.m).collect(),
            next: None,
        })
    })
}
