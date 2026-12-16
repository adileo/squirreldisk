//! **Everything SquirrelDisk ever sends about sponsors is in this file.**
//!
//! | When                        | Request                                   | Contains                          |
//! |-----------------------------|-------------------------------------------|-----------------------------------|
//! | at launch                   | `GET  /ads.json?v=<app version>`          | app version, OS and CPU type      |
//! | every hour while open       | `GET  /ads.json?v=<app version>&ping=1`   | the same, marked as not a launch  |
//! | when an ad with a picture is shown, as its cache allows | `GET /<picture>` | which picture: the ad shown |
//! | when you click the banner   | browser opens `GET /c/<ad id>?p=<place>`  | ad id + "home"/"panel"            |
//! | at most once a day          | `POST /impressions`                       | `{v, counts:[{ad, placement, n}]}`|
//!
//! Every request carries the User-Agent `SquirrelDisk/<version> (<os>; <arch>)`,
//! for example `SquirrelDisk/2.5.1 (macos; aarch64)`.
//!
//! No user id, device id, cookie, timestamp, path, file name, interest or disk
//! information is ever included. Interests are only used locally to choose
//! among ads that were all downloaded anyway. The picture of the ad shown is
//! downloaded from this server only, never from a sponsor's, and kept as long
//! as its cache headers allow (asked again with `If-None-Match` and
//! `If-Modified-Since`).
//!
//! The server counts `/ads.json` requests without `ping` as launches, and
//! all of them to know how many copies are open. From the IP address it
//! derives the country and city and a monthly pseudonymous code to count daily
//! users; the address itself is not stored (see web/lib/analytics.ts).

use super::Ad;
use std::collections::HashMap;
use std::sync::Mutex;

pub const API: &str = "https://www.squirreldisk.com";

#[cfg(target_os = "macos")]
macro_rules! os { () => { "macos" } }
#[cfg(target_os = "windows")]
macro_rules! os { () => { "windows" } }
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
macro_rules! os { () => { "linux" } }

#[cfg(target_arch = "aarch64")]
macro_rules! arch { () => { "aarch64" } }
#[cfg(target_arch = "x86_64")]
macro_rules! arch { () => { "x86_64" } }
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
macro_rules! arch { () => { "other" } }

const UA: &str = concat!("SquirrelDisk/", env!("CARGO_PKG_VERSION"), " (", os!(), "; ", arch!(), ")");

#[derive(serde::Deserialize)]
struct Catalog {
    #[serde(default)]
    ads: Vec<Ad>,
}

/// `GET /ads.json`: the same request for every user. `still_open` marks the
/// hourly refresh of an app that is still open, so it isn't counted as a launch.
pub fn fetch_catalog(still_open: bool) -> Option<Vec<Ad>> {
    let url = format!("{API}/ads.json?v={}{}", env!("CARGO_PKG_VERSION"), if still_open { "&ping=1" } else { "" });
    let mut resp = ureq::get(&url).header("User-Agent", UA).call().ok()?;
    let catalog: Catalog = resp.body_mut().read_json().ok()?;
    Some(clean(catalog.ads, false))
}

/// A catalog from a file, to try ads out (`SQUIRRELDISK_ADS`). Its pictures
/// are paths relative to the file.
pub fn read_catalog_file(path: &std::path::Path) -> Option<Vec<Ad>> {
    let catalog: Catalog = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some(clean(catalog.ads, true))
}

/// Keeps only safe links, short texts, ids usable in a URL path and
/// pictures on this server (`local`: any picture).
fn clean(ads: Vec<Ad>, local: bool) -> Vec<Ad> {
    ads.into_iter()
        .filter(|a| a.url.starts_with("https://") && !a.title.trim().is_empty())
        .filter(|a| !a.id.is_empty() && a.id.len() <= 64 && a.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|mut a| {
            a.title = a.title.chars().take(80).collect();
            a.text = a.text.chars().take(160).collect();
            if !local {
                let ours = |u: &String| u.starts_with(&format!("{API}/"));
                if !ours(&a.image) {
                    a.image.clear();
                }
                a.images.retain(ours);
            }
            a.images.truncate(4);
            a
        })
        .collect()
}

/// The answer to [`fetch_image`].
pub struct ImageResponse {
    /// The picture; None when the server says the copy we have is current (304).
    pub body: Option<Vec<u8>>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub cache_control: Option<String>,
}

/// `GET <picture>`, at most [`super::images::MAX_BYTES`]; conditional when
/// we have a copy (`etag`, `last_modified`).
pub fn fetch_image(url: &str, etag: Option<&str>, last_modified: Option<&str>) -> Option<ImageResponse> {
    let mut req = ureq::get(url).header("User-Agent", UA);
    if let Some(e) = etag {
        req = req.header("If-None-Match", e);
    }
    if let Some(l) = last_modified {
        req = req.header("If-Modified-Since", l);
    }
    let mut resp = req.call().ok()?;
    let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (etag, last_modified, cache_control) = (header("etag"), header("last-modified"), header("cache-control"));
    let body = match resp.status().as_u16() {
        304 => None,
        200 => Some(resp.body_mut().with_config().limit(super::images::MAX_BYTES).read_to_vec().ok()?),
        _ => return None,
    };
    Some(ImageResponse { body, etag, last_modified, cache_control })
}

/// `GET /c/<id>?p=<placement>`: opened in the browser; the server counts
/// the click and redirects to the sponsor. No cookie is set.
pub fn click_redirect(ad_id: &str, placement: &str) -> String {
    format!("{API}/c/{ad_id}?p={placement}")
}

/// Views counted locally and reported as daily totals.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct PendingCounts {
    /// "ad|placement" → views
    counts: HashMap<String, u32>,
    /// Day number (days since 1970) of the last successful report.
    last_report_day: u64,
}

fn today() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0)
}

impl PendingCounts {
    fn path() -> Option<std::path::PathBuf> {
        crate::settings::config_dir().map(|d| d.join("sponsor_counts.json"))
    }
    pub fn load() -> Self {
        Self::path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if let (Some(p), Ok(s)) = (Self::path(), serde_json::to_string(self)) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, s);
        }
    }
    pub fn add(&mut self, ad: &str, placement: &str) {
        *self.counts.entry(format!("{ad}|{placement}")).or_insert(0) += 1;
    }
    pub fn totals(&self) -> &HashMap<String, u32> {
        &self.counts
    }
}

/// The only body ever POSTed.
#[derive(serde::Serialize)]
struct ImpressionReport<'a> {
    v: &'a str,
    counts: Vec<Count<'a>>,
}

#[derive(serde::Serialize)]
struct Count<'a> {
    ad: &'a str,
    placement: &'a str,
    n: u32,
}

/// `POST /impressions`: at most once per day, only if there is something to say.
pub fn report_counts_if_due(pending: &Mutex<PendingCounts>) {
    let body = {
        let p = pending.lock().unwrap();
        if p.counts.is_empty() || p.last_report_day >= today() {
            return;
        }
        let counts = p
            .counts
            .iter()
            .filter_map(|(k, n)| k.split_once('|').map(|(ad, placement)| (ad.to_string(), placement.to_string(), *n)))
            .collect::<Vec<_>>();
        counts
    };
    let report = ImpressionReport {
        v: env!("CARGO_PKG_VERSION"),
        counts: body.iter().map(|(ad, placement, n)| Count { ad, placement, n: *n }).collect(),
    };
    let ok = ureq::post(&format!("{API}/impressions")).header("User-Agent", UA).send_json(&report).map(|r| r.status().is_success()).unwrap_or(false);
    if ok {
        let mut p = pending.lock().unwrap();
        p.counts.clear();
        p.last_report_day = today();
        p.save();
    }
}
