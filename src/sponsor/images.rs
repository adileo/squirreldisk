//! Sponsor pictures: PNG, JPEG and GIF, animated or not.
//!
//! Only the pictures of the ad shown are downloaded. They are kept on disk as
//! long as the server's `Cache-Control` allows, then asked again with their
//! `ETag` / `Last-Modified` (a 304 keeps the copy); without a connection the
//! copy is used even if stale. Files of ads that left the catalog are removed.

use super::Ad;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Larger files are not downloaded.
pub const MAX_BYTES: u64 = 4 << 20;
/// Larger pictures are not decoded.
const MAX_SIDE: u32 = 4096;
/// Frames are scaled down to fit this box: about twice the banner's size.
const FIT: (u32, u32) = (1000, 400);
/// An animation is cut here…
const MAX_FRAMES: usize = 300;
/// …or when its frames would take more memory than this.
const MAX_DECODED: usize = 64 << 20;

/// One frame: RGBA pixels and how long it shows.
pub struct Frame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// A decoded picture; every frame has the same size.
pub struct Picture {
    pub size: [usize; 2],
    pub frames: Vec<Frame>,
}

/// Where a picture is.
pub enum State {
    Loading,
    Ready(Arc<Picture>),
    /// Not downloaded or not decoded: the ad shows its texts.
    Failed,
}

/// Pictures by URL, filled in the background.
pub type Store = Arc<Mutex<HashMap<String, State>>>;

fn cache_dir() -> Option<PathBuf> {
    crate::settings::config_dir().map(|d| d.join("sponsor-images"))
}

fn cache_name(url: &str) -> String {
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(url.as_bytes()))
}

/// What the server said about a cached picture.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Meta {
    etag: Option<String>,
    last_modified: Option<String>,
    /// Usable without asking until this time (seconds since 1970).
    fresh_until: u64,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What `Cache-Control` allows: whether to keep a copy, and for how long it
/// needs no new request (seconds).
fn freshness(cache_control: Option<&str>) -> (bool, u64) {
    let mut age = 0;
    for d in cache_control.unwrap_or("").split(',').map(|d| d.trim().to_ascii_lowercase()) {
        if d == "no-store" {
            return (false, 0);
        }
        if d == "no-cache" {
            return (true, 0);
        }
        if let Some(v) = d.strip_prefix("max-age=") {
            age = v.trim_matches('"').parse().unwrap_or(0);
        }
    }
    (true, age)
}

/// Starts loading in the background the pictures in `urls` not asked for
/// yet. `local` (development) reads them from that folder instead.
pub fn request<'a>(store: &Store, urls: impl Iterator<Item = &'a str>, local: Option<&Path>) {
    for url in urls {
        {
            let mut s = store.lock().unwrap();
            if s.contains_key(url) {
                continue;
            }
            s.insert(url.to_string(), State::Loading);
        }
        let (store, url, local) = (store.clone(), url.to_string(), local.map(Path::to_path_buf));
        std::thread::spawn(move || {
            let bytes = match &local {
                Some(dir) => std::fs::read(dir.join(&url)).ok(),
                None => cached_or_fetched(&url),
            };
            let state = match bytes.as_deref().and_then(decode) {
                Some(p) => State::Ready(Arc::new(p)),
                None => State::Failed,
            };
            store.lock().unwrap().insert(url, state);
        });
    }
}

/// The picture at `url`, from the disk cache while it is fresh, else from
/// the server (conditionally, if we have a copy).
fn cached_or_fetched(url: &str) -> Option<Vec<u8>> {
    let dir = cache_dir();
    let data = dir.as_ref().map(|d| d.join(cache_name(url)));
    let meta_file = dir.as_ref().map(|d| d.join(format!("{}.json", cache_name(url))));
    let cached = data.as_ref().and_then(|f| std::fs::read(f).ok());
    let meta: Meta = meta_file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if cached.is_some() && now() < meta.fresh_until {
        return cached;
    }
    let have = cached.is_some();
    let resp = super::wire::fetch_image(url, meta.etag.as_deref().filter(|_| have), meta.last_modified.as_deref().filter(|_| have));
    let Some(resp) = resp else {
        // offline or refused: the copy we have, however old
        return cached;
    };
    let (keep, age) = freshness(resp.cache_control.as_deref());
    let save_meta = |m: &Meta| {
        if let (Some(f), Ok(s)) = (meta_file.as_ref(), serde_json::to_string(m)) {
            let _ = std::fs::write(f, s);
        }
    };
    match resp.body {
        // 304: ours is current
        None => {
            let cached = cached?;
            save_meta(&Meta { etag: resp.etag.or(meta.etag), last_modified: resp.last_modified.or(meta.last_modified), fresh_until: now() + age });
            Some(cached)
        }
        Some(bytes) => {
            if let (Some(data), true) = (data.as_ref(), keep && decode(&bytes).is_some()) {
                let _ = std::fs::create_dir_all(data.parent().unwrap());
                let tmp = data.with_extension("part");
                if std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, data).is_ok() {
                    save_meta(&Meta { etag: resp.etag, last_modified: resp.last_modified, fresh_until: now() + age });
                }
            } else {
                // not to be kept (no-store), or broken
                for f in [data.as_ref(), meta_file.as_ref()].into_iter().flatten() {
                    let _ = std::fs::remove_file(f);
                }
            }
            Some(bytes)
        }
    }
}

/// Removes cached pictures no ad of the catalog uses.
pub fn prune_cache(ads: &[Ad]) {
    let Some(dir) = cache_dir() else { return };
    let keep: Vec<String> = ads.iter().flat_map(|a| a.picture_urls()).map(cache_name).collect();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let stem = name.split('.').next().unwrap_or("");
        if !keep.iter().any(|k| k == stem) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_image_width = Some(MAX_SIDE);
    l.max_image_height = Some(MAX_SIDE);
    l.max_alloc = Some(256 << 20);
    l
}

/// Scales `img` down to fit [`FIT`], keeping its proportions.
fn fit(img: image::RgbaImage) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let k = (FIT.0 as f32 / w as f32).min(FIT.1 as f32 / h as f32);
    if k >= 1.0 {
        return img;
    }
    let (nw, nh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// Decodes a PNG, JPEG or GIF. None if it is something else, broken or too large.
pub fn decode(bytes: &[u8]) -> Option<Picture> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    let mut frames = Vec::new();
    match format {
        image::ImageFormat::Gif => {
            use image::AnimationDecoder;
            let mut dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
            image::ImageDecoder::set_limits(&mut dec, limits()).ok()?;
            let mut used = 0;
            for f in dec.into_frames().take(MAX_FRAMES) {
                let Ok(f) = f else { break };
                let (n, d) = f.delay().numer_denom_ms();
                let ms = if d == 0 { 0 } else { n / d };
                // as browsers do: a delay this short means "default", 0.1 s
                let delay_ms = if ms < 20 { 100 } else { ms };
                let img = fit(f.into_buffer());
                used += img.len();
                if used > MAX_DECODED && !frames.is_empty() {
                    break;
                }
                frames.push((img, delay_ms));
            }
        }
        image::ImageFormat::Png | image::ImageFormat::Jpeg => {
            let mut r = image::ImageReader::with_format(Cursor::new(bytes), format);
            r.limits(limits());
            frames.push((fit(r.decode().ok()?.to_rgba8()), 0));
        }
        _ => return None,
    }
    let (w, h) = frames.first()?.0.dimensions();
    // every frame of a GIF has the canvas size; keep only those that match
    frames.retain(|(f, _)| f.dimensions() == (w, h));
    Some(Picture {
        size: [w as usize, h as usize],
        frames: frames.into_iter().map(|(f, delay_ms)| Frame { rgba: f.into_raw(), delay_ms }).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255])).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    fn gif(frames: usize, delay_cs: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            for i in 0..frames {
                let img = image::RgbaImage::from_pixel(40, 10, image::Rgba([i as u8 * 40, 0, 0, 255]));
                let delay = image::Delay::from_numer_denom_ms(delay_cs as u32 * 10, 1);
                enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).unwrap();
            }
        }
        out
    }

    #[test]
    fn still_pictures_scale_down() {
        let p = decode(&png(2000, 200)).unwrap();
        assert_eq!(p.size, [1000, 100]);
        assert_eq!(p.frames.len(), 1);
        assert_eq!(p.frames[0].rgba.len(), 1000 * 100 * 4);
        let small = decode(&png(300, 40)).unwrap();
        assert_eq!(small.size, [300, 40]);
    }

    #[test]
    fn animations_keep_their_timing() {
        let p = decode(&gif(3, 5)).unwrap();
        assert_eq!(p.frames.len(), 3);
        assert!(p.frames.iter().all(|f| f.delay_ms == 50));
        // 0 or 1 hundredths: the browsers' default
        assert!(decode(&gif(2, 1)).unwrap().frames.iter().all(|f| f.delay_ms == 100));
    }

    /// `SD_TEST_PICTURE=<file> cargo test -- --ignored decodes_a_file`
    #[test]
    #[ignore]
    fn decodes_a_file() {
        let bytes = std::fs::read(std::env::var("SD_TEST_PICTURE").unwrap()).unwrap();
        let p = decode(&bytes).expect("not decoded");
        eprintln!("{:?}, {} frames", p.size, p.frames.len());
    }

    /// Against a server answering 200 with an ETag and `max-age=0`, then 304
    /// with `max-age=3600`: three rounds, two requests (the second conditional).
    /// `SD_TEST_IMAGE_URL=<url> SQUIRRELDISK_CONFIG_DIR=<tmp> cargo test -- --ignored http_cache`
    #[test]
    #[ignore]
    fn http_cache() {
        let url = std::env::var("SD_TEST_IMAGE_URL").unwrap();
        for i in 0..3 {
            let bytes = cached_or_fetched(&url).expect("no picture");
            assert!(decode(&bytes).is_some(), "round {i}");
        }
    }

    #[test]
    fn cache_control() {
        assert_eq!(freshness(Some("public, max-age=3600")), (true, 3600));
        assert_eq!(freshness(Some("max-age=600, no-cache")), (true, 0));
        assert_eq!(freshness(Some("no-store")), (false, 0));
        assert_eq!(freshness(Some("Max-Age=\"60\"")), (true, 60));
        assert_eq!(freshness(None), (true, 0));
    }

    #[test]
    fn rejects_junk() {
        assert!(decode(b"not a picture").is_none());
        assert!(decode(&[]).is_none());
        let mut big = png(10, 10);
        big.resize(MAX_BYTES as usize + 1, 0);
        assert!(decode(&big).is_none());
        // a header claiming a huge size
        assert!(decode(&png(5000, 2)).is_none());
    }
}
