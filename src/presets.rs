// ------------------------- PRESETS -------------------------
// Download strategies and their ffmpeg arguments.

use std::collections::HashSet;

use crate::util::v;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    AudioAsIs,
    VideoAsIs,
    Mp3Best,
    Mp3Small,
    Flac,
    Alac,
    VideoOrig,
    VideoH264,
    Hls,
    HlsMp4,
}

impl Kind {
    /// Result extension. As-downloaded strategies return "" - it comes from the downloaded file.
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Mp3Best | Kind::Mp3Small | Kind::Hls => ".mp3",
            Kind::HlsMp4 | Kind::VideoOrig | Kind::VideoH264 => ".mp4",
            Kind::Flac => ".flac",
            Kind::Alac => ".m4a",
            Kind::AudioAsIs | Kind::VideoAsIs => "",
        }
    }

    pub fn fmt_name(self) -> &'static str {
        match self {
            Kind::Mp3Best | Kind::Mp3Small | Kind::Hls => "MP3",
            Kind::HlsMp4 | Kind::VideoOrig | Kind::VideoH264 => "MP4",
            Kind::Flac => "FLAC",
            Kind::Alac => "ALAC (M4A)",
            Kind::AudioAsIs => "as downloaded (audio)",
            Kind::VideoAsIs => "as downloaded (video)",
        }
    }

    /// ffmpeg encoder required by the strategy (None - ffmpeg is not needed).
    pub fn encoder(self) -> Option<&'static str> {
        match self {
            Kind::Mp3Best | Kind::Mp3Small | Kind::Hls => Some("libmp3lame"),
            Kind::Flac => Some("flac"),
            Kind::Alac => Some("alac"),
            Kind::VideoH264 => Some("libx264"),
            Kind::AudioAsIs | Kind::VideoAsIs | Kind::VideoOrig | Kind::HlsMp4 => None,
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, Kind::VideoOrig | Kind::VideoH264)
    }

    pub fn is_hls(self) -> bool {
        matches!(self, Kind::Hls | Kind::HlsMp4)
    }

    /// Save the downloaded file exactly as is, without any ffmpeg processing.
    pub fn is_as_is(self) -> bool {
        matches!(self, Kind::AudioAsIs | Kind::VideoAsIs)
    }

    /// Single-file video download (no separate streams, so no merge step).
    pub fn is_video_as_is(self) -> bool {
        matches!(self, Kind::VideoAsIs)
    }
}

pub fn preset_ok(k: Kind, ffmpeg: &Option<String>, enc: &HashSet<String>) -> bool {
    if matches!(k, Kind::HlsMp4 | Kind::VideoOrig) {
        return ffmpeg.is_some(); // -c copy, no encoder needed
    }
    match k.encoder() {
        None => true,
        Some(e) => ffmpeg.is_some() && enc.contains(e),
    }
}

#[derive(Clone, Copy)]
pub struct Preset {
    pub name: &'static str,
    pub desc: &'static str,
    pub kind: Kind,
}

pub const PRESETS: [Preset; 10] = [
    Preset {
        name: "Audio — as downloaded (no processing)",
        desc: "best audio saved exactly as downloaded; no ffmpeg, no conversion, keeps its original format",
        kind: Kind::AudioAsIs,
    },
    Preset {
        name: "Video — as downloaded (no processing)",
        desc: "best single-file video saved exactly as downloaded; no ffmpeg, no remux, keeps its original format",
        kind: Kind::VideoAsIs,
    },
    Preset {
        name: "Original → MP4 (no re-encode)",
        desc: "best video + audio as is, ffmpeg only remuxes into MP4",
        kind: Kind::VideoOrig,
    },
    Preset {
        name: "MP4 — H.264 (re-encode)",
        desc: "best video → ffmpeg libx264 CRF 22 + AAC 192k, plays everywhere",
        kind: Kind::VideoH264,
    },
    Preset {
        name: "MP3 — best quality",
        desc: "best audio → ffmpeg libmp3lame VBR V0 (~245 kbps)",
        kind: Kind::Mp3Best,
    },
    Preset {
        name: "MP3 — compact",
        desc: "best audio → ffmpeg libmp3lame 192 kbps, 44.1 kHz",
        kind: Kind::Mp3Small,
    },
    Preset {
        name: "FLAC — lossless",
        desc: "best audio → ffmpeg flac, lossless compression (level 8)",
        kind: Kind::Flac,
    },
    Preset {
        name: "ALAC — lossless (M4A)",
        desc: "best audio → ffmpeg alac, lossless, for Apple devices",
        kind: Kind::Alac,
    },
    Preset {
        name: "m3u8 stream → MP4",
        desc: "page / player / m3u8 → find stream → ffmpeg -c copy, MP4 video",
        kind: Kind::HlsMp4,
    },
    Preset {
        name: "m3u8 stream → MP3",
        desc: "page / player / m3u8 → find stream → MP3 (VBR V0)",
        kind: Kind::Hls,
    },
];

/// Two ffmpeg strategies -> MP3 (audio only, tags are kept).
pub fn mp3_args(kind: Kind) -> Vec<String> {
    let mut a = v(&["-map", "0:a:0", "-vn", "-map_metadata", "0", "-c:a", "libmp3lame", "-ac", "2"]);
    match kind {
        Kind::Mp3Small => a.extend(v(&["-b:a", "192k", "-ar", "44100"])),
        _ => a.extend(v(&["-q:a", "0"])),
    }
    a.extend(v(&["-id3v2_version", "3"]));
    a
}

/// ffmpeg arguments for a strategy: MP3 (two strategies) or lossless (FLAC / ALAC).
pub fn audio_args(kind: Kind) -> Vec<String> {
    match kind {
        Kind::Flac => v(&[
            "-map", "0:a:0", "-vn", "-map_metadata", "0", "-c:a", "flac", "-compression_level", "8",
        ]),
        Kind::Alac => v(&["-map", "0:a:0", "-vn", "-map_metadata", "0", "-c:a", "alac"]),
        _ => mp3_args(kind),
    }
}

/// Video -> MP4: remux without re-encoding (with an audio fallback) or H.264.
pub fn video_variants(kind: Kind) -> Vec<Vec<String>> {
    let mov = v(&["-movflags", "+faststart"]);
    let base = v(&["-map", "0:v:0", "-map", "0:a?"]);
    if kind == Kind::VideoOrig {
        let mut a = base.clone();
        a.extend(v(&["-c", "copy"]));
        a.extend(mov.clone());
        let mut b = base;
        b.extend(v(&["-c:v", "copy", "-c:a", "aac", "-b:a", "192k"]));
        b.extend(mov);
        return vec![a, b];
    }
    let mut a = base;
    a.extend(v(&[
        "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libx264", "-preset", "medium", "-crf", "22",
        "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "192k",
    ]));
    a.extend(mov);
    vec![a]
}
