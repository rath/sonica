use super::overlay::OverlayBatch;
use anyhow::{anyhow, Context, Result};
use fontdue::{Font, FontSettings, Metrics};
use log::warn;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashMap,
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

const FONT_DATA: &[u8] = include_bytes!("../../assets/LiberationMono-Regular.ttf");

/// A rasterized glyph: metrics plus its 8-bit coverage bitmap.
#[derive(Clone)]
struct RasterizedGlyph {
    metrics: Metrics,
    bitmap: Rc<[u8]>,
}

pub struct TextOverlay {
    fonts: Vec<Font>,
    font_size: f32,
    /// `(char -> glyph)` memo; font size is fixed per instance, so a char
    /// rasterizes identically every time. Fills on first use.
    glyph_cache: RefCell<HashMap<char, RasterizedGlyph>>,
}

impl TextOverlay {
    pub fn new(
        font_size: f32,
        font_path: Option<&Path>,
        font_bytes: Option<&[u8]>,
        font_family: Option<&str>,
    ) -> Self {
        let mut fonts = Vec::new();

        if let Some(font_path) = font_path {
            if let Some(font) = load_font(font_path) {
                fonts.push(font);
            } else {
                warn!(
                    "Failed to load font: {}. Falling back to system fonts.",
                    font_path.display()
                );
            }
        }

        if let Some(font_bytes) = font_bytes {
            if let Some(font) = load_font_from_bytes(font_bytes) {
                fonts.push(font);
            } else {
                warn!("Failed to parse font bytes from --font-url. Falling back to system fonts.");
            }
        }

        if let Some(font_family) = font_family {
            if let Some(font) = load_system_font_family(font_family) {
                fonts.push(font);
            } else {
                warn!(
                    "Installed font family '{}' was not found. Falling back to system fonts.",
                    font_family
                );
            }
        }

        if let Some(path) = find_system_font() {
            if let Some(font) = load_font(&path) {
                fonts.push(font);
            }
        }

        fonts.push(load_embedded_font());

        Self {
            fonts,
            font_size,
            glyph_cache: RefCell::new(HashMap::new()),
        }
    }

    /// Queue a run of glyphs in the order in which they should be blended.
    #[allow(clippy::too_many_arguments)]
    pub fn composite(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        text: &str,
        x: u32,
        y: u32,
        color: [u8; 4],
    ) {
        self.composite_clipped(batch, width, height, text, x, y, color, width);
    }

    #[cfg(feature = "subtitles")]
    #[allow(clippy::too_many_arguments)]
    pub fn composite_outlined(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        text: &str,
        x: u32,
        y: u32,
        color: [u8; 4],
        outline_color: [u8; 4],
        outline_width: u32,
    ) {
        let radius = outline_width.min(i32::MAX as u32) as i32;
        if radius > 0 && outline_color[3] > 0 {
            let offsets = [
                (-radius, -radius),
                (0, -radius),
                (radius, -radius),
                (-radius, 0),
                (radius, 0),
                (-radius, radius),
                (0, radius),
                (radius, radius),
            ];
            for (offset_x, offset_y) in offsets {
                self.composite_at(
                    batch,
                    width,
                    height,
                    text,
                    (x as i32).saturating_add(offset_x),
                    (y as i32).saturating_add(offset_y),
                    outline_color,
                    width,
                );
            }
        }

        self.composite(batch, width, height, text, x, y, color);
    }

    /// Limit the visible width for karaoke highlights while retaining the
    /// full mask stride, including when a single glyph is only partly visible.
    #[allow(clippy::too_many_arguments)]
    pub fn composite_clipped(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        text: &str,
        x: u32,
        y: u32,
        color: [u8; 4],
        max_x: u32,
    ) {
        self.composite_at(batch, width, height, text, x as i32, y as i32, color, max_x);
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_at(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        text: &str,
        x: i32,
        y: i32,
        color: [u8; 4],
        max_x: u32,
    ) {
        if color[3] == 0 {
            return;
        }
        let right = max_x.min(width);
        self.visit_glyphs(text, x, y, |[glyph_x, glyph_y], glyph| {
            let RasterizedGlyph { metrics, bitmap } = glyph;
            // Retain the signed bitmap origin and full mask stride. The
            // batch clips the left edge without shifting the glyph bitmap.
            let visible_width =
                (i64::from(right) - i64::from(glyph_x)).clamp(0, metrics.width as i64) as u32;
            batch.push(
                [width, height],
                [glyph_x, glyph_y],
                [visible_width, metrics.height as u32],
                color,
                Some((bitmap, metrics.width as u32)),
            );
        });
    }

    /// Position coverage masks relative to a pen origin. A glyph's bitmap
    /// bearing is independent of its advance, including negative bearings.
    fn visit_glyphs(
        &self,
        text: &str,
        x: i32,
        y: i32,
        mut visit: impl FnMut([i32; 2], RasterizedGlyph),
    ) {
        let mut cursor = 0.0f32;
        for ch in text.chars() {
            let glyph = self.rasterize_with_fallback(ch);
            let glyph_x = x
                .saturating_add(cursor.round() as i32)
                .saturating_add(glyph.metrics.xmin);
            let glyph_y = y
                .saturating_add(self.font_size as i32)
                .saturating_sub(glyph.metrics.height as i32)
                .saturating_sub(glyph.metrics.ymin);
            cursor += glyph.metrics.advance_width;
            if !glyph.bitmap.is_empty() {
                visit([glyph_x, glyph_y], glyph);
            }
        }
    }

    /// The font size used for rendering, in pixels.
    #[cfg(feature = "subtitles")]
    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    /// Measure the line height based on a capital letter glyph.
    pub fn line_height(&self) -> u32 {
        let metrics = self.rasterize_with_fallback('M').metrics;
        if metrics.height == 0 {
            self.font_size as u32
        } else {
            metrics.height as u32
        }
    }

    /// Measure the width of rendered text in pixels.
    pub fn measure_width(&self, text: &str) -> u32 {
        self.advance_x(text, 0.0).ceil() as u32
    }

    /// Advance a pen without rounding between runs. Subtitle word boundaries
    /// use the same per-character accumulation as the complete glyph run.
    pub fn advance_x(&self, text: &str, mut x: f32) -> f32 {
        for ch in text.chars() {
            x += self.rasterize_with_fallback(ch).metrics.advance_width;
        }
        x
    }

    /// Actual bitmap extents relative to the pen origin, including bearings
    /// and accents. Subtitle validation uses these to reject clipped glyphs.
    #[cfg(feature = "subtitles")]
    pub(crate) fn ink_bounds(&self, text: &str) -> Option<[i64; 4]> {
        let mut bounds: Option<[i64; 4]> = None;
        self.visit_glyphs(text, 0, 0, |[x, y], glyph| {
            let glyph_bounds = [
                i64::from(x),
                i64::from(y),
                i64::from(x) + glyph.metrics.width as i64,
                i64::from(y) + glyph.metrics.height as i64,
            ];
            if let Some(bounds) = &mut bounds {
                bounds[0] = bounds[0].min(glyph_bounds[0]);
                bounds[1] = bounds[1].min(glyph_bounds[1]);
                bounds[2] = bounds[2].max(glyph_bounds[2]);
                bounds[3] = bounds[3].max(glyph_bounds[3]);
            } else {
                bounds = Some(glyph_bounds);
            }
        });
        bounds
    }

    fn rasterize_with_fallback(&self, ch: char) -> RasterizedGlyph {
        // Outlines, highlights, measurement and subsequent frames all share
        // the same immutable coverage bytes for this font and size.
        self.glyph_cache
            .borrow_mut()
            .entry(ch)
            .or_insert_with(|| {
                let (metrics, bitmap) = self.rasterize_uncached(ch);
                RasterizedGlyph {
                    metrics,
                    bitmap: bitmap.into(),
                }
            })
            .clone()
    }

    fn rasterize_uncached(&self, ch: char) -> (Metrics, Vec<u8>) {
        let mut fallback: Option<(Metrics, Vec<u8>)> = None;

        for font in &self.fonts {
            // Check if the font actually has a glyph for this character
            // (not just a .notdef placeholder box)
            if font.lookup_glyph_index(ch) == 0 {
                continue;
            }

            let (metrics, bitmap) = font.rasterize(ch, self.font_size);
            if metrics.width > 0 && metrics.height > 0 && !bitmap.is_empty() {
                return (metrics, bitmap);
            }

            if fallback.is_none() {
                fallback = Some((metrics, bitmap));
            }
        }

        // No font has a real glyph — return whatever the last font produces
        fallback.unwrap_or_else(|| self.fonts.last().unwrap().rasterize(ch, self.font_size))
    }
}

pub fn load_font_from_url(url: &str) -> Result<Vec<u8>> {
    let google_family = detect_google_fonts_family(url);

    let (body, content_type) =
        download_url_bytes(url).with_context(|| format!("Failed to download font URL: {url}"))?;

    if is_font_like_resource(&body, content_type.as_deref(), url) {
        return Ok(body);
    }

    let css: Cow<str> = String::from_utf8_lossy(&body);
    let urls = extract_css_urls(css.as_ref());

    if let Some(ref google_family) = google_family {
        if let Some(font) = fetch_google_fonts_from_repo(google_family)? {
            return Ok(font);
        }
    }

    if is_css_like(&body, content_type.as_deref()) {
        if let Some(resolved_url) = find_ttf_font_url(&urls, url) {
            let (ttf_body, resolved_type) =
                download_url_bytes(&resolved_url).with_context(|| {
                    format!("Failed to download font from resolved URL: {resolved_url}")
                })?;
            if is_font_like_resource(&ttf_body, resolved_type.as_deref(), &resolved_url) {
                return Ok(ttf_body);
            }
            anyhow::bail!("Resolved font URL still looks like CSS/stylesheet. Please provide a direct TTF/OTF file URL.");
        }
    } else if !urls.is_empty() {
        if let Some(resolved_url) = find_ttf_font_url(&urls, url) {
            let (ttf_body, resolved_type) =
                download_url_bytes(&resolved_url).with_context(|| {
                    format!("Failed to download font from resolved URL: {resolved_url}")
                })?;
            if is_font_like_resource(&ttf_body, resolved_type.as_deref(), &resolved_url) {
                return Ok(ttf_body);
            }
            anyhow::bail!("Resolved font URL still looks like CSS/stylesheet. Please provide a direct TTF/OTF file URL.");
        }
    }

    if let Some(family) = google_family.as_ref() {
        let archive = fetch_google_fonts_archive(family)?;
        if let Some(font) = extract_font_from_zip(&archive, family)? {
            return Ok(font);
        }
    }

    let seen = urls.join(", ");
    if seen.is_empty() {
        if google_family.is_some() {
            Err(anyhow!(
                "Google Fonts URL did not expose a downloadable TTF/OTF for family {:?}. \
                Google Fonts `fonts.google.com/specimen/...` and CSS API URLs usually return CSS/woff2 only. \
                Please provide a direct font file URL (e.g. .ttf/.otf from Google Fonts repo, Noto CJK mirror, or local path). \
                For Korean, `NotoSansKR-Regular.otf` is a safe choice.",
                google_family
            ))
        } else {
            Err(anyhow!("Font URL returned CSS but no font URLs were found"))
        }
    } else {
        Err(anyhow!(
            "Font URL returned CSS only (woff2/woff or other formats). No TTF/OTF URL found. URLs: {seen}"
        ))
    }
}

/// Fonts are sampled at ≥ tens of MB, so anything sampled "bigger" is either
/// garbage or a request loop; refuse to buffer it (default: 100MB).
const MAX_FONT_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// Remote font fetches happen on the render thread; a stalled connection
/// must not wedge the render for minutes.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

fn download_url_bytes(url: &str) -> Result<(Vec<u8>, Option<String>)> {
    let client = reqwest::blocking::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .context("Failed to create HTTP client for font download")?;
    let resp = client
        .get(url)
        .send()
        .with_context(|| format!("Request failed for {url}"))?;

    if !resp.status().is_success() {
        anyhow::bail!("Request to {url} failed with status {}", resp.status());
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // Refuse up front on a server-declared size, then stream with the cap
    // still enforced on the length actually received — a length-omitting or
    // lying server cannot balloon resident memory before the download ends.
    if let Some(len) = resp.content_length() {
        if len > MAX_FONT_DOWNLOAD_BYTES {
            anyhow::bail!(
                "Font resource at {url} is {} bytes, exceeding the {}MB limit",
                len,
                MAX_FONT_DOWNLOAD_BYTES / (1024 * 1024)
            );
        }
    }

    let mut bytes: Vec<u8> = Vec::new();
    // io::Read::take bounds how much this server can push into memory; one
    // extra byte turns oversize responses into a definite rejection.
    std::io::Read::take(resp, MAX_FONT_DOWNLOAD_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Failed to read body from {url}"))?;

    if bytes.len() as u64 > MAX_FONT_DOWNLOAD_BYTES {
        anyhow::bail!(
            "Font resource at {url} exceeds the {}MB limit",
            MAX_FONT_DOWNLOAD_BYTES / (1024 * 1024)
        );
    }

    Ok((bytes, content_type))
}

fn is_css_like(body: &[u8], content_type: Option<&str>) -> bool {
    if let Some(content_type) = content_type {
        let ct = content_type.to_ascii_lowercase();
        if ct.contains("text/css") || ct.contains("css") {
            return true;
        }
    }

    let text: Cow<str> = String::from_utf8_lossy(body);
    let lower = text.to_ascii_lowercase();
    lower.contains("@font-face")
        || lower.contains("url(")
        || lower.contains("woff2")
        || lower.contains("format('woff2')")
}

fn is_font_like_resource(body: &[u8], content_type: Option<&str>, url: &str) -> bool {
    if is_font_signature(body) {
        return true;
    }

    if let Some(content_type) = content_type {
        let ct = content_type.to_ascii_lowercase();
        if ct.contains("font/")
            || ct.contains("application/font")
            || ct.contains("application/octet-stream")
        {
            return true;
        }
    }

    if let Some(ext) = extension_from_url(url) {
        return matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "woff" | "woff2");
    }

    false
}

fn is_font_signature(body: &[u8]) -> bool {
    if body.len() < 4 {
        return false;
    }

    matches!(
        &body[0..4],
        b"\x00\x01\x00\x00" | b"true" | b"OTTO" | b"ttcf" | b"wOFF" | b"wOF2"
    )
}

fn extension_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let path = parsed.path().to_ascii_lowercase();
    path.rsplit('.').next().map(|ext| ext.to_string())
}

fn find_ttf_font_url(css_urls: &[String], base_url: &str) -> Option<String> {
    for url in css_urls {
        if is_ttf_or_otf_url(url) {
            return if is_absolute_url(url) {
                Some(url.to_string())
            } else {
                Some(join_with_base(base_url, url))
            };
        }
    }
    None
}

fn detect_google_fonts_family(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    if !host.ends_with("fonts.googleapis.com") {
        if host.ends_with("fonts.google.com") && parsed.path().starts_with("/specimen/") {
            let family = parsed.path().trim_start_matches("/specimen/").trim();
            if !family.is_empty() {
                return Some(normalize_google_family(family));
            }
        }
        return None;
    }

    for (key, value) in parsed.query_pairs() {
        if key == "family" {
            return Some(normalize_google_family(&value));
        }
    }
    None
}

fn fetch_google_fonts_from_repo(family: &str) -> Result<Option<Vec<u8>>> {
    let candidates = google_font_repo_candidates(family);
    for candidate_url in candidates {
        let (body, content_type) = match download_url_bytes(&candidate_url) {
            Ok(v) => v,
            Err(err) => {
                warn!("Google Fonts raw URL failed: {candidate_url} ({err})");
                continue;
            }
        };

        if is_css_like(&body, content_type.as_deref())
            || is_zip_like(&body, content_type.as_deref())
        {
            continue;
        }

        if Font::from_bytes(body.clone(), FontSettings::default()).is_ok() {
            return Ok(Some(body));
        }
    }

    Ok(None)
}

fn google_font_repo_candidates(family: &str) -> Vec<String> {
    let folder = normalize_google_family(family)
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    let stem = google_font_family_stem(family);
    let exts = ["ttf", "otf"];
    let suffixes = ["", "-Regular", "-400", "-Bold", "-Light"];
    let wght_suffix = "%5Bwght%5D";

    let mut urls = Vec::new();
    for ext in exts {
        for suffix in suffixes {
            urls.push(format!(
                "https://raw.githubusercontent.com/google/fonts/main/ofl/{}/{}{}.{}",
                folder, stem, suffix, ext
            ));
        }

        urls.push(format!(
            "https://raw.githubusercontent.com/google/fonts/main/ofl/{}/{}{}.{}",
            folder, stem, wght_suffix, ext
        ));
    }

    urls.extend(google_font_noto_cjk_candidates(family));

    urls
}

fn google_font_noto_cjk_candidates(family: &str) -> Vec<String> {
    let normalized = normalize_google_family(family).to_lowercase();
    let stem = google_font_family_stem(family);
    let region = match normalized
        .split_whitespace()
        .last()
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("kr") => "KR",
        Some("jp") => "JP",
        Some("sc") => "SC",
        Some("tc") => "TC",
        Some("hk") => "HK",
        _ => return Vec::new(),
    };

    let weights = [
        "",
        "-Regular",
        "-Thin",
        "-Light",
        "-Medium",
        "-DemiLight",
        "-Bold",
        "-Black",
    ];
    let exts = ["otf", "ttf"];

    let mut urls = Vec::new();
    for ext in exts {
        for weight in weights {
            urls.push(format!(
                "https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/SubsetOTF/{}/{}{}.{}",
                region,
                stem,
                weight,
                ext
            ));
        }
    }

    urls
}

fn google_font_family_stem(family: &str) -> String {
    normalize_google_family(family)
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.chars().all(|ch| ch.is_ascii_uppercase()) || part.len() <= 2 {
                part.to_string()
            } else {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        let mut token = String::new();
                        token.push(first.to_ascii_uppercase());
                        token.push_str(&chars.as_str().to_ascii_lowercase());
                        token
                    }
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join("")
}

fn fetch_google_fonts_archive(family: &str) -> Result<Vec<u8>> {
    let family_query = family.replace(' ', "+");
    let google_download_url = format!("https://fonts.google.com/download?family={}", family_query);
    let (body, content_type) = download_url_bytes(&google_download_url).with_context(|| {
        format!("Failed to download Google Fonts archive: {google_download_url}")
    })?;

    if is_zip_like(&body, content_type.as_deref()) {
        return Ok(body);
    }

    let text: Cow<str> = String::from_utf8_lossy(&body);
    let urls = extract_css_urls(&text);
    for candidate in urls {
        if !is_zip_url(&candidate) {
            continue;
        }
        let url = if is_absolute_url(&candidate) {
            candidate
        } else {
            join_with_base(&google_download_url, &candidate)
        };
        let (archive, archive_ct) = download_url_bytes(&url).with_context(|| {
            format!("Failed to download zip archive from Google Fonts page: {url}")
        })?;
        if is_zip_like(&archive, archive_ct.as_deref()) {
            return Ok(archive);
        }
    }

    Err(anyhow!(
        "Google Fonts download URL did not return a zip archive for family: {family}"
    ))
}

fn normalize_google_family(family: &str) -> String {
    let cleaned = family.trim().trim_matches('"').trim_matches('\'');
    let cleaned = cleaned.replace('+', " ");
    let cleaned = cleaned.replace("%20", " ");

    cleaned
        .split([':', ';'])
        .next()
        .unwrap_or(cleaned.as_str())
        .to_string()
}

fn is_zip_like(body: &[u8], content_type: Option<&str>) -> bool {
    if let Some(content_type) = content_type {
        let ct = content_type.to_ascii_lowercase();
        if ct.contains("zip") || ct.contains("application/octet-stream") || ct.contains("binary") {
            return true;
        }
    }
    body.starts_with(b"PK\x03\x04")
}

fn is_zip_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.ends_with(".zip") || lower.contains(".zip?")
}

fn extract_font_from_zip(bytes: &[u8], family: &str) -> Result<Option<Vec<u8>>> {
    let reader = Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(reader).context("Downloaded file is not a valid zip archive")?;

    let mut fallback = None;
    let preferred_family = family.to_ascii_lowercase();

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        if file.is_dir() {
            continue;
        }

        let name = file.name().to_ascii_lowercase();
        if name.ends_with(".ttf") || name.ends_with(".otf") || name.ends_with(".ttc") {
            if name.contains(&preferred_family) && fallback.is_none() {
                let mut data = Vec::new();
                file.read_to_end(&mut data)?;
                return Ok(Some(data));
            }
            if fallback.is_none() {
                let mut data = Vec::new();
                file.read_to_end(&mut data)?;
                fallback = Some(data);
            }
        }
    }

    Ok(fallback)
}

fn extract_css_urls(css: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = css.as_bytes();

    while let Some(start) = find_subslice(rest, b"url(") {
        let after = &rest[start + 4..];
        let Some(end_rel) = find_subslice(after, b")") else {
            break;
        };
        let mut token = String::from_utf8_lossy(&after[..end_rel])
            .trim()
            .to_string();
        token = token.trim_matches(&['"', '\''][..]).to_string();
        token = token.trim_end_matches(',').to_string();
        if !token.is_empty() {
            urls.push(token);
        }
        rest = &after[end_rel + 1..];
    }

    urls
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_ttf_or_otf_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let base = lower
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('.')
        .next()
        .unwrap_or("");
    matches!(base, "ttf" | "otf" | "ttc")
}

fn is_absolute_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("//")
}

fn join_with_base(base_url: &str, relative_url: &str) -> String {
    if relative_url.is_empty()
        || relative_url.starts_with("http://")
        || relative_url.starts_with("https://")
    {
        return relative_url.to_string();
    }
    if relative_url.starts_with("//") {
        return format!("https:{relative_url}");
    }
    if let Ok(base) = reqwest::Url::parse(base_url) {
        if let Ok(joined) = base.join(relative_url) {
            return joined.to_string();
        }
    }
    if relative_url.starts_with('/') {
        if let Some((scheme, host)) = split_host(base_url) {
            return format!("{scheme}://{host}{relative_url}");
        }
    }
    if let Some(idx) = base_url.rfind('/') {
        let base = &base_url[..idx + 1];
        return format!("{base}{relative_url}");
    }
    relative_url.to_string()
}

fn split_host(url: &str) -> Option<(String, String)> {
    let mut parts = url.splitn(2, "://");
    let scheme = parts.next()?.to_string();
    let remainder = parts.next()?;
    let host = remainder.split('/').next().unwrap_or("").to_string();
    Some((scheme, host))
}

fn load_font(path: &Path) -> Option<Font> {
    match fs::read(path) {
        Ok(bytes) => load_font_from_bytes(&bytes),
        Err(err) => {
            warn!("Failed to read font {}: {}", path.display(), err);
            None
        }
    }
}

fn load_font_from_bytes(bytes: &[u8]) -> Option<Font> {
    load_font_from_bytes_at_index(bytes, 0)
}

fn load_font_from_bytes_at_index(bytes: &[u8], collection_index: u32) -> Option<Font> {
    let settings = FontSettings {
        collection_index,
        ..FontSettings::default()
    };
    match Font::from_bytes(bytes, settings) {
        Ok(font) => Some(font),
        Err(err) => {
            warn!("Failed to parse font file: {}", err);
            None
        }
    }
}

fn load_system_font_family(family: &str) -> Option<Font> {
    use fontdb::{Database, Family, Query, Stretch, Style, Weight};
    use std::sync::OnceLock;

    static DATABASE: OnceLock<Database> = OnceLock::new();
    let database = DATABASE.get_or_init(|| {
        let mut database = Database::new();
        database.load_system_fonts();

        #[cfg(target_os = "macos")]
        {
            database.load_fonts_dir("/System/Library/AssetsV2/com_apple_MobileAsset_Font7");
            database.load_fonts_dir("/System/Library/AssetsV2/com_apple_MobileAsset_Font8");
        }

        database
    });

    let id = database.query(&Query {
        families: &[Family::Name(family)],
        weight: Weight::NORMAL,
        stretch: Stretch::Normal,
        style: Style::Normal,
    })?;

    log::info!("Using installed font family '{}'", family);

    database.with_face_data(id, |bytes, face_index| {
        load_font_from_bytes_at_index(bytes, face_index)
    })?
}

fn load_embedded_font() -> Font {
    Font::from_bytes(FONT_DATA, FontSettings::default())
        .expect("Failed to load embedded LiberationMono font")
}

fn find_system_font() -> Option<PathBuf> {
    const CANDIDATE_FONTS: &[&str] = &[
        // macOS
        "/System/Library/Fonts/Supplemental/NotoSansCJK-Regular.ttc",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/System/Library/Fonts/Supplemental/AppleGothic.ttf",
        "/Library/Fonts/NotoSansKR-Regular.otf",
        // Linux
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansKR-Regular.otf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        // Windows
        "C:\\Windows\\Fonts\\malgun.ttf",
    ];

    CANDIDATE_FONTS
        .iter()
        .map(Path::new)
        .find(|p| p.exists())
        .map(Path::to_path_buf)
}

#[cfg(test)]
pub(crate) fn render_test_batch(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    batch: &mut OverlayBatch,
    width: u32,
    height: u32,
) -> Result<Vec<u8>> {
    use super::overlay::OverlayRenderer;
    use wgpu::util::DeviceExt;

    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("text_test"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        },
        Default::default(),
        &[0, 0, 0, 255].repeat((width * height) as usize),
    );
    let view = texture.create_view(&Default::default());
    let mut overlays = OverlayRenderer::new(device, wgpu::TextureFormat::Rgba8Unorm)?;
    let mut encoder = device.create_command_encoder(&Default::default());
    overlays.draw(device, queue, &mut encoder, &view, batch)?;
    let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("text_test_readback"),
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &output,
            layout: wgpu::TexelCopyBufferLayout {
                bytes_per_row: Some(stride),
                ..Default::default()
            },
        },
        texture.size(),
    );
    let submission = queue.submit([encoder.finish()]);
    let (sender, receiver) = std::sync::mpsc::channel();
    let slice = output.slice(..);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(10)),
    })?;
    receiver.try_recv()??;
    let mapped = slice.get_mapped_range()?;
    let pixels = mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..(width * 4) as usize].iter().copied())
        .collect();
    drop(mapped);
    output.unmap();
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn embedded_overlay() -> TextOverlay {
        TextOverlay {
            fonts: vec![load_embedded_font()],
            font_size: 48.0,
            glyph_cache: RefCell::new(HashMap::new()),
        }
    }

    #[test]
    fn glyph_positions_include_bearings_and_preserve_signed_origins() {
        let overlay = embedded_overlay();
        let mut positioned = Vec::new();
        overlay.visit_glyphs(".i", -12, -4, |origin, glyph| {
            positioned.push((origin, glyph.metrics));
        });
        let dot = overlay.fonts[0].metrics('.', 48.0);
        let i = overlay.fonts[0].metrics('i', 48.0);
        assert!(dot.xmin > 0);
        assert_eq!(positioned[0].0[0], -12 + dot.xmin);
        assert_eq!(
            positioned[1].0[0],
            -12 + dot.advance_width.round() as i32 + i.xmin
        );
        assert_eq!(positioned[0].0[1], -4 + 48 - dot.height as i32 - dot.ymin);
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn gpu_places_and_clips_glyph_coverage_at_its_bearing() -> Result<()> {
        let gpu = crate::render::gpu::GpuContext::new(None)?;
        let overlay = embedded_overlay();
        let (metrics, bitmap) = overlay.fonts[0].rasterize('.', 48.0);
        let mut batch = OverlayBatch::default();
        overlay.composite(&mut batch, 64, 64, ".", 0, 0, [255; 4]);
        let pixels = render_test_batch(&gpu.device, &gpu.queue, &mut batch, 64, 64)?;
        for y in 0..64 {
            for x in 0..64 {
                let local_x = x as i32 - metrics.xmin;
                let local_y = y as i32 - (48 - metrics.height as i32 - metrics.ymin);
                let expected = if local_x >= 0
                    && local_y >= 0
                    && local_x < metrics.width as i32
                    && local_y < metrics.height as i32
                {
                    bitmap[local_y as usize * metrics.width + local_x as usize]
                } else {
                    0
                };
                assert!(pixels[(y * 64 + x) * 4].abs_diff(expected) <= 1);
            }
        }

        // A three-pixel bitmap with a negative bearing straddles x=0. Its
        // retained origin must select the second coverage byte at the edge.
        overlay.glyph_cache.borrow_mut().insert(
            'X',
            RasterizedGlyph {
                metrics: Metrics {
                    xmin: -1,
                    ymin: 47,
                    width: 3,
                    height: 1,
                    advance_width: 3.0,
                    ..Default::default()
                },
                bitmap: Rc::from([32, 128, 224]),
            },
        );
        overlay.composite_clipped(&mut batch, 64, 64, "X", 0, 0, [255; 4], 1);
        let pixels = render_test_batch(&gpu.device, &gpu.queue, &mut batch, 64, 64)?;
        assert!(pixels[0].abs_diff(128) <= 1);
        assert_eq!(pixels[4], 0);
        Ok(())
    }
}
