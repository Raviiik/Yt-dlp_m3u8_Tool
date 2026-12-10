// ------------------------- SPOTIFY -------------------------
// Expanding Spotify links (track / album / playlist) into yt-dlp search queries.

use std::collections::HashSet;
use std::env;
use std::time::Duration;

use rspotify::model::{AlbumId, Country, Market, PlayableItem, PlaylistId, TrackId};
use rspotify::prelude::BaseClient;
use rspotify::{ClientCredsSpotify, Credentials};

use crate::config::{cfg_get, cfg_set, CONFIG_NAME};
use crate::entry::{plain_entry, Entry};
use crate::hls::{extract_title, http_get, REQUEST_TIMEOUT};
use crate::paths::sanitize;
use crate::ui::{paint, prompt, DIM, RED, YELLOW};
use crate::util::trunc;

#[derive(Clone, Copy, PartialEq)]
pub enum SpKind {
    Track,
    Album,
    Playlist,
}

impl SpKind {
    fn label(self) -> &'static str {
        match self {
            SpKind::Track => "track",
            SpKind::Album => "album",
            SpKind::Playlist => "playlist",
        }
    }
}

/// https://open.spotify.com/[intl-xx/]track|album|playlist/ID[?...] -> (type, ID).
pub fn parse_spotify(url: &str) -> Option<(SpKind, String)> {
    let url = url.trim().trim_matches(['<', '>', '"', '\'']);
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    if !host.eq_ignore_ascii_case("open.spotify.com") {
        return None;
    }

    let path = path.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (i, s) in segs.iter().enumerate() {
        let kind = match *s {
            "track" => SpKind::Track,
            "album" => SpKind::Album,
            "playlist" => SpKind::Playlist,
            _ => continue,
        };
        let id = segs.get(i + 1)?;
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Some((kind, id.to_string()));
        }
        return None;
    }
    None
}

/// Spotify link dedupe key: si/utm_source parameters are ignored.
pub fn url_dedupe_key(url: &str) -> String {
    if let Some((kind, id)) = parse_spotify(url) {
        let kind = match kind {
            SpKind::Track => "track",
            SpKind::Album => "album",
            SpKind::Playlist => "playlist",
        };
        format!("spotify:{kind}:{id}")
    } else {
        url.trim().to_string()
    }
}

fn spotify_creds() -> Option<(String, String)> {
    let envv = |k: &str| env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let id = envv("SPOTIFY_CLIENT_ID").or_else(|| cfg_get("spotify_id"));
    let sec = envv("SPOTIFY_CLIENT_SECRET").or_else(|| cfg_get("spotify_secret"));
    match (id, sec) {
        (Some(a), Some(b)) => Some((a, b)),
        _ => None,
    }
}

fn ask_spotify_creds() -> Option<(String, String)> {
    println!("{}", paint(YELLOW, "  Reading Spotify albums and playlists requires a Client ID and Client Secret (developer.spotify.com/dashboard)."));
    println!(
        "{}",
        paint(DIM, &format!("  A single track needs no keys: the public Spotify preview is used. Keys are saved to {CONFIG_NAME} next to the program."))
    );
    let id = prompt("Spotify Client ID: ", true).trim().to_string();
    if id.is_empty() {
        return None;
    }
    let sec = prompt("Spotify Client Secret: ", true).trim().to_string();
    if sec.is_empty() {
        return None;
    }
    cfg_set("spotify_id", &id);
    cfg_set("spotify_secret", &sec);
    Some((id, sec))
}

fn spotify_client(id: &str, secret: &str) -> Result<ClientCredsSpotify, String> {
    let sp = ClientCredsSpotify::new(Credentials::new(id, secret));
    sp.request_token().map_err(|e| format!("failed to get a Spotify token: {e}"))?;
    Ok(sp)
}

fn track_entry(artists: &[String], title: &str, album: &str) -> Entry {
    let artist = artists.join(", ");
    let query = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} - {title}")
    };
    Entry {
        url: format!("ytsearch1:{query}"),
        name: sanitize(&query),
        artist,
        title: title.to_string(),
        album: album.to_string(),
    }
}

fn artist_names(a: &[rspotify::model::SimplifiedArtist]) -> Vec<String> {
    a.iter().map(|x| x.name.clone()).collect()
}

/// Tries to extract the artist from the Spotify page SEO title.
/// Example: "SONG - song and lyrics by Artist | Spotify".
fn spotify_artist_from_page_title(page_title: &str) -> Option<String> {
    let cleaned = page_title
        .trim()
        .strip_suffix(" | Spotify")
        .unwrap_or(page_title.trim())
        .trim();

    for marker in [
        " - song and lyrics by ",
        // en dash / em dash variants (\u escapes keep this source file pure ASCII)
        " \u{2013} song and lyrics by ",
        " \u{2014} song and lyrics by ",
        " - song by ",
        " \u{2013} song by ",
        " \u{2014} song by ",
    ] {
        if let Some((_, artist)) = cleaned.split_once(marker) {
            let artist = artist.trim();
            if !artist.is_empty() {
                return Some(artist.to_string());
            }
        }
    }
    None
}

/// The public Spotify oEmbed needs no Client ID/Secret.
/// Used as a fallback for single tracks on HTTP 403.
fn spotify_oembed_track(id: &str) -> Result<Entry, String> {
    let track_url = format!("https://open.spotify.com/track/{id}");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(REQUEST_TIMEOUT))
        .build();

    let mut oembed_url = url::Url::parse("https://open.spotify.com/oembed")
        .map_err(|e| format!("failed to build the oEmbed URL: {e}"))?;
    oembed_url.query_pairs_mut().append_pair("url", &track_url);

    let payload = http_get(&agent, oembed_url.as_str())
        .map_err(|e| format!("Spotify oEmbed is unavailable: {e}"))?;
    let title = crate::config::json_get_string(&payload, "title")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "Spotify oEmbed returned no track title".to_string())?;

    // The Spotify page usually contains the artist name in the HTML <title>.
    let artist = http_get(&agent, &track_url)
        .ok()
        .and_then(|html| extract_title(&html))
        .and_then(|page_title| spotify_artist_from_page_title(&page_title));

    let artists = artist.into_iter().collect::<Vec<_>>();
    Ok(track_entry(&artists, &title, ""))
}

fn spotify_expand(sp: &ClientCredsSpotify, kind: SpKind, id: &str) -> Result<Vec<Entry>, String> {
    // Spotify requires an explicit market with Client Credentials Flow.
    let market = Some(Market::Country(Country::Germany));
    let es = |e: rspotify::model::IdError| e.to_string();
    let ec = |e: rspotify::ClientError| e.to_string();
    let mut out = Vec::new();

    match kind {
        SpKind::Track => {
            let track_id = TrackId::from_id(id.to_string()).map_err(es)?;
            let t = sp.track(track_id, market).map_err(ec)?;
            out.push(track_entry(&artist_names(&t.artists), &t.name, &t.album.name));
        }
        SpKind::Album => {
            let album_id = AlbumId::from_id(id.to_string()).map_err(es)?;
            let album = sp.album(album_id.clone(), market).map_err(ec)?;
            for item in sp.album_track(album_id, market) {
                let track = item.map_err(ec)?;
                out.push(track_entry(&artist_names(&track.artists), &track.name, &album.name));
            }
        }
        SpKind::Playlist => {
            let playlist_id = PlaylistId::from_id(id.to_string()).map_err(es)?;
            for item in sp.playlist_items(playlist_id, None, market) {
                let item = item.map_err(ec)?;
                if let Some(PlayableItem::Track(track)) = item.item {
                    out.push(track_entry(
                        &artist_names(&track.artists),
                        &track.name,
                        &track.album.name,
                    ));
                }
            }
        }
    }

    Ok(out)
}

/// Spotify links -> list of tracks (yt-dlp search queries); other links are kept as is.
pub fn expand_entries(urls: &[String], expand: bool) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut client: Option<ClientCredsSpotify> = None;
    let mut gave_up = false;
    let mut processed_spotify: HashSet<String> = HashSet::new();

    for u in urls {
        let parsed = if expand { parse_spotify(u) } else { None };
        let (kind, id) = match parsed {
            Some(x) => x,
            None => {
                out.push(plain_entry(u));
                continue;
            }
        };

        let kind_name = match kind {
            SpKind::Track => "track",
            SpKind::Album => "album",
            SpKind::Playlist => "playlist",
        };
        let spotify_key = format!("{kind_name}:{id}");
        if !processed_spotify.insert(spotify_key) {
            println!("{}", paint(DIM, "  ↳ Duplicate Spotify link skipped."));
            continue;
        }

        // A track can work without the Web API: use the public oEmbed.
        // For an album/playlist try to get Client Credentials.
        if client.is_none() && !gave_up {
            let creds = spotify_creds().or_else(|| {
                if kind == SpKind::Track {
                    None
                } else {
                    ask_spotify_creds()
                }
            });

            match creds {
                Some((id, secret)) => match spotify_client(&id, &secret) {
                    Ok(c) => client = Some(c),
                    Err(e) => {
                        println!("{}", paint(RED, &format!("  [x] {e}")));
                        println!("{}", paint(DIM, &format!("    Check the Client ID / Secret in {CONFIG_NAME}")));
                        gave_up = true;
                    }
                },
                None if kind != SpKind::Track => gave_up = true,
                None => {}
            }
        }

        if let Some(sp) = client.as_ref() {
            println!("{}", paint(DIM, &format!("  Spotify: reading {}…", kind.label())));
            match spotify_expand(sp, kind, &id) {
                Ok(list) if !list.is_empty() => {
                    println!("{}", paint(DIM, &format!("    tracks found: {}", list.len())));
                    out.extend(list);
                }
                Ok(_) => println!("{}", paint(RED, "  [x] No tracks in the link.")),
                Err(e) if e.contains("403") && kind == SpKind::Track => {
                    println!("{}", paint(YELLOW, "  [!] Spotify Web API returned 403; trying the public oEmbed…"));
                    match spotify_oembed_track(&id) {
                        Ok(entry) => {
                            println!("{}", paint(DIM, "    Track metadata obtained via oEmbed."));
                            out.push(entry);
                        }
                        Err(fallback_error) => {
                            println!("{}", paint(RED, &format!("  [x] Spotify API: {}", trunc(&e, 180))));
                            println!("{}", paint(RED, &format!("  [x] Fallback oEmbed: {}", trunc(&fallback_error, 180))));
                            println!("{}", paint(DIM, "    Check Premium on the app owner's account and the app access in the Spotify Developer Dashboard."));
                        }
                    }
                }
                Err(e) => {
                    println!("{}", paint(RED, &format!("  [x] Spotify: {}", trunc(&e, 200))));
                    if e.contains("403") {
                        println!("{}", paint(DIM, "    HTTP 403 usually means Spotify rejected the app's access. For a Personal/Development app check Premium on the owner's account and the access settings."));
                        if kind == SpKind::Playlist {
                            println!("{}", paint(DIM, "    With the Personal API, playlist contents are not available for all public playlists: Spotify limits them to playlists owned by the owner or collaborators."));
                        }
                    } else if e.contains("404") {
                        println!("{}", paint(DIM, "    Spotify did not find the object or it is unavailable in the selected market (DE)."));
                    }
                }
            }
        } else if kind == SpKind::Track {
            println!("{}", paint(DIM, "  Spotify: getting the track title via the public oEmbed…"));
            match spotify_oembed_track(&id) {
                Ok(entry) => {
                    println!("{}", paint(DIM, "    Track metadata obtained."));
                    out.push(entry);
                }
                Err(e) => println!("{}", paint(RED, &format!("  [x] Could not read the Spotify track: {}", trunc(&e, 200)))),
            }
        } else {
            println!("{}", paint(RED, &format!("  [x] Skipped: {} requires Spotify Web API access.", kind.label())));
            println!("{}", paint(DIM, "    Enter a Client ID and Client Secret; a Personal app needs Premium on the owner's account."));
        }
    }

    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert(entry.url.clone()));
    out
}
