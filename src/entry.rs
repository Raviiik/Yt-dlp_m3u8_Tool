// ------------------------- DOWNLOAD ENTRY -------------------------

/// One download: what to pass to yt-dlp plus the file name and tags (for Spotify).
#[derive(Clone, Default)]
pub struct Entry {
    pub url: String,    // link or "ytsearch1:Artist - Title"
    pub name: String,   // file name (empty - use the video title)
    pub artist: String,
    pub title: String,
    pub album: String,
}

pub fn plain_entry(url: &str) -> Entry {
    Entry { url: url.to_string(), ..Default::default() }
}
