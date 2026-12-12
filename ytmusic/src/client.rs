//! YouTube Music API client.
//!
//! All API interactions go through this module.

use crate::cipher;
use crate::mapper;
use crate::parser;
use bex_core::resolver::component::content_resolver::utils;
use bex_core::resolver::data_source::{
    AlbumDetails, ArtistDetails, PagedAlbums, PagedMediaItems, PagedTracks, PlaylistDetails,
    SearchFilter, StreamSource,
};
use bex_core::resolver::discovery::Section;
use bex_core::resolver::types::{ArtistSummary, Artwork, ImageLayout, MediaItem, Track};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const YTM_BASE_API: &str = "https://music.youtube.com/youtubei/v1/";
const API_KEY: &str = "AIzaSyC9XL3ZjWddXya6X74dJoCTL-WEYFDNX30";
const CLIENT_NAME: &str = "WEB_REMIX";
const CLIENT_VERSION: &str = "1.20260222.01.00";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/129.0.0.0 Safari/537.36";

// VISIONOS client — primary for ALL content.
// Returns direct audio/muxed URLs with c=VISIONOS; CDN supports HEAD and unbounded GET (mpv/ffmpeg compatible).
// Numeric client ID = 101.
const VISIONOS_CLIENT_NAME: &str = "VISIONOS";
const VISIONOS_CLIENT_ID: &str = "101";
const VISIONOS_CLIENT_VERSION: &str = "0.1";
const VISIONOS_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const VISIONOS_API_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

// ANDROID client — fallback when VISIONOS is unavailable.
// Returns direct stream URLs with c=ANDROID; CDN supports HEAD and Range requests with User-Agent.
// mpv/ffmpeg compatible. Numeric client ID = 3.
const ANDROID_CLIENT_NAME: &str = "ANDROID";
const ANDROID_CLIENT_ID: &str = "3";
const ANDROID_CLIENT_VERSION: &str = "21.26.364";
const ANDROID_SDK_VERSION: u32 = 30;
const ANDROID_USER_AGENT: &str =
    "com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip";
const ANDROID_API_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

// ANDROID_VR client — primary fallback when ANDROID returns SABR-only or no audio streams.
// Returns direct audio/muxed URLs with c=ANDROID_VR; CDN supports bounded Range requests (≤1MB).
// Numeric client ID = 28.
const ANDROID_VR_CLIENT_NAME: &str = "ANDROID_VR";
const ANDROID_VR_CLIENT_ID: &str = "28";
const ANDROID_VR_CLIENT_VERSION: &str = "1.65.10";
const ANDROID_VR_SDK_VERSION: u32 = 32;
const ANDROID_VR_USER_AGENT: &str =
    "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";
const ANDROID_VR_API_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

// IOS client — secondary fallback before TVHTML5.
// Numeric client ID = 5.
const IOS_CLIENT_NAME: &str = "IOS";
const IOS_CLIENT_ID: &str = "5";
const IOS_CLIENT_VERSION: &str = "20.10.4";
const IOS_USER_AGENT: &str =
    "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3 like Mac OS X)";
const IOS_API_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

// TVHTML5 client — last-resort fallback, returns signatureCipher streams.
const TV_CLIENT_NAME: &str = "TVHTML5";
const TV_CLIENT_ID: &str = "7";
const TV_CLIENT_VERSION: &str = "7.20260114.12.00";
const TV_API_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

const CACHE_ENABLED_KEY: &str = "ytmusic:cache:enabled";
const VISITOR_DATA_STORAGE_KEY: &str = "ytmusic:visitor_data";
const HOME_CACHE_TTL_SECONDS: u64 = 300;

// ---------------------------------------------------------------------------
// Visitor data — required by YouTube to serve streams for YTM-exclusive content.
// We fetch the watch page once per get_streams() call and extract visitorData.
// ---------------------------------------------------------------------------

use std::sync::Mutex;
static VISITOR_DATA_CACHE: Mutex<Option<String>> = Mutex::new(None);

fn is_cache_enabled() -> bool {
    match utils::storage_get(CACHE_ENABLED_KEY) {
        Some(v) => {
            let normalized = v.trim().to_ascii_lowercase();
            !(normalized == "0"
                || normalized == "false"
                || normalized == "off"
                || normalized == "no")
        }
        None => true,
    }
}

fn cache_visitor_data(visitor_data: &str) {
    if visitor_data.is_empty() {
        return;
    }

    if let Ok(mut guard) = VISITOR_DATA_CACHE.lock() {
        *guard = Some(visitor_data.to_string());
    }

    if is_cache_enabled() {
        let _ = utils::storage_set(VISITOR_DATA_STORAGE_KEY, visitor_data);
    }
}

fn get_cached_visitor_data() -> Option<String> {
    if let Ok(guard) = VISITOR_DATA_CACHE.lock() {
        if let Some(ref cached) = *guard {
            return Some(cached.clone());
        }
    }

    if is_cache_enabled() {
        if let Some(stored) = utils::storage_get(VISITOR_DATA_STORAGE_KEY) {
            if !stored.is_empty() {
                if let Ok(mut guard) = VISITOR_DATA_CACHE.lock() {
                    *guard = Some(stored.clone());
                }
                return Some(stored);
            }
        }
    }

    None
}

fn extract_visitor_data_from_json(data: &Value) -> Option<String> {
    data.get("responseContext")
        .and_then(|r| r.get("visitorData"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string())
}

fn ensure_visitor_data_seeded() {
    if get_cached_visitor_data().is_some() {
        return;
    }

    // Try youtubei/v1/visitor_id first (fast, reliable for ANDROID_VR / ANDROID).
    let vr_body = json!({
        "context": {
            "client": {
                "clientName": ANDROID_VR_CLIENT_NAME,
                "clientVersion": ANDROID_VR_CLIENT_VERSION,
                "hl": "en",
                "gl": "US"
            }
        }
    });
    if let Ok(data) = yt_post_to_url(
        "https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false",
        vr_body,
        &[],
    ) {
        if let Some(vd) = extract_visitor_data_from_json(&data) {
            cache_visitor_data(&vd);
            return;
        }
    }

    // Fallback to sw.js_data (lightweight & robust, from youtube-explode)
    let options = utils::RequestOptions {
        method: utils::HttpMethod::Get,
        headers: Some(vec![
            ("Accept".into(), "application/json".into()),
            (
                "User-Agent".into(),
                "com.google.android.youtube/20.10.38 (Linux; U; ANDROID 11)".into(),
            ),
        ]),
        body: None,
        timeout_seconds: Some(15),
    };

    if let Ok(resp) = utils::http_request("https://www.youtube.com/sw.js_data", &options) {
        let mut text = String::from_utf8_lossy(&resp.body).into_owned();
        if text.starts_with(")]}'") {
            text = text[4..].trim().to_string();
        }
        if let Ok(data) = serde_json::from_str::<serde_json::Value>(&text) {
            let visitor_data = data
                .get(0)
                .and_then(|v| v.get(2))
                .and_then(|v| v.get(0))
                .and_then(|v| v.get(0))
                .and_then(|v| v.get(13))
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty());

            if let Some(vd) = visitor_data {
                cache_visitor_data(vd);
                return;
            }
        }
    }

    // Fallback to legacy music.youtube.com fetch with lossy UTF-8 extraction
    let fallback_options = utils::RequestOptions {
        method: utils::HttpMethod::Get,
        headers: Some(vec![
            ("User-Agent".into(), USER_AGENT.into()),
            ("Accept-Language".into(), "en-US,en;q=0.5".into()),
        ]),
        body: None,
        timeout_seconds: Some(15),
    };

    if let Ok(resp) = utils::http_request("https://music.youtube.com/", &fallback_options) {
        let html = String::from_utf8_lossy(&resp.body);
        if let Some(vd) = extract_visitor_data_from_html(&html) {
            cache_visitor_data(&vd);
        }
    }
}

fn home_cache_keys() -> (String, String) {
    let scope = get_cached_visitor_data()
        .filter(|v| !v.is_empty())
        .map(|v| {
            v.chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
                .take(64)
                .collect::<String>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "anon".to_string());

    (
        format!("ytmusic:home:json:v1:{scope}"),
        format!("ytmusic:home:ts:v1:{scope}"),
    )
}

fn read_cached_home_json() -> Option<Value> {
    if !is_cache_enabled() {
        return None;
    }

    let (home_cache_json_key, home_cache_ts_key) = home_cache_keys();

    let now = utils::current_unix_timestamp();
    let ts = utils::storage_get(&home_cache_ts_key)?
        .parse::<u64>()
        .ok()?;
    if now.saturating_sub(ts) > HOME_CACHE_TTL_SECONDS {
        return None;
    }

    let raw = utils::storage_get(&home_cache_json_key)?;
    serde_json::from_str(&raw).ok()
}

fn write_cached_home_json(data: &Value) {
    if !is_cache_enabled() {
        return;
    }

    let (home_cache_json_key, home_cache_ts_key) = home_cache_keys();

    if let Ok(raw) = serde_json::to_string(data) {
        let _ = utils::storage_set(&home_cache_json_key, &raw);
        let ts = utils::current_unix_timestamp().to_string();
        let _ = utils::storage_set(&home_cache_ts_key, &ts);
    }
}

/// Fetch visitorData from the YouTube watch page for a given video.
/// YouTube requires this token to authorize InnerTube player API requests.
/// Without it, ANDROID_VR/IOS clients return LOGIN_REQUIRED for YTM-exclusive tracks.
fn fetch_visitor_data(video_id: &str) -> Option<String> {
    if let Some(cached) = get_cached_visitor_data() {
        return Some(cached);
    }

    // Fast path: seed from sw.js_data or homepage first.
    ensure_visitor_data_seeded();
    if let Some(cached) = get_cached_visitor_data() {
        return Some(cached);
    }

    let url = format!("https://www.youtube.com/watch?v={video_id}");
    let options = utils::RequestOptions {
        method: utils::HttpMethod::Get,
        headers: Some(vec![
            ("User-Agent".into(), USER_AGENT.into()),
            ("Accept-Language".into(), "en-US,en;q=0.5".into()),
        ]),
        body: None,
        timeout_seconds: Some(15),
    };
    let resp = utils::http_request(&url, &options).ok()?;
    let text = String::from_utf8_lossy(&resp.body);

    // Extract VISITOR_DATA or visitorData from the page
    let vd = extract_visitor_data_from_html(&text);
    if let Some(ref v) = vd {
        cache_visitor_data(v);
    }
    vd
}

fn extract_visitor_data_from_html(html: &str) -> Option<String> {
    // Try "VISITOR_DATA":"..." pattern (ytcfg)
    if let Some(start) = html.find("\"VISITOR_DATA\":\"") {
        let after = &html[start + 16..]; // skip `"VISITOR_DATA":"`
        if let Some(end) = after.find('"') {
            let vd = &after[..end];
            if !vd.is_empty() {
                return Some(vd.to_string());
            }
        }
    }
    // Try "visitorData":"..." pattern (responseContext)
    if let Some(start) = html.find("\"visitorData\":\"") {
        let after = &html[start + 15..]; // skip `"visitorData":"`
        if let Some(end) = after.find('"') {
            let vd = &after[..end];
            if !vd.is_empty() {
                return Some(vd.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

fn build_context() -> Value {
    let mut context = json!({
        "client": {
            "clientName": CLIENT_NAME,
            "clientVersion": CLIENT_VERSION,
            "hl": "en",
            "gl": "US"
        },
        "user": {}
    });

    if let Some(visitor_data) = get_cached_visitor_data() {
        context["client"]["visitorData"] = json!(visitor_data);
    }

    context
}

/// POST to an arbitrary full URL with specified headers.
/// Used for IOS / TV clients that hit www.youtube.com.
fn yt_post_to_url(
    full_url: &str,
    body: Value,
    extra_headers: &[(&str, &str)],
) -> Result<Value, anyhow::Error> {
    let body_str = serde_json::to_string(&body)?;
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Origin".to_string(), "https://www.youtube.com".to_string()),
        ("Sec-Fetch-Mode".to_string(), "navigate".to_string()),
    ];
    for (k, v) in extra_headers {
        headers.push((k.to_string(), v.to_string()));
    }
    let options = utils::RequestOptions {
        method: utils::HttpMethod::Post,
        headers: Some(headers),
        body: Some(body_str.into_bytes()),
        timeout_seconds: Some(30),
    };
    let resp = utils::http_request(full_url, &options)
        .map_err(|e| anyhow::anyhow!("HTTP request failed: {e}"))?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(anyhow::anyhow!(
            "API returned status {} for {}",
            resp.status,
            full_url
        ));
    }
    let text = String::from_utf8(resp.body)?;
    let data: Value = serde_json::from_str(&text)?;
    if let Some(vd) = extract_visitor_data_from_json(&data) {
        cache_visitor_data(&vd);
    }
    Ok(data)
}

fn ytm_post(endpoint: &str, body: Value) -> Result<Value, anyhow::Error> {
    let url = format!("{YTM_BASE_API}{endpoint}?alt=json&key={API_KEY}");
    let body_str = serde_json::to_string(&body)?;

    let options = utils::RequestOptions {
        method: utils::HttpMethod::Post,
        headers: Some(vec![
            ("Content-Type".into(), "application/json".into()),
            ("User-Agent".into(), USER_AGENT.into()),
            ("Origin".into(), "https://music.youtube.com".into()),
            ("Referer".into(), "https://music.youtube.com/".into()),
        ]),
        body: Some(body_str.into_bytes()),
        timeout_seconds: Some(30),
    };
    let resp = utils::http_request(&url, &options)
        .map_err(|e| anyhow::anyhow!("HTTP request failed: {e}"))?;

    if resp.status < 200 || resp.status >= 300 {
        return Err(anyhow::anyhow!(
            "YTM API returned status {} for {endpoint}",
            resp.status
        ));
    }

    let text = String::from_utf8(resp.body)?;
    let data: Value = serde_json::from_str(&text)?;
    if let Some(vd) = extract_visitor_data_from_json(&data) {
        cache_visitor_data(&vd);
    }
    Ok(data)
}

pub fn ytm_post_continuation(
    endpoint: &str,
    continuation: &str,
    mut body: Value,
) -> Result<Value, anyhow::Error> {
    // Inject the continuation token directly into the JSON body
    if let Value::Object(ref mut map) = body {
        map.insert(
            "continuation".to_string(),
            Value::String(continuation.to_string()),
        );
    }

    // Also include it in the URL query string because endpoints like `browse`
    // strictly depend on `ctoken` or `continuation` in the URL in YTM.
    let url = format!("{YTM_BASE_API}{endpoint}?alt=json&key={API_KEY}&ctoken={continuation}&continuation={continuation}");
    let body_str = serde_json::to_string(&body)?;

    let options = utils::RequestOptions {
        method: utils::HttpMethod::Post,
        headers: Some(vec![
            ("Content-Type".into(), "application/json".into()),
            ("User-Agent".into(), USER_AGENT.into()),
            ("Origin".into(), "https://music.youtube.com".into()),
            ("Referer".into(), "https://music.youtube.com/".into()),
        ]),
        body: Some(body_str.into_bytes()),
        timeout_seconds: Some(15),
    };

    let resp = utils::http_request(&url, &options)
        .map_err(|e| anyhow::anyhow!("Request to {} failed: {}", url, e))?;

    if resp.status < 200 || resp.status >= 300 {
        return Err(anyhow::anyhow!("API returned {} for {}", resp.status, url));
    }

    let parsed: Value = serde_json::from_slice(&resp.body)
        .map_err(|e| anyhow::anyhow!("Failed to parse JSON for {}: {}", url, e))?;

    if let Some(vd) = extract_visitor_data_from_json(&parsed) {
        cache_visitor_data(&vd);
    }

    Ok(parsed)
}

// ---------------------------------------------------------------------------
// Radio
// ---------------------------------------------------------------------------

pub fn get_radio_tracks(
    reference_id: &str,
    page_token: Option<&str>,
) -> Result<PagedTracks, anyhow::Error> {
    if let Some(token) = page_token {
        let body = json!({
            "context": build_context()
        });
        let data = ytm_post_continuation("next", token, body)?;
        let (tracks, continuation) = parser::parse_watch_playlist_continuation(&data);
        return Ok(mapper::to_paged_tracks(&tracks, continuation));
    }

    let playlist_id = if reference_id.starts_with("RDAMVM") || reference_id.starts_with("RD") {
        reference_id.to_string()
    } else {
        format!("RDAMVM{}", reference_id)
    };

    let body = json!({
        "context": build_context(),
        "videoId": reference_id,
        "playlistId": playlist_id,
        "enablePersistentPlaylistPanel": true,
        "isAudioOnly": true,
        "tunerSettingValue": "AUTOMIX_SETTING_NORMAL"
    });

    let data = ytm_post("next", body)?;
    let (tracks, continuation) = parser::parse_watch_playlist(&data);
    Ok(mapper::to_paged_tracks(&tracks, continuation))
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

fn filter_to_params(filter: SearchFilter) -> Option<&'static str> {
    match filter {
        SearchFilter::All => None,
        SearchFilter::Track => Some("EgWKAQIIAWoMEA4QChADEAQQCRAF"),
        SearchFilter::Album => Some("EgWKAQIYAWoMEA4QChADEAQQCRAF"),
        SearchFilter::Artist => Some("EgWKAQIgAWoMEA4QChADEAQQCRAF"),
        SearchFilter::Playlist => Some("Eg-KAQwIABAAGAAgACgBMABqChAEEAMQCRAFEAo%3D"),
    }
}

pub fn search(
    query: &str,
    filter: SearchFilter,
    page_token: Option<&str>,
) -> Result<PagedMediaItems, anyhow::Error> {
    if let Some(token) = page_token {
        // Continuation search
        let body = json!({ "context": build_context() });
        let data = ytm_post_continuation("search", token, body)?;
        let (items, next_token) = parser::parse_search_results(&data);
        return Ok(mapper::to_paged_media_items(&items, next_token));
    }

    let mut body = json!({
        "context": build_context(),
        "query": query,
    });

    if let Some(params) = filter_to_params(filter) {
        body["params"] = json!(params);
    }

    let data = ytm_post("search", body)?;
    let (items, next_token) = parser::parse_search_results(&data);
    Ok(mapper::to_paged_media_items(&items, next_token))
}

// ---------------------------------------------------------------------------
// Home sections
// ---------------------------------------------------------------------------

pub fn fetch_home_data() -> Result<Vec<Section>, anyhow::Error> {
    ensure_visitor_data_seeded();

    let initial_data = if let Some(cached) = read_cached_home_json() {
        cached
    } else {
        let body = json!({
            "context": build_context(),
            "browseId": "FEmusic_home",
        });
        let data = ytm_post("browse", body)?;
        write_cached_home_json(&data);
        data
    };

    let first_page = parser::parse_home_sections_page(&initial_data, 0);
    let mut sections = first_page.sections;
    let mut next_token = first_page.next_page_token;

    // Follow section-list continuation to fetch remaining home shelves.
    // Keep a sane cap to avoid excessive requests.
    let mut continuation_pages = 0u8;
    while let Some(token) = next_token {
        continuation_pages += 1;
        if continuation_pages > 6 {
            break;
        }

        let body = json!({ "context": build_context() });
        let page_data = ytm_post_continuation("browse", &token, body)?;
        let page = parser::parse_home_sections_continuation_page(&page_data, sections.len());

        sections.extend(page.sections);
        next_token = page.next_page_token;
    }

    Ok(mapper::to_sections(&sections))
}

pub fn load_more_items(
    _section_id: &str,
    page_token: &str,
) -> Result<Vec<MediaItem>, anyhow::Error> {
    let body = json!({ "context": build_context() });
    let data = ytm_post_continuation("browse", page_token, body)?;
    let (items, _) = parser::parse_home_more_items(&data);
    Ok(mapper::to_media_items(&items))
}

pub fn get_track_details(video_id: &str) -> Result<Track, anyhow::Error> {
    let body = json!({
        "context": build_context(),
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    let data = ytm_post("player", body)?;
    let details = data
        .get("videoDetails")
        .ok_or_else(|| anyhow::anyhow!("Missing videoDetails for {video_id}"))?;

    let title = details
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Missing title for {video_id}"))?
        .to_string();

    let artist_name = details
        .get("author")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown Artist")
        .to_string();
    let channel_id = details
        .get("channelId")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let duration_ms = details
        .get("lengthSeconds")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|secs| secs.saturating_mul(1000));

    let thumbnail = player_thumbnail_to_artwork(details, video_id);

    Ok(Track {
        id: video_id.to_string(),
        title,
        artists: vec![ArtistSummary {
            id: channel_id.clone(),
            name: artist_name,
            thumbnail: None,
            subtitle: None,
            url: if channel_id.is_empty() {
                None
            } else {
                Some(format!("https://music.youtube.com/channel/{channel_id}"))
            },
        }],
        album: None,
        duration_ms,
        thumbnail,
        url: Some(format!("https://music.youtube.com/watch?v={video_id}")),
        is_explicit: false,
        lyrics: None,
    })
}

fn player_thumbnail_to_artwork(details: &Value, video_id: &str) -> Artwork {
    let thumbs = details
        .get("thumbnail")
        .and_then(|t| t.get("thumbnails"))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();

    if thumbs.is_empty() {
        let fallback = crate::parser::youtube_thumbnail_fallback(video_id);
        let low = fallback.first().map(|(u, _)| u.clone());
        let high = fallback.last().map(|(u, _)| u.clone());
        let url = high.clone().or_else(|| low.clone()).unwrap_or_default();
        return Artwork {
            url,
            url_low: low,
            url_high: high,
            layout: ImageLayout::Landscape,
        };
    }

    let mut sized: Vec<(String, u64)> = thumbs
        .iter()
        .filter_map(|t| {
            let url = t.get("url").and_then(|u| u.as_str())?.to_string();
            let w = t.get("width").and_then(|w| w.as_u64()).unwrap_or(0);
            Some((url, w))
        })
        .collect();
    sized.sort_by_key(|(_, w)| *w);

    let low = sized.first().map(|(u, _)| u.clone());
    let high = sized.last().map(|(u, _)| u.clone());
    let url = high.clone().or_else(|| low.clone()).unwrap_or_default();
    Artwork {
        url,
        url_low: low,
        url_high: high,
        layout: ImageLayout::Landscape,
    }
}

// ---------------------------------------------------------------------------
// Album
// ---------------------------------------------------------------------------

pub fn get_album_details(browse_id: &str) -> Result<AlbumDetails, anyhow::Error> {
    let body = json!({
        "context": build_context(),
        "browseId": browse_id,
    });

    let data = ytm_post("browse", body)?;
    let album = parser::parse_album_page(&data)
        .ok_or_else(|| anyhow::anyhow!("Failed to parse album page for {browse_id}"))?;
    Ok(mapper::to_album_details(&album, browse_id))
}

pub fn more_album_tracks(_id: &str, page_token: &str) -> Result<PagedTracks, anyhow::Error> {
    let body = json!({ "context": build_context() });
    let data = ytm_post_continuation("browse", page_token, body)?;
    let (tracks, continuation) = parser::parse_continuation_tracks(&data);
    Ok(mapper::to_paged_tracks(&tracks, continuation))
}

// ---------------------------------------------------------------------------
// Artist
// ---------------------------------------------------------------------------

pub fn get_artist_details(channel_id: &str) -> Result<ArtistDetails, anyhow::Error> {
    let body = json!({
        "context": build_context(),
        "browseId": channel_id,
    });

    let data = ytm_post("browse", body)?;
    let artist = parser::parse_artist_page(&data)
        .ok_or_else(|| anyhow::anyhow!("Failed to parse artist page for {channel_id}"))?;
    Ok(mapper::to_artist_details(&artist))
}

pub fn more_artist_albums(_id: &str, page_token: &str) -> Result<PagedAlbums, anyhow::Error> {
    let body = json!({ "context": build_context() });

    // Page token is either the albums_browse_id or a continuation string.
    let data = if page_token.len() > 60 || page_token.starts_with("C") {
        ytm_post_continuation("browse", page_token, body)?
    } else {
        let mut b = body;
        b["browseId"] = json!(page_token);
        ytm_post("browse", b)?
    };

    let (items, next_page_token) = parser::parse_artist_albums_page(&data);
    Ok(mapper::to_paged_albums(&items, next_page_token))
}

// ---------------------------------------------------------------------------
// Playlist
// ---------------------------------------------------------------------------

pub fn get_playlist_details(browse_id: &str) -> Result<PlaylistDetails, anyhow::Error> {
    // YTM expects playlist browseId with "VL" prefix
    let actual_id = if browse_id.starts_with("VL") {
        browse_id.to_string()
    } else {
        format!("VL{browse_id}")
    };

    let body = json!({
        "context": build_context(),
        "browseId": actual_id,
    });

    let data = ytm_post("browse", body)?;
    let playlist = parser::parse_playlist_page(&data)
        .ok_or_else(|| anyhow::anyhow!("Failed to parse playlist page for {browse_id}"))?;
    Ok(mapper::to_playlist_details(&playlist, &actual_id))
}

pub fn more_playlist_tracks(_id: &str, page_token: &str) -> Result<PagedTracks, anyhow::Error> {
    let body = json!({ "context": build_context() });
    let data = ytm_post_continuation("browse", page_token, body)?;
    let (tracks, continuation) = parser::parse_continuation_tracks(&data);
    Ok(mapper::to_paged_tracks(&tracks, continuation))
}

// ---------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------

/// Fetch playable audio stream URLs for a video.
///
/// Strategy order (best CDN compatibility first):
///   1. ANDROID client → direct URLs, CDN supports HEAD and Range requests with User-Agent.
///      Best for standard YouTube content and mpv/ffmpeg external players.
///   2. IOS client → direct URLs, CDN requires bounded Range requests (≤1MB chunks).
pub fn clear_cached_visitor_data() {
    if let Ok(mut guard) = VISITOR_DATA_CACHE.lock() {
        *guard = None;
    }
    if is_cache_enabled() {
        let _ = utils::storage_set(VISITOR_DATA_STORAGE_KEY, "");
    }
}

pub fn get_streams(video_id: &str) -> Result<Vec<StreamSource>, anyhow::Error> {
    // Fetch visitor data from the YouTube watch page / visitor_id endpoint.
    let visitor_data = fetch_visitor_data(video_id);

    // --- Strategy 1: VISIONOS client (direct audio URLs, unbounded GET / mpv compatible) ---
    match get_streams_visionos(video_id, visitor_data.as_deref()) {
        Ok(streams) if !streams.is_empty() => {
            return Ok(streams);
        }
        _ => {
            clear_cached_visitor_data();
            let fresh_visitor_data = fetch_visitor_data(video_id);
            if let Ok(streams) = get_streams_visionos(video_id, fresh_visitor_data.as_deref()) {
                if !streams.is_empty() {
                    return Ok(streams);
                }
            }
        }
    }

    // --- Strategy 2: ANDROID client (prefer only if it returns audio streams) ---
    let mut android_muxed_fallback: Vec<StreamSource> = Vec::new();
    match get_streams_android(video_id, visitor_data.as_deref()) {
        Ok(streams) if streams.iter().any(|s| s.format != "mp4" && s.format != "webm") => {
            return Ok(streams);
        }
        Ok(streams) if !streams.is_empty() => {
            android_muxed_fallback = streams;
        }
        _ => {
            clear_cached_visitor_data();
            let fresh_visitor_data = fetch_visitor_data(video_id);
            if let Ok(streams) = get_streams_android(video_id, fresh_visitor_data.as_deref()) {
                if streams.iter().any(|s| s.format != "mp4" && s.format != "webm") {
                    return Ok(streams);
                }
                if !streams.is_empty() {
                    android_muxed_fallback = streams;
                }
            }
        }
    }

    // --- Strategy 2: ANDROID_VR client (returns direct audio-only streams; ≤1MB Range) ---
    let vd_for_vr = get_cached_visitor_data().or_else(|| fetch_visitor_data(video_id));
    match get_streams_android_vr(video_id, vd_for_vr.as_deref()) {
        Ok(streams) if !streams.is_empty() => {
            return Ok(streams);
        }
        _ => {
            clear_cached_visitor_data();
            let fresh_vd = fetch_visitor_data(video_id);
            if let Ok(streams) = get_streams_android_vr(video_id, fresh_vd.as_deref()) {
                if !streams.is_empty() {
                    return Ok(streams);
                }
            }
        }
    }

    if !android_muxed_fallback.is_empty() {
        return Ok(android_muxed_fallback);
    }

    // --- Strategy 3: IOS client (fallback) ---
    let vd_for_ios = get_cached_visitor_data().or(visitor_data);
    if let Ok(streams) = get_streams_ios(video_id, vd_for_ios.as_deref()) {
        if !streams.is_empty() {
            return Ok(streams);
        }
    }

    // --- Strategy 4: TVHTML5 client (signatureCipher, last resort) ---
    get_streams_tv(video_id)
}

/// VISIONOS client player API call — returns direct stream URLs with c=VISIONOS.
fn get_streams_visionos(
    video_id: &str,
    visitor_data: Option<&str>,
) -> Result<Vec<StreamSource>, anyhow::Error> {
    let mut body = json!({
        "context": {
            "client": {
                "clientName": VISIONOS_CLIENT_NAME,
                "clientVersion": VISIONOS_CLIENT_VERSION,
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice14,1",
                "osName": "visionOS",
                "osVersion": "2.0",
                "hl": "en",
                "gl": "US",
                "utcOffsetMinutes": 0
            }
        },
        "videoId": video_id,
        "playbackContext": {
            "contentPlaybackContext": {
                "html5Preference": "HTML5_PREF_WANTS"
            }
        },
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    if let Some(vd) = visitor_data {
        body["context"]["client"]["visitorData"] = json!(vd);
    }

    let mut extra_headers: Vec<(&str, &str)> = vec![
        ("User-Agent", VISIONOS_USER_AGENT),
        ("X-YouTube-Client-Name", VISIONOS_CLIENT_ID),
        ("X-YouTube-Client-Version", VISIONOS_CLIENT_VERSION),
    ];
    let vd_owned: String;
    if let Some(vd) = visitor_data {
        vd_owned = vd.to_string();
        extra_headers.push(("X-Goog-Visitor-Id", &vd_owned));
    }

    let data = yt_post_to_url(VISIONOS_API_URL, body, &extra_headers)?;

    let status = data
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("");

    if status != "OK" {
        let reason = data
            .get("playabilityStatus")
            .and_then(|p| p.get("reason"))
            .and_then(|r| r.as_str())
            .unwrap_or("Unknown");
        return Err(anyhow::anyhow!(
            "VISIONOS client: status={status}, reason={reason}"
        ));
    }

    let visionos_headers = Some(vec![("User-Agent".to_string(), VISIONOS_USER_AGENT.to_string())]);
    let streams = collect_direct_streams_with_headers_opts(&data, visionos_headers, false);
    Ok(streams)
}

/// ANDROID_VR client player API call — returns direct audio stream URLs with c=ANDROID_VR.
fn get_streams_android_vr(
    video_id: &str,
    visitor_data: Option<&str>,
) -> Result<Vec<StreamSource>, anyhow::Error> {
    let mut body = json!({
        "context": {
            "client": {
                "clientName": ANDROID_VR_CLIENT_NAME,
                "clientVersion": ANDROID_VR_CLIENT_VERSION,
                "deviceMake": "Oculus",
                "deviceModel": "Quest 3",
                "androidSdkVersion": ANDROID_VR_SDK_VERSION,
                "osName": "Android",
                "osVersion": "12L",
                "hl": "en",
                "gl": "US",
                "utcOffsetMinutes": 0
            }
        },
        "videoId": video_id,
        "playbackContext": {
            "contentPlaybackContext": {
                "html5Preference": "HTML5_PREF_WANTS"
            }
        },
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    if let Some(vd) = visitor_data {
        body["context"]["client"]["visitorData"] = json!(vd);
    }

    let mut extra_headers: Vec<(&str, &str)> = vec![
        ("User-Agent", ANDROID_VR_USER_AGENT),
        ("X-YouTube-Client-Name", ANDROID_VR_CLIENT_ID),
        ("X-YouTube-Client-Version", ANDROID_VR_CLIENT_VERSION),
    ];
    let vd_owned: String;
    if let Some(vd) = visitor_data {
        vd_owned = vd.to_string();
        extra_headers.push(("X-Goog-Visitor-Id", &vd_owned));
    }

    let data = yt_post_to_url(ANDROID_VR_API_URL, body, &extra_headers)?;

    let status = data
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("");

    if status != "OK" {
        let reason = data
            .get("playabilityStatus")
            .and_then(|p| p.get("reason"))
            .and_then(|r| r.as_str())
            .unwrap_or("Unknown");
        return Err(anyhow::anyhow!(
            "ANDROID_VR client: status={status}, reason={reason}"
        ));
    }

    let vr_headers = Some(vec![("User-Agent".to_string(), ANDROID_VR_USER_AGENT.to_string())]);
    let streams = collect_direct_streams_with_headers_opts(&data, vr_headers, false);
    Ok(streams)
}

/// ANDROID client player API call — returns direct stream URLs with c=ANDROID.
fn get_streams_android(
    video_id: &str,
    visitor_data: Option<&str>,
) -> Result<Vec<StreamSource>, anyhow::Error> {
    let mut body = json!({
        "context": {
            "client": {
                "clientName": ANDROID_CLIENT_NAME,
                "clientVersion": ANDROID_CLIENT_VERSION,
                "androidSdkVersion": ANDROID_SDK_VERSION,
                "userAgent": ANDROID_USER_AGENT,
                "hl": "en",
                "platform": "MOBILE",
                "osName": "Android",
                "osVersion": "11",
                "timeZone": "UTC",
                "gl": "US",
                "utcOffsetMinutes": 0
            }
        },
        "videoId": video_id,
        "playbackContext": {
            "contentPlaybackContext": {
                "html5Preference": "HTML5_PREF_WANTS"
            }
        },
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    // Inject visitorData into the request body
    if let Some(vd) = visitor_data {
        body["context"]["client"]["visitorData"] = json!(vd);
    }

    let mut extra_headers: Vec<(&str, &str)> = vec![
        ("User-Agent", ANDROID_USER_AGENT),
        ("X-YouTube-Client-Name", ANDROID_CLIENT_ID),
        ("X-YouTube-Client-Version", ANDROID_CLIENT_VERSION),
    ];
    let vd_owned: String;
    if let Some(vd) = visitor_data {
        vd_owned = vd.to_string();
        extra_headers.push(("X-Goog-Visitor-Id", &vd_owned));
    }

    let data = yt_post_to_url(ANDROID_API_URL, body, &extra_headers)?;

    let status = data
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("");

    if status != "OK" {
        let reason = data
            .get("playabilityStatus")
            .and_then(|p| p.get("reason"))
            .and_then(|r| r.as_str())
            .unwrap_or("Unknown");
        return Err(anyhow::anyhow!(
            "ANDROID client: status={status}, reason={reason}"
        ));
    }

    let android_headers = Some(vec![("User-Agent".to_string(), ANDROID_USER_AGENT.to_string())]);
    let streams = collect_direct_streams_with_headers(&data, android_headers);
    Ok(streams)
}

/// IOS client player API call — usually returns direct audio URLs.
///
/// This is an effective middle-ground fallback before TV cipher decoding,
/// especially for cold starts where TV manifest parsing is expensive.
fn get_streams_ios(
    video_id: &str,
    visitor_data: Option<&str>,
) -> Result<Vec<StreamSource>, anyhow::Error> {
    let mut body = json!({
        "context": {
            "client": {
                "clientName": IOS_CLIENT_NAME,
                "clientVersion": IOS_CLIENT_VERSION,
                "deviceModel": "iPhone16,2",
                "userAgent": IOS_USER_AGENT,
                "hl": "en",
                "gl": "US",
                "utcOffsetMinutes": 0
            }
        },
        "videoId": video_id,
        "playbackContext": {
            "contentPlaybackContext": {
                "html5Preference": "HTML5_PREF_WANTS"
            }
        },
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    if let Some(vd) = visitor_data {
        body["context"]["client"]["visitorData"] = json!(vd);
    }

    let mut extra_headers: Vec<(&str, &str)> = vec![
        ("User-Agent", IOS_USER_AGENT),
        ("X-YouTube-Client-Name", IOS_CLIENT_ID),
        ("X-YouTube-Client-Version", IOS_CLIENT_VERSION),
    ];
    let vd_owned: String;
    if let Some(vd) = visitor_data {
        vd_owned = vd.to_string();
        extra_headers.push(("X-Goog-Visitor-Id", &vd_owned));
    }

    let data = yt_post_to_url(IOS_API_URL, body, &extra_headers)?;

    let status = data
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("");

    if status != "OK" {
        let reason = data
            .get("playabilityStatus")
            .and_then(|p| p.get("reason"))
            .and_then(|r| r.as_str())
            .unwrap_or("Unknown");
        return Err(anyhow::anyhow!(
            "IOS client: status={status}, reason={reason}"
        ));
    }

    let ios_headers = Some(vec![("User-Agent".to_string(), IOS_USER_AGENT.to_string())]);
    let streams = collect_direct_streams_with_headers(&data, ios_headers);
    Ok(streams)
}

fn collect_direct_streams_with_headers(
    data: &Value,
    headers: Option<Vec<(String, String)>>,
) -> Vec<StreamSource> {
    collect_direct_streams_with_headers_opts(data, headers, true)
}

fn collect_direct_streams_with_headers_opts(
    data: &Value,
    headers: Option<Vec<(String, String)>>,
    include_muxed: bool,
) -> Vec<StreamSource> {
    let mut formats = data
        .get("streamingData")
        .and_then(|s| s.get("adaptiveFormats"))
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();

    // Also merge formats from `formats` (muxed streams) when requested
    if include_muxed {
        if let Some(muxed) = data
            .get("streamingData")
            .and_then(|s| s.get("formats"))
            .and_then(|f| f.as_array())
        {
            formats.extend(muxed.clone());
        }
    }

    let mut cipher_manifest: Option<cipher::CipherManifest> = None;

    let mut streams: Vec<StreamSource> = formats
        .iter()
        .filter(|f| {
            f.get("mimeType")
                .and_then(|m| m.as_str())
                .map(|m| m.starts_with("audio/") || (m.starts_with("video/") && (m.contains("mp4a") || m.contains("opus"))))
                .unwrap_or(false)
        })
        .filter_map(|f| {
            let mime = f
                .get("mimeType")
                .and_then(|m| m.as_str())
                .unwrap_or("audio/unknown");
            let bitrate = f.get("bitrate").and_then(|b| b.as_u64()).unwrap_or(0) as u32;

            let url = if let Some(direct_url) = f.get("url").and_then(|u| u.as_str()) {
                Some(direct_url.to_string())
            } else {
                let cipher_str = f
                    .get("signatureCipher")
                    .or_else(|| f.get("cipher"))
                    .and_then(|c| c.as_str());
                if let Some(cs) = cipher_str {
                    if cipher_manifest.is_none() {
                        cipher_manifest = cipher::get_cipher_manifest().ok();
                    }
                    if let Some(ref m) = cipher_manifest {
                        cipher::decode_stream_url(cs, m).ok()
                    } else {
                        None
                    }
                } else {
                    None
                }
            }?;

            Some(mapper::to_stream_source_with_headers(
                url,
                bitrate,
                mime,
                headers.clone(),
            ))
        })
        .collect();

    streams.sort_by(|a, b| quality_rank(&b.quality).cmp(&quality_rank(&a.quality)));
    streams
}

/// Collect audio streams from a player API response that has direct `url` fields.
fn collect_direct_streams(data: &Value) -> Vec<StreamSource> {
    collect_direct_streams_with_headers(data, None)
}

/// TVHTML5 client strategy: fetch cipher manifest, request player,
/// then decode signatureCipher URLs. Works for restricted/YTM-exclusive tracks.
fn get_streams_tv(video_id: &str) -> Result<Vec<StreamSource>, anyhow::Error> {
    let mut manifest = Some(
        cipher::get_cipher_manifest()
            .map_err(|e| anyhow::anyhow!("Failed to obtain cipher manifest: {e}"))?,
    );
    let sig_timestamp = manifest
        .as_ref()
        .map(|m| m.sig_timestamp.clone())
        .unwrap_or_default();

    let body = json!({
        "context": {
            "client": {
                "clientName": TV_CLIENT_NAME,
                "clientVersion": TV_CLIENT_VERSION,
                "hl": "en",
                "timeZone": "UTC",
                "gl": "US",
                "utcOffsetMinutes": 0
            }
        },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "playbackContext": {
            "contentPlaybackContext": {
                "html5Preference": "HTML5_PREF_WANTS",
                "signatureTimestamp": sig_timestamp
            }
        }
    });

    let data = yt_post_to_url(
        TV_API_URL,
        body,
        &[
            ("X-YouTube-Client-Name", TV_CLIENT_ID),
            ("X-YouTube-Client-Version", TV_CLIENT_VERSION),
        ],
    )?;

    let status = data
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("UNKNOWN")
        .to_string();

    if status != "OK" {
        let reason = data
            .get("playabilityStatus")
            .and_then(|p| p.get("reason"))
            .and_then(|r| r.as_str())
            .unwrap_or("Unknown reason");
        return Err(anyhow::anyhow!(
            "Video not playable: status={status}, reason={reason}"
        ));
    }

    let adaptive_formats = data
        .get("streamingData")
        .and_then(|s| s.get("adaptiveFormats"))
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();

    let audio_formats: Vec<Value> = adaptive_formats
        .into_iter()
        .filter(|f| {
            f.get("mimeType")
                .and_then(|m| m.as_str())
                .map(|m| m.starts_with("audio/"))
                .unwrap_or(false)
        })
        .collect();

    if audio_formats.is_empty() {
        return Err(anyhow::anyhow!(
            "No audio formats found for video {video_id}"
        ));
    }

    let mut streams = Vec::new();
    for format in &audio_formats {
        let mime_type = format
            .get("mimeType")
            .and_then(|m| m.as_str())
            .unwrap_or("audio/unknown");
        let bitrate = format.get("bitrate").and_then(|b| b.as_u64()).unwrap_or(0) as u32;

        // Direct URL (rare with WEB_REMIX, but handle it)
        if let Some(url) = format.get("url").and_then(|u| u.as_str()) {
            streams.push(mapper::to_stream_source(
                url.to_string(),
                bitrate,
                mime_type,
            ));
            continue;
        }

        // signatureCipher decode
        let cipher_str = format
            .get("signatureCipher")
            .or_else(|| format.get("cipher"))
            .and_then(|c| c.as_str());

        if let (Some(cipher_str), Some(current_manifest)) = (cipher_str, manifest.as_ref()) {
            match cipher::decode_stream_url(cipher_str, current_manifest) {
                Ok(url) => {
                    streams.push(mapper::to_stream_source(url, bitrate, mime_type));
                }
                Err(_) => {
                    if let Ok(fresh_manifest) = cipher::refresh_cipher_manifest() {
                        manifest = Some(fresh_manifest.clone());
                        if let Ok(url) = cipher::decode_stream_url(cipher_str, &fresh_manifest) {
                            streams.push(mapper::to_stream_source(url, bitrate, mime_type));
                        }
                    }
                }
            }
        }
    }

    streams.sort_by(|a, b| quality_rank(&b.quality).cmp(&quality_rank(&a.quality)));

    if streams.is_empty() {
        Err(anyhow::anyhow!(
            "Could not decode any audio stream URLs for {video_id}"
        ))
    } else {
        Ok(streams)
    }
}

fn quality_rank(q: &bex_core::resolver::data_source::Quality) -> u8 {
    use bex_core::resolver::data_source::Quality;
    match q {
        Quality::Lossless => 3,
        Quality::High => 2,
        Quality::Medium => 1,
        Quality::Low => 0,
    }
}
 
