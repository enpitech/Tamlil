/// Supported audio file extensions for import and retranscription.
///
/// Includes native Symphonia formats (MP4, M4A, WAV, MP3, FLAC, OGG, AAC)
/// and FFmpeg-backed formats (MKV, WebM, WMA).
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp4", "m4a", "wav", "mp3", "flac", "ogg", "aac", "mkv", "webm", "wma",
    // Video containers: only the audio track is used (ffmpeg extracts it where Symphonia has no demuxer)
    "mov", "m4v", "avi", "wmv", "mpg", "mpeg", "3gp",
];
