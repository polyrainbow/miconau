use std::{
    collections::HashMap,
    fs,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};
use unicode_normalization::UnicodeNormalization;
use lofty::file::FileType;
use lofty::prelude::*;
use lofty::probe::Probe;
use crate::utils::format_duration;

/// How often the scan reports that it is still alive while working through a
/// single folder.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Keeps track of how far the scan has got, so a slow library (a big
/// collection on an external drive takes minutes) doesn't look like a hang.
struct ScanProgress {
    started: Instant,
    last_heartbeat: Instant,
    folders: usize,
    tracks: usize,
    sources: usize,
    playlists: usize,
}

impl ScanProgress {
    fn new() -> ScanProgress {
        let now = Instant::now();
        ScanProgress {
            started: now,
            last_heartbeat: now,
            folders: 0,
            tracks: 0,
            sources: 0,
            playlists: 0,
        }
    }

    /// Prints at most one line per HEARTBEAT_INTERVAL. Called per track, so
    /// even a folder with thousands of files keeps showing movement.
    fn heartbeat(&mut self, current: &Path) {
        if self.last_heartbeat.elapsed() < HEARTBEAT_INTERVAL {
            return;
        }
        self.last_heartbeat = Instant::now();
        println!(
            "Still scanning after {}: {} folders, {} tracks. Currently in {:?}",
            format_duration(self.started.elapsed()),
            self.folders,
            self.tracks,
            current,
        );
    }
}

/// The codec of an audio file, as shown next to it in the web UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    Mp3,
    Flac,
    Wav,
    Vorbis,
    Opus,
}

impl AudioFormat {
    /// Taken from the file's contents rather than its extension, so an
    /// `.ogg` or `.oga` says which codec it actually holds.
    fn from_file_type(file_type: FileType) -> Option<AudioFormat> {
        match file_type {
            FileType::Mpeg => Some(AudioFormat::Mp3),
            FileType::Flac => Some(AudioFormat::Flac),
            FileType::Wav => Some(AudioFormat::Wav),
            FileType::Vorbis => Some(AudioFormat::Vorbis),
            FileType::Opus => Some(AudioFormat::Opus),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "MP3",
            AudioFormat::Flac => "FLAC",
            AudioFormat::Wav => "WAV",
            AudioFormat::Vorbis => "OGG",
            AudioFormat::Opus => "OPUS",
        }
    }

    /// Only lossy formats get a bitrate shown: for a lossless file it says
    /// nothing about quality, just how well the audio compressed.
    pub fn is_lossy(self) -> bool {
        matches!(self, AudioFormat::Mp3 | AudioFormat::Vorbis | AudioFormat::Opus)
    }
}

pub struct Track {
    pub filename: PathBuf,
    pub artist: Option<String>,
    pub title: Option<String>,
    /// Whether the file has embedded artwork. The image itself is not kept:
    /// a few thousand folders with embedded covers add up to gigabytes, so
    /// covers are read from the file again when they are served.
    pub has_cover_art: bool,
    /// `None` for a file lofty could not read.
    pub format: Option<AudioFormat>,
    /// Audio bitrate in kbit/s, only recorded for lossy formats.
    pub bitrate_kbps: Option<u32>,
}

impl Track {
    /// The name to show for this track: its title tag, or the file name for
    /// the untagged files a library always has some of.
    pub fn display_title(&self) -> String {
        self.title.clone().unwrap_or_else(|| {
            self.filename
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_else(|| "Unknown".to_string())
        })
    }
}

/// Reads the tags and audio properties of one audio file. The scan already
/// opens every file here, so noting whether it has artwork and what format it
/// is costs nothing extra and saves reopening files later.
fn read_track(path: PathBuf) -> Track {
    let mut track = Track {
        filename: path,
        artist: None,
        title: None,
        has_cover_art: false,
        format: None,
        bitrate_kbps: None,
    };

    let tagged_file = match Probe::open(&track.filename).and_then(|p| p.read()) {
        Ok(tagged_file) => tagged_file,
        Err(_) => return track,
    };

    track.format = AudioFormat::from_file_type(tagged_file.file_type());
    if track.format.is_some_and(AudioFormat::is_lossy) {
        track.bitrate_kbps = tagged_file
            .properties()
            .audio_bitrate()
            .filter(|&bitrate| bitrate > 0);
    }

    if let Some(tag) = tagged_file.primary_tag().or_else(|| tagged_file.first_tag()) {
        track.artist = tag.artist().map(|s| s.to_string());
        track.title = tag.title().map(|s| s.to_string());
        track.has_cover_art = !tag.pictures().is_empty();
    }

    track
}

/// Reads the embedded cover of an audio file. Called when a cover is actually
/// requested rather than during the scan, so covers never accumulate in memory.
pub fn read_cover_art(path: &Path) -> Option<(Vec<u8>, String)> {
    match Probe::open(path).and_then(|p| p.read()) {
        Ok(tagged_file) => {
            if let Some(tag) = tagged_file.primary_tag().or_else(|| tagged_file.first_tag()) {
                if let Some(picture) = tag.pictures().first() {
                    let mime = picture
                        .mime_type()
                        .map(|m| m.to_string())
                        .unwrap_or_else(|| "image/jpeg".to_string());
                    return Some((picture.data().to_vec(), mime));
                }
            }
            None
        }
        Err(_) => None,
    }
}

/// Name of a Folder: its path relative to the library root,
/// so nested folders stay unique (e.g. "Artist/Album"). The library root
/// itself falls back to its own folder name.
fn folder_title(dir: &Path, root: &Path) -> String {
    let relative = dir.strip_prefix(root).unwrap_or(dir);
    if relative.as_os_str().is_empty() {
        root.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| root.to_string_lossy().to_string())
    } else {
        relative.to_string_lossy().to_string()
    }
}

/// Name of a Playlist: the M3U file's path relative to the library root,
/// without its extension (e.g. "Playlists/Road trip").
fn playlist_title(path: &Path, root: &Path) -> String {
    let without_extension = path.with_extension("");
    let relative = without_extension.strip_prefix(root).unwrap_or(&without_extension);
    relative.to_string_lossy().to_string()
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extensions.contains(&extension.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Whether a file or folder name is one the scan never looks into: dotfiles,
/// and the Windows trash folders found on drives that were used on Windows,
/// spelled `$RECYCLE.BIN` or `$Recycle.Bin` depending on the drive.
fn is_skipped_name(name: &str) -> bool {
    is_dotfile(name) || name.to_uppercase().contains("$RECYCLE.BIN")
}

/// A leading dot hides a file, but it is also how some titles begin:
/// "...And You Will Know Us by the Trail of Dead", "...Hits", ".38 Special".
/// What actually needs hiding (`.DS_Store`, the `._01.mp3` AppleDouble files
/// macOS leaves on foreign drives, `.Trashes`, `.git`) has a letter or an
/// underscore after the dot; those titles have another dot or a digit.
fn is_dotfile(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next() == Some('.') && !matches!(chars.next(), Some(next) if next == '.' || next.is_ascii_digit())
}

/// How names are compared when a playlist entry doesn't spell a file exactly.
/// Unicode-normalized, because M3U files written on macOS spell "ü" as "u"
/// plus a combining diaeresis while the file on disk has the single character
/// (or the other way round), which are different bytes to Linux. And
/// case-insensitive, because M3U files written on Windows never had to get the
/// case right.
fn name_key(name: &str) -> String {
    name.nfc().flat_map(char::to_lowercase).collect()
}

/// The names in a folder, each with its `name_key`, read once per folder for
/// all entries of a playlist.
type Listings = HashMap<PathBuf, Vec<(String, String)>>;

fn listing<'a>(listings: &'a mut Listings, dir: &Path) -> &'a [(String, String)] {
    listings.entry(dir.to_path_buf()).or_insert_with(|| {
        let mut names: Vec<(String, String)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !is_skipped_name(name))
            .map(|name| (name_key(&name), name))
            .collect();
        // Sorted so a loose match is always the same one.
        names.sort_by(|a, b| a.1.cmp(&b.1));
        names
    })
}

/// Finds the track a playlist entry means, given as a path relative to the
/// library root, and returns it spelled the way it is on disk. Each component
/// is matched exactly if it can be, otherwise by `name_key`; the file itself
/// may also have a different audio extension, for playlists of `.wav` files
/// whose tracks were converted to `.flac` since.
///
/// Matching against the folder listing rather than asking the file system is
/// what returns the disk's spelling: macOS answers yes for a file in the
/// wrong case, and the scan's own paths would then not compare equal.
fn locate(
    root: &Path,
    relative: &Path,
    allowed_extensions: &[&str],
    listings: &mut Listings,
) -> Option<PathBuf> {
    let components: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let mut found = PathBuf::new();
    for (i, component) in components.iter().enumerate() {
        let is_file = i + 1 == components.len();
        let dir = root.join(&found);
        let fits = |name: &str| {
            let path = dir.join(name);
            if is_file { path.is_file() } else { path.is_dir() }
        };
        let names = listing(listings, &dir);
        let key = name_key(component);
        let name = names
            .iter()
            .find(|(_, name)| name == component && fits(name))
            .or_else(|| names.iter().find(|(name_key, name)| *name_key == key && fits(name)))
            .or_else(|| {
                if !is_file {
                    return None;
                }
                let stem = |name: &str| -> Option<String> {
                    Some(name_key(&Path::new(name).file_stem()?.to_string_lossy()))
                };
                let wanted = stem(component)?;
                names.iter().find(|(_, name)| {
                    has_extension(Path::new(name), allowed_extensions)
                        && stem(name).as_ref() == Some(&wanted)
                        && fits(name)
                })
            })?;
        found.push(&name.1);
    }
    Some(found)
}

/// For an absolute entry: its components without the drive letter, if it has
/// one. A playlist written on another machine names tracks by where they were
/// there (`D:\Musik\Artist\Album\01.mp3`), which means nothing here except
/// for its tail.
fn absolute_entry_parts(entry: &str) -> Option<Vec<&str>> {
    let is_drive = |part: &str| {
        let bytes = part.as_bytes();
        bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
    };
    let parts: Vec<&str> = entry.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    match parts.first() {
        Some(first) if is_drive(first) => Some(parts[1..].to_vec()),
        _ if entry.starts_with('/') => Some(parts),
        _ => None,
    }
}

/// The text of an M3U file. `.m3u8` is UTF-8 by definition, but plain `.m3u`
/// files written by older Windows software are usually Latin-1, so anything
/// that isn't valid UTF-8 is read as Latin-1 instead.
fn decode_playlist(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        // Latin-1 maps every byte to the code point of the same value.
        Err(_) => bytes.iter().map(|&byte| byte as char).collect(),
    }
}

/// Decodes the `%XX` escapes of a `file://` URL.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                i += 3;
            }
            None => {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).to_string()
}

/// Resolves `.` and `..` without touching the disk. Only used on absolute
/// paths, where a `..` can never climb above the root.
fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

/// Turns one line of an M3U file into the library track it points at, or
/// says why it doesn't count. Only existing audio files inside the library
/// are kept: everything the web UI lists can be downloaded, so a Playlist
/// must not reach outside the library folder.
///
/// Entries are matched loosely (see `locate`), and an absolute path that
/// doesn't lead into the library is tried by its tail, longest first, against
/// the library root and the playlist's own folder: `D:\Musik\Artist\01.mp3`
/// finds `Musik/Artist/01.mp3` in the library, and a playlist that named its
/// tracks by the folder they were ripped to still finds them next to itself.
///
/// The returned path is spelled the way the scan spells it (the library
/// folder joined with the relative path as it is on disk), so it compares
/// equal to the same track found in its Folder.
fn resolve_playlist_entry(
    line: &str,
    playlist_dir: &Path,
    root: &Path,
    absolute_root: &Path,
    allowed_extensions: &[&str],
    listings: &mut Listings,
) -> Result<PathBuf, &'static str> {
    let entry = if let Some(path) = line.strip_prefix("file://") {
        percent_decode(path)
    } else if line.contains("://") {
        return Err("not a local file");
    } else {
        line.to_string()
    };
    // Playlists written on Windows separate folders with backslashes.
    let entry = entry.replace('\\', "/");
    if !has_extension(Path::new(&entry), allowed_extensions) {
        return Err("not a supported audio file");
    }

    let absolute_parts = absolute_entry_parts(&entry);
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut outside = false;
    // A drive letter means nothing here, so such an entry only has its tail.
    let has_drive = absolute_parts.is_some() && !entry.starts_with('/');
    if !has_drive {
        let absolute = std::path::absolute(playlist_dir.join(&entry))
            .map_err(|_| "not a valid path")?;
        match normalize(&absolute).strip_prefix(absolute_root) {
            Ok(relative) => candidates.push(relative.to_path_buf()),
            Err(_) => outside = true,
        }
    }
    if let Some(parts) = absolute_parts.filter(|parts| !parts.contains(&"..")) {
        let own_folder = playlist_dir.strip_prefix(root).unwrap_or(Path::new(""));
        for start in 0..parts.len() {
            let tail: PathBuf = parts[start..].iter().collect();
            candidates.push(tail.clone());
            candidates.push(own_folder.join(tail));
        }
    }

    let in_skipped_folder = |relative: &Path| {
        relative
            .components()
            .any(|component| is_skipped_name(&component.as_os_str().to_string_lossy()))
    };
    let mut reason = if outside { "outside the library" } else { "file not found" };
    for (i, relative) in candidates.iter().enumerate() {
        if in_skipped_folder(relative) {
            // Only the entry as written says anything about why it failed;
            // the tails are guesses.
            if i == 0 && !outside {
                reason = "in a folder the library skips";
            }
            continue;
        }
        if let Some(found) = locate(root, relative, allowed_extensions, listings) {
            return Ok(root.join(found));
        }
    }
    Err(reason)
}

/// Reads an M3U file into a Playlist. Returns None when nothing in it is
/// playable, and for the M3U files rippers put next to an album that list
/// only the tracks of the folder they sit in (`own_tracks`): those would show
/// every such Folder twice.
fn read_playlist(
    path: &Path,
    root: &Path,
    own_tracks: &[PathBuf],
    allowed_extensions: &[&str],
    progress: &mut ScanProgress,
) -> Option<LibrarySource> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            println!("Could not read playlist {:?}: {}", path, error);
            return None;
        }
    };
    let playlist_dir = path.parent()?;
    let absolute_root = normalize(&std::path::absolute(root).ok()?);
    let mut listings = Listings::new();

    let mut entries: Vec<PathBuf> = Vec::new();
    for line in decode_playlist(&bytes).lines() {
        let line = line.trim();
        // `#EXTM3U`, `#EXTINF` and the like. EXTINF titles are ignored so a
        // track shows the same title in a Playlist as in its Folder.
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match resolve_playlist_entry(line, playlist_dir, root, &absolute_root, allowed_extensions, &mut listings) {
            Ok(entry) => entries.push(entry),
            Err(reason) => println!("Skipping {:?} in playlist {:?}: {}", line, path, reason),
        }
    }

    if entries.is_empty() {
        println!("Playlist {:?} has nothing playable, skipped.", path);
        return None;
    }
    if entries.iter().all(|entry| own_tracks.contains(entry)) {
        println!("Playlist {:?} only lists its own folder, skipped.", path);
        return None;
    }

    let tracks: Vec<Track> = entries
        .into_iter()
        .map(|entry| {
            progress.heartbeat(playlist_dir);
            read_track(entry)
        })
        .collect();
    let cover_source = tracks
        .iter()
        .find(|track| track.has_cover_art)
        .map(|track| track.filename.clone());

    Some(LibrarySource {
        title: playlist_title(path, root),
        tracks,
        cover_source,
        kind: SourceKind::Playlist,
    })
}

/// Walks `dir` and all of its subfolders, handing every folder that directly
/// contains audio files to `on_source` as a Folder, and every M3U file in it
/// as a Playlist.
fn scan_folder(
    dir: &Path,
    root: &Path,
    allowed_extensions: &[&str],
    on_source: &mut dyn FnMut(LibrarySource),
    progress: &mut ScanProgress,
) {
    progress.folders += 1;
    progress.heartbeat(dir);

    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            println!("Could not read folder {:?}: {}", dir, error);
            return;
        }
    };

    let mut tracks: Vec<Track> = Vec::new();
    let mut playlist_files: Vec<PathBuf> = Vec::new();
    let mut subfolders: Vec<PathBuf> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if is_skipped_name(&entry.file_name().to_string_lossy()) {
            continue;
        }

        if path.is_dir() {
            subfolders.push(path);
        } else if has_extension(&path, allowed_extensions) {
            tracks.push(read_track(path));
            progress.tracks += 1;
            progress.heartbeat(dir);
        } else if has_extension(&path, PLAYLIST_EXTENSIONS) {
            playlist_files.push(path);
        }
    }

    tracks.sort_by_key(|a| a.filename.clone());
    let own_tracks: Vec<PathBuf> = tracks.iter().map(|track| track.filename.clone()).collect();

    if !tracks.is_empty() {

        // The first track's artwork represents the folder. Only the path is
        // kept; the image is read when it is served.
        let cover_source = tracks
            .first()
            .filter(|track| track.has_cover_art)
            .map(|track| track.filename.clone());

        let folder = LibrarySource {
            title: folder_title(dir, root),
            tracks,
            cover_source,
            kind: SourceKind::Folder,
        };

        println!("Folder found: {} ({} tracks)", folder.title, folder.tracks.len());
        progress.sources += 1;
        on_source(folder);
    }

    playlist_files.sort();
    for playlist_file in playlist_files {
        if let Some(playlist) = read_playlist(&playlist_file, root, &own_tracks, allowed_extensions, progress) {
            println!("Playlist found: {} ({} tracks)", playlist.title, playlist.tracks.len());
            progress.sources += 1;
            progress.playlists += 1;
            on_source(playlist);
        }
    }

    subfolders.sort();
    for subfolder in subfolders {
        scan_folder(&subfolder, root, allowed_extensions, on_source, progress);
    }
}

/// Extensions of the M3U files read as Playlists, matched case-insensitively.
const PLAYLIST_EXTENSIONS: &[&str] = &["m3u", "m3u8"];

/// Walks the library folder, handing every source to `on_source` the
/// moment it is found. Lets callers fill a library progressively instead of
/// waiting for the whole (potentially very slow) scan to finish.
pub fn scan_sources(library_folder: &str, on_source: &mut dyn FnMut(LibrarySource)) {
    let allowed_extensions = vec!["mp3", "flac", "wav", "ogg", "oga", "opus"];
    let root = PathBuf::from(library_folder);

    println!("Scanning library at {}...", library_folder);
    let mut progress = ScanProgress::new();
    scan_folder(&root, &root, &allowed_extensions, on_source, &mut progress);

    println!(
        "Scan finished in {}: {} sources ({} playlists), {} tracks in {} folders.",
        format_duration(progress.started.elapsed()),
        progress.sources,
        progress.playlists,
        progress.tracks,
        progress.folders,
    );
}

/// Reads the streams from `streams.txt` in `streams_folder`, with the logos
/// they name resolved against `logos/` in that same folder. The folder is
/// deliberately not the library: streams have nothing to do with the music on
/// disk, so they are configured wherever the user keeps their config.
///
/// Cheap compared to the folder scan, so it can be loaded up front. Streams
/// occupy the lowest white keys, so loading them first keeps the source keys
/// from shifting once the scan starts.
pub fn read_streams(streams_folder: &str) -> Vec<Stream> {
    let mut streams: Vec<Stream> = Vec::new();

    let streams_file = PathBuf::from(streams_folder).join("streams.txt");
    if !streams_file.is_file() {
        println!("No streams file found.");
        return streams;
    }
    println!("Streams file found");

    let file_content = match fs::read_to_string(&streams_file) {
        Ok(content) => content,
        Err(error) => {
            println!("Could not read {:?}: {}", streams_file, error);
            return streams;
        }
    };

    // Split the content by double newlines to get blocks
    let stream_blocks = file_content.split("\n\n");

    for block in stream_blocks {
        let lines: Vec<&str> = block.trim().lines().collect();

        // Each block must have at least name and URL
        if lines.len() >= 2 {
            let name = lines[0].trim();
            let url = lines[1].trim();

            // Optional logo filename
            let logo_svg = if lines.len() >= 3 {
                let filename = lines[2].trim().to_string();
                let filepath = PathBuf::from(streams_folder)
                    .join("logos")
                    .join(&filename);
                println!("Logo file path: {:?}", filepath);
                let svg = fs::read_to_string(filepath);
                match svg {
                    Ok(svg_content) => Some(svg_content),
                    Err(_) => {
                        println!("Error reading logo file: {}", filename);
                        None
                    }
                }
            } else {
                None
            };

            streams.push(Stream {
                name: name.to_string(),
                url: url.to_string(),
                logo_svg: logo_svg.clone(),
            });

            println!(
                "Stream {} found: {}, Logo: {}",
                streams.len(),
                name,
                logo_svg.is_some(),
            );
        }
    }

    streams
}

/// Sort key for sources. Also used to keep the list ordered while a
/// background scan is still filling it.
/// A Folder and a Playlist can share a title (`Mixes/Summer/` and
/// `Mixes/Summer.m3u8`); the Folder then comes first.
fn source_sort_key(source: &LibrarySource) -> (String, u8) {
    let kind_order = match source.kind {
        SourceKind::Folder => 0,
        SourceKind::Playlist => 1,
    };
    (source.title.to_lowercase(), kind_order)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A folder that directly contains tracks.
    Folder,
    /// An M3U or M3U8 file listing tracks from anywhere in the library.
    Playlist,
}

/// Names a LibrarySource independently of its index, which shifts whenever
/// a scan inserts a source before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceId {
    pub kind: SourceKind,
    pub title: String,
}

/// A Source that comes from the library rather than from the streams file.
pub struct LibrarySource {
    pub title: String,
    pub tracks: Vec<Track>,
    /// The audio file whose embedded cover represents this source, if any.
    /// Holding the path instead of the image keeps a large library's covers
    /// out of memory.
    pub cover_source: Option<PathBuf>,
    pub kind: SourceKind,
}

impl LibrarySource {
    fn track(&self, file_path: &Path) -> Option<&Track> {
        self.tracks.iter().find(|track| track.filename == file_path)
    }

    pub fn id(&self) -> SourceId {
        SourceId {
            kind: self.kind,
            title: self.title.clone(),
        }
    }

    /// Whether this source should be shown for `filter`. Every word of the
    /// filter has to turn up somewhere in the source - its own title, or the
    /// title or artist of one of its tracks - but they may turn up in
    /// different places, so "beatles revolver" finds the album even though
    /// neither word alone identifies it. An empty filter matches everything.
    pub fn matches_filter(&self, filter: &str) -> bool {
        let words: Vec<String> = filter
            .split_whitespace()
            .map(|word| word.to_lowercase())
            .collect();
        if words.is_empty() {
            return true;
        }

        let mut fields: Vec<String> = vec![self.title.to_lowercase()];
        for track in &self.tracks {
            fields.push(track.display_title().to_lowercase());
            if let Some(artist) = &track.artist {
                fields.push(artist.to_lowercase());
            }
        }

        words
            .iter()
            .all(|word| fields.iter().any(|field| field.contains(word)))
    }

    /// The formats of this source's tracks in order of first appearance,
    /// e.g. `["FLAC"]`, or `["MP3", "FLAC"]` for a mixed folder.
    pub fn format_labels(&self) -> Vec<&'static str> {
        let mut labels: Vec<&'static str> = Vec::new();
        for format in self.tracks.iter().filter_map(|track| track.format) {
            if !labels.contains(&format.label()) {
                labels.push(format.label());
            }
        }
        labels
    }

    /// The average bitrate in kbit/s, if every track is lossy. A VBR album
    /// has a different bitrate on every track, so one number for the whole
    /// source has to be an average.
    pub fn average_bitrate_kbps(&self) -> Option<u32> {
        let bitrates: Option<Vec<u32>> = self
            .tracks
            .iter()
            .map(|track| track.format.filter(|format| format.is_lossy()).and(track.bitrate_kbps))
            .collect();
        let bitrates = bitrates.filter(|bitrates| !bitrates.is_empty())?;
        let total: u64 = bitrates.iter().map(|&bitrate| bitrate as u64).sum();
        Some((total as f64 / bitrates.len() as f64).round() as u32)
    }
}

pub struct Stream {
    pub name: String,
    pub url: String,
    pub logo_svg: Option<String>,
}

pub struct Library {
    pub folder: String,
    /// The Folders and Playlists, sorted by title. Streams are Sources too, but they come
    /// from outside the library and are kept apart in `streams`.
    pub sources: Vec<LibrarySource>,
    pub streams: Vec<Stream>,
    /// Whether the scan filling this library is done. Until then, a track
    /// that isn't in `sources` may simply not have been read yet.
    pub is_complete: bool,
}

impl Library {
    /// An unscanned library, used while the real scan runs in the background.
    pub fn empty(library_folder: String) -> Library {
        Library {
            folder: library_folder,
            sources: Vec::new(),
            streams: Vec::new(),
            is_complete: false,
        }
    }

    /// Inserts a source at its sorted position, so the library stays ordered
    /// even while a background scan is still adding to it.
    pub fn insert_source(&mut self, source: LibrarySource) {
        let key = source_sort_key(&source);
        let position = self
            .sources
            .partition_point(|existing| source_sort_key(existing) <= key);
        self.sources.insert(position, source);
    }

    /// Finds the source and track a file belongs to: `preferred` if it holds
    /// the file, otherwise the Folder the file lives in. A track can be in
    /// any number of Playlists, so only the caller knows which one it is
    /// playing from; its Folder, though, is given by its own path, so no scan
    /// of the whole library is needed.
    pub fn find_track(
        &self,
        file_path: &Path,
        preferred: Option<&SourceId>,
    ) -> Option<(&LibrarySource, &Track)> {
        if let Some(preferred) = preferred {
            let found = self
                .sources
                .iter()
                .find(|source| source.kind == preferred.kind && source.title == preferred.title)
                .and_then(|source| Some((source, source.track(file_path)?)));
            if found.is_some() {
                return found;
            }
        }

        let folder = file_path.parent()?;
        let title = folder_title(folder, Path::new(&self.folder));
        let source = self
            .sources
            .iter()
            .find(|source| source.kind == SourceKind::Folder && source.title == title)?;
        Some((source, source.track(file_path)?))
    }

    /// How clients refer to a track: its path relative to the library folder.
    /// Unlike an index, it still means the same track after a scan or an
    /// upload has added sources.
    pub fn relative_track_path(&self, track: &Track) -> String {
        track.filename
            .strip_prefix(&self.folder)
            .unwrap_or(&track.filename)
            .to_string_lossy()
            .to_string()
    }

    /// Finds the track `relative_track_path` gave `relative_path` for. Only
    /// what the scan listed is found, however the path is written, so it is
    /// safe to serve whatever this returns.
    pub fn find_track_by_relative_path(&self, relative_path: &str) -> Option<&Track> {
        let file_path = Path::new(&self.folder).join(relative_path);
        let title = folder_title(file_path.parent()?, Path::new(&self.folder));
        let folders = self
            .sources
            .iter()
            .filter(|source| source.kind == SourceKind::Folder && source.title == title);
        // During a scan a Playlist can be there before the Folders its tracks
        // live in.
        let playlists = self
            .sources
            .iter()
            .filter(|source| source.kind == SourceKind::Playlist);

        folders
            .chain(playlists)
            .flat_map(|source| &source.tracks)
            .find(|track| self.relative_track_path(track) == relative_path)
    }

    /// Logs the sources with the index each one is reachable at, both on the
    /// keyboard and in the web API.
    pub fn log_sources(&self) {
        for (i, source) in self.sources.iter().enumerate() {
            println!("{}: {} ({} tracks)", i + 1, source.title, source.tracks.len());
        }
    }

    /// Scans the whole library at once. Blocks until the scan is done, so
    /// callers that need to stay responsive should use `scan_sources`
    /// together with `insert_source` instead.
    ///
    /// Leaves `streams` empty: they come from a folder of their own that the
    /// library knows nothing about, so a caller replacing its library with a
    /// rescan has to carry the streams over itself.
    pub fn new(library_folder: String) -> Library {
        let mut library = Library::empty(library_folder.clone());

        let mut sources: Vec<LibrarySource> = Vec::new();
        scan_sources(&library_folder, &mut |source| sources.push(source));
        for source in sources {
            library.insert_source(source);
        }
        library.is_complete = true;

        library.log_sources();
        library
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::MAIN_SEPARATOR;

    /// A library folder in the system temp dir that deletes itself again when
    /// the test ends.
    struct TempLibrary {
        path: PathBuf,
    }

    impl TempLibrary {
        fn new(name: &str) -> TempLibrary {
            let path = std::env::temp_dir()
                .join(format!("miconau-test-{}-{}", std::process::id(), name));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            TempLibrary { path }
        }

        /// Creates an empty folder, relative to the library root.
        fn folder(&self, relative: &str) -> &TempLibrary {
            fs::create_dir_all(self.path.join(relative)).unwrap();
            self
        }

        /// Creates a file (and any missing parent folders), relative to the
        /// library root. The content is irrelevant for scanning, so tracks are
        /// simply empty files without tags.
        fn file(&self, relative: &str, content: &str) -> &TempLibrary {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
            self
        }

        /// Creates a file with raw bytes, for content that has to be a valid
        /// audio file.
        fn bytes(&self, relative: &str, content: &[u8]) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn scan(&self) -> Library {
            Library::new(self.path.to_str().unwrap().to_string())
        }

        fn source_titles(&self) -> Vec<String> {
            self.scan()
                .sources
                .into_iter()
                .map(|source| source.title)
                .collect()
        }

        fn name(&self) -> String {
            self.path.file_name().unwrap().to_string_lossy().to_string()
        }
    }

    impl Drop for TempLibrary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Builds a folder title from path segments, so expectations don't depend
    /// on the platform's path separator.
    fn title(segments: &[&str]) -> String {
        segments.join(&MAIN_SEPARATOR.to_string())
    }

    #[test]
    fn folder_title_is_relative_to_the_library_root() {
        let root = PathBuf::from("/music");

        assert_eq!(folder_title(&root.join("Album"), &root), "Album");
        assert_eq!(
            folder_title(&root.join("Artist").join("Album"), &root),
            title(&["Artist", "Album"])
        );
        // the library root itself falls back to its own folder name
        assert_eq!(folder_title(&root, &root), "music");
    }

    #[test]
    fn finds_sources_in_subdirectories() {
        let library = TempLibrary::new("subdirectories");
        library
            .file("Top Album/01.mp3", "")
            .file("Artist/Album A/01.mp3", "")
            .file("Artist/Album B/01.mp3", "")
            .file("Deep/One/Two/Three/01.flac", "");

        assert_eq!(
            library.source_titles(),
            vec![
                title(&["Artist", "Album A"]),
                title(&["Artist", "Album B"]),
                title(&["Deep", "One", "Two", "Three"]),
                "Top Album".to_string(),
            ]
        );
    }

    #[test]
    fn adds_audio_files_in_the_library_root_as_a_source() {
        let library = TempLibrary::new("root-tracks");
        library.file("01.mp3", "").file("Album/01.mp3", "");

        assert_eq!(
            library.source_titles(),
            vec!["Album".to_string(), library.name()]
        );
    }

    #[test]
    fn skips_folders_without_audio_files() {
        let library = TempLibrary::new("no-audio");
        library
            .folder("Empty Folder")
            .file("logos/station.svg", "<svg/>")
            .file("Artist/notes.txt", "hello")
            // "Artist" itself holds no audio, only the album below it does
            .file("Artist/Album/01.mp3", "");

        assert_eq!(
            library.source_titles(),
            vec![title(&["Artist", "Album"])]
        );
    }

    #[test]
    fn skips_hidden_files_and_folders() {
        let library = TempLibrary::new("hidden");
        library
            .file("Album/01.mp3", "")
            .file("Album/._02.mp3", "")
            .file(".hidden/01.mp3", "");

        let sources = library.scan().sources;
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].title, "Album");
        assert_eq!(sources[0].tracks.len(), 1);
    }

    #[test]
    fn keeps_titles_that_start_with_dots() {
        let library = TempLibrary::new("dotted-titles");
        library
            .file("...And You Will Know Us/IX/01.flac", "")
            .file("Phil Collins/...Hits/01.mp3", "")
            .file(".38 Special/Rockin' into the Night/01.mp3", "")
            .file(".DS_Store", "")
            .file(".Trashes/501/01.mp3", "")
            .file("._Album/01.mp3", "");

        assert_eq!(
            library.source_titles(),
            vec![
                title(&["...And You Will Know Us", "IX"]),
                title(&[".38 Special", "Rockin' into the Night"]),
                title(&["Phil Collins", "...Hits"]),
            ]
        );
    }

    #[test]
    fn skips_windows_recycle_bins() {
        let library = TempLibrary::new("recycle-bin");
        library
            .file("Album/01.mp3", "")
            .file("$RECYCLE.BIN/Deleted Album/01.mp3", "")
            .file("Artist/$Recycle.Bin/S-1-5-21/01.mp3", "");

        assert_eq!(library.source_titles(), vec!["Album"]);
    }

    #[test]
    fn matches_extensions_case_insensitively() {
        let library = TempLibrary::new("extensions");
        library
            .file("Album/01.MP3", "")
            .file("Album/02.Flac", "")
            .file("Album/03.WaV", "")
            .file("Album/04.OGG", "")
            .file("Album/05.Oga", "")
            .file("Album/06.OPUS", "")
            .file("Album/07.m4a", "")
            .file("Album/08", "");

        let sources = library.scan().sources;
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources[0]
                .tracks
                .iter()
                .map(|track| track.filename.file_name().unwrap().to_string_lossy().to_string())
                .collect::<Vec<String>>(),
            vec![
                "01.MP3".to_string(),
                "02.Flac".to_string(),
                "03.WaV".to_string(),
                "04.OGG".to_string(),
                "05.Oga".to_string(),
                "06.OPUS".to_string(),
            ]
        );
    }

    #[test]
    fn sorts_tracks_by_filename() {
        let library = TempLibrary::new("track-order");
        library
            .file("Album/03.mp3", "")
            .file("Album/01.mp3", "")
            .file("Album/02.mp3", "");

        let sources = library.scan().sources;
        assert_eq!(
            sources[0]
                .tracks
                .iter()
                .map(|track| track.filename.file_name().unwrap().to_string_lossy().to_string())
                .collect::<Vec<String>>(),
            vec!["01.mp3".to_string(), "02.mp3".to_string(), "03.mp3".to_string()]
        );
    }

    #[test]
    fn finds_a_track_by_its_file_path() {
        let library = TempLibrary::new("find-track");
        library
            .file("Artist/Album/01.mp3", "")
            .file("Artist/Album/02.mp3", "")
            .file("Other/01.mp3", "");
        let scanned = library.scan();

        let (source, track) = scanned
            .find_track(&library.path.join("Artist/Album/02.mp3"), None)
            .expect("track should be found");
        assert_eq!(source.title, title(&["Artist", "Album"]));
        assert_eq!(track.display_title(), "02");
    }

    #[test]
    fn finds_a_track_in_the_library_root() {
        let library = TempLibrary::new("find-root-track");
        library.file("01.mp3", "").file("Album/01.mp3", "");
        let scanned = library.scan();

        let (source, _) = scanned
            .find_track(&library.path.join("01.mp3"), None)
            .expect("track should be found");
        assert_eq!(source.title, library.name());
    }

    #[test]
    fn finds_no_track_for_files_outside_the_library() {
        let library = TempLibrary::new("find-nothing");
        library.file("Album/01.mp3", "");
        let scanned = library.scan();

        // a stream, and a file in a folder the library does know
        assert!(scanned.find_track(Path::new("http://example.com/stream"), None).is_none());
        assert!(scanned.find_track(&library.path.join("Album/99.mp3"), None).is_none());
    }

    #[test]
    fn source_titles_are_unique_for_identically_named_subfolders() {
        let library = TempLibrary::new("duplicate-names");
        library
            .file("Artist A/Live/01.mp3", "")
            .file("Artist B/Live/01.mp3", "");

        let titles = library.source_titles();
        assert_eq!(
            titles,
            vec![title(&["Artist A", "Live"]), title(&["Artist B", "Live"])]
        );
    }

    /// Writes a valid but silent 128 kbit/s mp3 without tags.
    fn write_mp3(library: &TempLibrary, relative: &str) -> PathBuf {
        // A run of silent MPEG-1 Layer III frames (128 kbps, 44.1 kHz, so
        // 417 bytes each). lofty reads audio properties and rejects the file
        // unless it finds consecutive valid frames.
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0);
        library.bytes(relative, &frame.repeat(8))
    }

    /// Writes an mp3 with an embedded cover, and returns the picture bytes it
    /// was given.
    fn write_mp3_with_cover(library: &TempLibrary, relative: &str) -> Vec<u8> {
        use lofty::config::WriteOptions;
        use lofty::picture::{MimeType, Picture, PictureType};
        use lofty::tag::{Tag, TagType};

        let path = write_mp3(library, relative);

        let picture_data = b"not really a jpeg, but never decoded".to_vec();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.push_picture(Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::Jpeg),
            None,
            picture_data.clone(),
        ));
        tag.save_to_path(&path, WriteOptions::default()).unwrap();

        picture_data
    }

    #[test]
    fn cover_art_is_referenced_by_path_and_read_on_demand() {
        let library = TempLibrary::new("cover-art");
        let picture_data = write_mp3_with_cover(&library, "With Cover/01.mp3");
        library.file("Without Cover/01.mp3", "");

        let scanned = library.scan();
        let with_cover = scanned
            .sources
            .iter()
            .find(|source| source.title == "With Cover")
            .unwrap();
        let without_cover = scanned
            .sources
            .iter()
            .find(|source| source.title == "Without Cover")
            .unwrap();

        // the scan records where the cover is, not the cover itself
        assert_eq!(
            with_cover.cover_source,
            Some(library.path.join("With Cover/01.mp3"))
        );
        assert!(with_cover.tracks[0].has_cover_art);
        assert_eq!(without_cover.cover_source, None);
        assert!(!without_cover.tracks[0].has_cover_art);

        // and serving it reads the image back out of the file
        let (data, mime) = read_cover_art(with_cover.cover_source.as_ref().unwrap()).unwrap();
        assert_eq!(data, picture_data);
        assert_eq!(mime, "image/jpeg");
    }

    #[test]
    fn records_format_and_bitrate_of_lossy_tracks() {
        let library = TempLibrary::new("format");
        write_mp3(&library, "Album/01.mp3");
        // not a readable audio file, so nothing is known about it
        library.file("Album/02.flac", "");

        let sources = library.scan().sources;
        let tracks = &sources[0].tracks;
        assert_eq!(tracks[0].format, Some(AudioFormat::Mp3));
        assert_eq!(tracks[0].bitrate_kbps, Some(128));
        assert_eq!(tracks[1].format, None);
        assert_eq!(tracks[1].bitrate_kbps, None);
    }

    fn encoded_track(format: AudioFormat, bitrate_kbps: Option<u32>) -> Track {
        Track {
            format: Some(format),
            bitrate_kbps,
            ..track("01.mp3", None, None)
        }
    }

    fn source_of(tracks: Vec<Track>) -> LibrarySource {
        LibrarySource {
            tracks,
            ..empty_source("Album")
        }
    }

    #[test]
    fn source_lists_each_format_once_in_order_of_appearance() {
        let source = source_of(vec![
            encoded_track(AudioFormat::Mp3, Some(320)),
            encoded_track(AudioFormat::Flac, None),
            encoded_track(AudioFormat::Mp3, Some(320)),
            track("unreadable.mp3", None, None),
        ]);
        assert_eq!(source.format_labels(), vec!["MP3", "FLAC"]);
        assert!(empty_source("Empty").format_labels().is_empty());
    }

    #[test]
    fn source_bitrate_is_the_average_of_its_lossy_tracks() {
        let vbr = source_of(vec![
            encoded_track(AudioFormat::Mp3, Some(240)),
            encoded_track(AudioFormat::Mp3, Some(251)),
        ]);
        assert_eq!(vbr.average_bitrate_kbps(), Some(246));

        // a single lossless or unknown track makes one number meaningless
        let mixed = source_of(vec![
            encoded_track(AudioFormat::Mp3, Some(320)),
            encoded_track(AudioFormat::Flac, None),
        ]);
        assert_eq!(mixed.average_bitrate_kbps(), None);
        let unknown = source_of(vec![
            encoded_track(AudioFormat::Opus, Some(160)),
            encoded_track(AudioFormat::Opus, None),
        ]);
        assert_eq!(unknown.average_bitrate_kbps(), None);
        assert_eq!(empty_source("Empty").average_bitrate_kbps(), None);
    }

    fn empty_source(title: &str) -> LibrarySource {
        LibrarySource {
            title: title.to_string(),
            tracks: Vec::new(),
            cover_source: None,
            kind: SourceKind::Folder,
        }
    }

    #[test]
    fn inserted_sources_stay_sorted() {
        let mut library = Library::empty("/music".to_string());
        for title in ["Zebra", "apple", "Middle", "Apricot"] {
            library.insert_source(empty_source(title));
        }

        assert_eq!(
            library
                .sources
                .iter()
                .map(|source| source.title.clone())
                .collect::<Vec<String>>(),
            vec!["apple", "Apricot", "Middle", "Zebra"]
        );
    }

    /// The progressive scan main uses must end up with exactly the library a
    /// blocking `Library::new` would have produced.
    #[test]
    fn scanning_progressively_yields_the_same_sources_as_a_full_scan() {
        let temp = TempLibrary::new("progressive");
        temp.file("Zebra/01.mp3", "")
            .file("apple/01.mp3", "")
            .file("Artist/01.mp3", "")
            .file("Artist/Album/01.mp3", "");

        let folder = temp.path.to_str().unwrap().to_string();
        let mut progressive = Library::empty(folder.clone());
        scan_sources(&folder, &mut |source| {
            progressive.insert_source(source)
        });

        assert_eq!(
            progressive
                .sources
                .iter()
                .map(|source| source.title.clone())
                .collect::<Vec<String>>(),
            temp.source_titles()
        );
        assert_eq!(progressive.sources.len(), 4);
    }

    fn track(filename: &str, title: Option<&str>, artist: Option<&str>) -> Track {
        Track {
            filename: PathBuf::from(filename),
            artist: artist.map(|artist| artist.to_string()),
            title: title.map(|title| title.to_string()),
            has_cover_art: false,
            format: None,
            bitrate_kbps: None,
        }
    }

    fn filter_source() -> LibrarySource {
        LibrarySource {
            title: "The Beatles/Revolver".to_string(),
            tracks: vec![
                track("01.mp3", Some("Taxman"), Some("The Beatles")),
                track("02.mp3", Some("Eleanor Rigby"), Some("The Beatles")),
                track("03 Untagged Song.mp3", None, None),
            ],
            cover_source: None,
            kind: SourceKind::Folder,
        }
    }

    #[test]
    fn filter_matches_source_title_song_title_and_artist() {
        let source = filter_source();

        assert!(source.matches_filter("revolver"));
        assert!(source.matches_filter("rigby"));
        assert!(source.matches_filter("beatles"));
        // untagged tracks are matched by the name they are shown under
        assert!(source.matches_filter("untagged song"));

        assert!(!source.matches_filter("zappa"));
    }

    #[test]
    fn filter_matches_case_insensitively_and_on_partial_words() {
        let source = filter_source();

        assert!(source.matches_filter("BEATLES"));
        assert!(source.matches_filter("ReVoLvEr"));
        assert!(source.matches_filter("axma"));
    }

    #[test]
    fn every_filter_word_has_to_match_but_they_may_match_different_fields() {
        let source = filter_source();

        // "beatles" is an artist, "revolver" the source title
        assert!(source.matches_filter("beatles revolver"));
        // and one word missing is enough to drop the source
        assert!(!source.matches_filter("beatles yesterday"));
    }

    #[test]
    fn an_empty_filter_matches_every_source() {
        let source = filter_source();

        assert!(source.matches_filter(""));
        assert!(source.matches_filter("   "));
        assert!(empty_source("Anything").matches_filter(""));
    }

    #[test]
    fn reads_streams_from_the_streams_folder() {
        let folder = TempLibrary::new("streams");
        folder.file(
            "streams.txt",
            "A Stream\nhttp://example.com/a\n\nB Stream\nhttp://example.com/b",
        );

        let streams = read_streams(folder.path.to_str().unwrap());
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].name, "A Stream");
        assert_eq!(streams[0].url, "http://example.com/a");
        assert_eq!(streams[1].name, "B Stream");
    }

    #[test]
    fn reads_stream_logos_from_the_streams_folder() {
        let folder = TempLibrary::new("stream-logos");
        folder
            .file(
                "streams.txt",
                "With Logo\nhttp://example.com/a\nstation.svg\n\nMissing Logo\nhttp://example.com/b\ngone.svg\n\nNo Logo\nhttp://example.com/c",
            )
            .file("logos/station.svg", "<svg id=\"station\"/>");

        let streams = read_streams(folder.path.to_str().unwrap());
        assert_eq!(streams.len(), 3);
        // the logo is resolved against the streams folder, not the library
        assert_eq!(streams[0].logo_svg.as_deref(), Some("<svg id=\"station\"/>"));
        // a logo that isn't there must not lose the stream itself
        assert_eq!(streams[1].logo_svg, None);
        assert_eq!(streams[1].url, "http://example.com/b");
        assert_eq!(streams[2].logo_svg, None);
    }

    #[test]
    fn a_missing_streams_folder_yields_no_streams() {
        let folder = TempLibrary::new("no-streams");

        assert!(read_streams(folder.path.to_str().unwrap()).is_empty());
        assert!(read_streams(
            folder.path.join("does-not-exist").to_str().unwrap()
        )
        .is_empty());
    }

    /// Streams live outside the library folder, so a scan must not pick them
    /// up even when a leftover streams.txt is sitting in the library root.
    #[test]
    fn scanning_the_library_finds_no_streams() {
        let library = TempLibrary::new("streams-not-in-library");
        library
            .file("streams.txt", "A Stream\nhttp://example.com/a")
            .file("Album/01.mp3", "");

        let scanned = library.scan();
        assert!(scanned.streams.is_empty());
        // the streams file must not turn the root into a source either
        assert_eq!(
            scanned
                .sources
                .into_iter()
                .map(|source| source.title)
                .collect::<Vec<String>>(),
            vec!["Album".to_string()]
        );
    }

    // --- Playlists (M3U / M3U8 files) ---

    fn playlists(library: &Library) -> Vec<&LibrarySource> {
        library
            .sources
            .iter()
            .filter(|source| source.kind == SourceKind::Playlist)
            .collect()
    }

    /// The tracks of a source as paths relative to the library root, which
    /// reads far better in an assertion than absolute temp paths.
    fn relative_tracks(library: &TempLibrary, source: &LibrarySource) -> Vec<String> {
        source
            .tracks
            .iter()
            .map(|track| {
                track
                    .filename
                    .strip_prefix(&library.path)
                    .unwrap()
                    .to_string_lossy()
                    .replace(MAIN_SEPARATOR, "/")
            })
            .collect()
    }

    #[test]
    fn finds_playlists_with_tracks_from_several_folders() {
        let library = TempLibrary::new("playlist-basic");
        library
            .file("A/Album/01.mp3", "")
            .file("A/Album/02.mp3", "")
            .file("B/Other/01.flac", "")
            .file("Playlists/Road trip.m3u8", "../B/Other/01.flac\n../A/Album/02.mp3\n../A/Album/01.mp3\n");

        let scanned = library.scan();
        let found = playlists(&scanned);
        assert_eq!(found.len(), 1);
        // named by its path without the extension
        assert_eq!(found[0].title, title(&["Playlists", "Road trip"]));
        // in the file's order, not sorted
        assert_eq!(
            relative_tracks(&library, found[0]),
            vec!["B/Other/01.flac", "A/Album/02.mp3", "A/Album/01.mp3"]
        );
    }

    #[test]
    fn playlist_keeps_duplicate_entries() {
        let library = TempLibrary::new("playlist-duplicates");
        library
            .file("Album/01.mp3", "")
            .file("Mix.m3u", "Album/01.mp3\nAlbum/01.mp3\n");

        let scanned = library.scan();
        assert_eq!(
            relative_tracks(&library, playlists(&scanned)[0]),
            vec!["Album/01.mp3", "Album/01.mp3"]
        );
    }

    #[test]
    fn playlist_ignores_comments_and_extinf_titles() {
        let library = TempLibrary::new("playlist-comments");
        library
            .file("Album/01.mp3", "")
            .file(
                "Mix.m3u",
                "#EXTM3U\n#EXTINF:123,Someone - Not The Tag Title\nAlbum/01.mp3\n\n   \n",
            );

        let scanned = library.scan();
        let found = playlists(&scanned);
        assert_eq!(found[0].tracks.len(), 1);
        assert_eq!(found[0].tracks[0].display_title(), "01");
    }

    #[test]
    fn playlist_resolves_backslashes_absolute_paths_and_file_urls() {
        let library = TempLibrary::new("playlist-path-forms");
        library
            .file("Artist/Album/01.mp3", "")
            .file("Artist/Album/02.mp3", "")
            .file("Artist/Sigur Rós/03.mp3", "");
        let absolute = library.path.join("Artist/Album/02.mp3");
        let file_url = format!(
            "file://{}",
            library.path.join("Artist/Sigur%20R%C3%B3s/03.mp3").to_string_lossy()
        );
        library.file(
            "Lists/Mix.m3u8",
            &format!(
                "..\\Artist\\Album\\01.mp3\n{}\n{}\n",
                absolute.to_string_lossy(),
                file_url
            ),
        );

        let scanned = library.scan();
        assert_eq!(
            relative_tracks(&library, playlists(&scanned)[0]),
            vec!["Artist/Album/01.mp3", "Artist/Album/02.mp3", "Artist/Sigur Rós/03.mp3"]
        );
    }

    #[test]
    fn playlist_skips_entries_that_are_not_library_tracks() {
        let library = TempLibrary::new("playlist-skips");
        let outside = TempLibrary::new("playlist-skips-outside");
        outside.file("Elsewhere/01.mp3", "");
        library
            .file("Album/01.mp3", "")
            .file("Album/cover.jpg", "")
            .file("Album/notes.m4a", "")
            .file(".hidden/01.mp3", "")
            .file("Other.m3u", "Album/01.mp3\n");
        library.file(
            "Lists/Mix.m3u",
            &[
                "../Album/01.mp3",
                "../Album/missing.mp3",
                "../Album/cover.jpg",
                "../Album/notes.m4a",
                "../.hidden/01.mp3",
                "http://example.com/stream.mp3",
                "../Other.m3u",
                &outside.path.join("Elsewhere/01.mp3").to_string_lossy(),
                &format!("../../{}/Elsewhere/01.mp3", outside.name()),
            ]
            .join("\n"),
        );

        let scanned = library.scan();
        let mix = playlists(&scanned)
            .into_iter()
            .find(|playlist| playlist.title == title(&["Lists", "Mix"]))
            .unwrap();
        assert_eq!(relative_tracks(&library, mix), vec!["Album/01.mp3"]);
    }

    #[test]
    fn playlist_matches_entries_loosely_and_returns_the_disk_spelling() {
        let library = TempLibrary::new("playlist-loose");
        library
            // NFC on disk, as Linux tools write it
            .file("Das Bo/T\u{fc}rlich.flac", "")
            // NFD on disk, as files copied from a Mac arrive
            .file("Mo\u{308}tley Cru\u{308}e/Kickstart.mp3", "")
            .file("the killermeters/twisted wheel.mp3", "")
            .file("Tron/01 - Overture.flac", "")
            .file("Tron/02 - The Grid.wav", "")
            .file("Tron/02 - The Grid.flac", "")
            .file("...Hits/01.mp3", "");
        library.file(
            "Lists/Mix.m3u8",
            &[
                // NFD in the playlist, as macOS writes it
                "../Das Bo/Tu\u{308}rlich.flac",
                // NFC in the playlist
                "../M\u{f6}tley Cr\u{fc}e/Kickstart.mp3",
                // Windows never minded the case
                "..\\The Killermeters\\Twisted Wheel.MP3",
                // converted to FLAC since
                "../Tron/01 - Overture.wav",
                // an exact spelling still wins
                "../Tron/02 - The Grid.wav",
                "../...Hits/01.mp3",
            ]
            .join("\n"),
        );

        let scanned = library.scan();
        let found = playlists(&scanned);
        assert_eq!(found.len(), 1);
        assert_eq!(
            relative_tracks(&library, found[0]),
            vec![
                "Das Bo/T\u{fc}rlich.flac",
                "Mo\u{308}tley Cru\u{308}e/Kickstart.mp3",
                "the killermeters/twisted wheel.mp3",
                "Tron/01 - Overture.flac",
                "Tron/02 - The Grid.wav",
                "...Hits/01.mp3",
            ]
        );
    }

    /// Spelled on disk, a loosely matched ripper playlist still compares equal
    /// to its own Folder's tracks, so it is still dropped.
    #[test]
    fn a_loosely_matched_playlist_of_its_own_folder_is_dropped() {
        let library = TempLibrary::new("playlist-loose-ripper");
        library
            .file("Album/01 - salty dog.mp3", "")
            .file("Album/ALBUM.M3U", "01 - Salty Dog.MP3\r\n");

        assert_eq!(library.source_titles(), vec!["Album"]);
    }

    #[test]
    fn playlist_finds_absolute_paths_from_other_machines_by_their_tail() {
        let library = TempLibrary::new("playlist-foreign");
        library
            .file("Musik/A-Z/U2/Beautiful Day.mp3", "")
            .file("Musik/Mixes/Moves.mp3", "")
            .file("B/Other/03.mp3", "");
        library.file(
            "Musik/Mixes/Mix.m3u",
            &[
                // the library root was D:\ on the machine that wrote it
                "D:\\Musik\\A-Z\\U2\\Beautiful Day.mp3",
                // ripped to a folder that has since moved next to the playlist
                "C:\\Users\\Dad\\Desktop\\2010 - Together\\Moves.mp3",
                "file:///D:/Musik/A-Z/U2/Beautiful%20Day.mp3",
                "/Volumes/Old Disk/B/Other/03.mp3",
                // a tail that isn't in the library is still not found
                "D:\\Elsewhere\\Gone.mp3",
            ]
            .join("\r\n"),
        );

        let scanned = library.scan();
        assert_eq!(
            relative_tracks(&library, playlists(&scanned)[0]),
            vec![
                "Musik/A-Z/U2/Beautiful Day.mp3",
                "Musik/Mixes/Moves.mp3",
                "Musik/A-Z/U2/Beautiful Day.mp3",
                "B/Other/03.mp3",
            ]
        );
    }

    #[test]
    fn a_playlist_without_playable_entries_is_dropped() {
        let library = TempLibrary::new("playlist-empty");
        library
            .file("Album/01.mp3", "")
            .file("Empty.m3u", "#EXTM3U\n")
            .file("Broken.m3u8", "gone.mp3\nhttp://example.com/a\n");

        assert_eq!(library.source_titles(), vec!["Album"]);
    }

    /// Rippers put an m3u of the folder's own tracks next to them. Keeping
    /// those would list every Folder twice.
    #[test]
    fn a_playlist_of_only_its_own_folder_is_dropped() {
        let library = TempLibrary::new("playlist-ripper");
        library
            .file("Album/01.mp3", "")
            .file("Album/02.mp3", "")
            .file("Album/Album.m3u", "01.mp3\n02.mp3\n")
            .file("Album/Half.m3u", "02.mp3\n")
            .file("Other/01.mp3", "")
            .file("Album/Mixed.m3u", "01.mp3\n../Other/01.mp3\n");

        let scanned = library.scan();
        let titles: Vec<String> = playlists(&scanned)
            .iter()
            .map(|playlist| playlist.title.clone())
            .collect();
        assert_eq!(titles, vec![title(&["Album", "Mixed"])]);
    }

    #[test]
    fn playlist_extensions_match_case_insensitively() {
        let library = TempLibrary::new("playlist-extensions");
        library
            .file("Album/01.mp3", "")
            .file("One.M3U", "Album/01.mp3")
            .file("Two.M3u8", "Album/01.mp3")
            .file("Three.pls", "Album/01.mp3");

        let scanned = library.scan();
        assert_eq!(playlists(&scanned).len(), 2);
    }

    #[test]
    fn m3u_files_fall_back_to_latin1() {
        let library = TempLibrary::new("playlist-latin1");
        library.file("Café/01.mp3", "");
        // "Café/01.mp3" in Latin-1: é is the single byte 0xE9
        library.bytes("Old.m3u", b"Caf\xE9/01.mp3\n");
        // and a UTF-8 file with a byte order mark
        library.bytes("New.m3u8", "\u{FEFF}Café/01.mp3\n".as_bytes());

        let scanned = library.scan();
        for playlist in playlists(&scanned) {
            assert_eq!(relative_tracks(&library, playlist), vec!["Café/01.mp3"]);
        }
        assert_eq!(playlists(&scanned).len(), 2);
    }

    #[test]
    fn playlist_cover_is_the_first_track_that_has_one() {
        let library = TempLibrary::new("playlist-cover");
        library.file("Plain/01.mp3", "");
        write_mp3_with_cover(&library, "Covered/01.mp3");
        library.file("Mix.m3u", "Plain/01.mp3\nCovered/01.mp3\n");

        let scanned = library.scan();
        assert_eq!(
            playlists(&scanned)[0].cover_source,
            Some(library.path.join("Covered/01.mp3"))
        );
    }

    #[test]
    fn a_folder_sorts_before_a_playlist_of_the_same_name() {
        let library = TempLibrary::new("playlist-same-name");
        library
            .file("Mixes/Summer/01.mp3", "")
            .file("Other/01.mp3", "")
            .file("Mixes/Summer.m3u", "../Other/01.mp3\n");

        let scanned = library.scan();
        let kinds: Vec<(String, SourceKind)> = scanned
            .sources
            .iter()
            .map(|source| (source.title.clone(), source.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (title(&["Mixes", "Summer"]), SourceKind::Folder),
                (title(&["Mixes", "Summer"]), SourceKind::Playlist),
                ("Other".to_string(), SourceKind::Folder),
            ]
        );
    }

    #[test]
    fn find_track_looks_in_folders_only() {
        let library = TempLibrary::new("find-track-folders");
        library
            .file("Mixes/Summer/01.mp3", "")
            .file("Mixes/Summer.m3u", "Summer/01.mp3\n../Other/01.mp3\n")
            .file("Other/01.mp3", "");

        let scanned = library.scan();
        let (source, _) = scanned
            .find_track(&library.path.join("Other/01.mp3"), None)
            .unwrap();
        assert_eq!(source.kind, SourceKind::Folder);
        assert_eq!(source.title, "Other");
    }

    /// While a Playlist plays, "now playing" names it rather than the Folder
    /// the track happens to live in.
    #[test]
    fn find_track_prefers_the_active_source() {
        let library = TempLibrary::new("find-track-active");
        library
            .file("A/01.mp3", "")
            .file("B/01.mp3", "")
            .file("Mix.m3u", "A/01.mp3\n");

        let scanned = library.scan();
        let mix = SourceId { kind: SourceKind::Playlist, title: "Mix".to_string() };

        let (source, _) = scanned
            .find_track(&library.path.join("A/01.mp3"), Some(&mix))
            .unwrap();
        assert_eq!(source.kind, SourceKind::Playlist);

        // a track the Playlist doesn't hold falls back to its Folder
        let (source, _) = scanned
            .find_track(&library.path.join("B/01.mp3"), Some(&mix))
            .unwrap();
        assert_eq!((source.kind, source.title.as_str()), (SourceKind::Folder, "B"));
    }

    #[test]
    fn filter_finds_playlists_by_title() {
        let library = TempLibrary::new("playlist-filter");
        library
            .file("Album/01.mp3", "")
            .file("Road trip.m3u", "Album/01.mp3\n");

        let scanned = library.scan();
        let matching: Vec<&String> = scanned
            .sources
            .iter()
            .filter(|source| source.matches_filter("road"))
            .map(|source| &source.title)
            .collect();
        assert_eq!(matching, vec!["Road trip"]);
    }

    #[test]
    fn finds_every_track_by_its_relative_path() {
        let library = TempLibrary::new("relative-path");
        library
            .file("root.mp3", "")
            .file("Artist/Album/01 #1 100%?.mp3", "")
            .file("Artist/Sigur Rós/01.flac", "");

        let scanned = library.scan();
        for source in &scanned.sources {
            for track in &source.tracks {
                let relative = scanned.relative_track_path(track);
                assert!(!relative.starts_with('/'), "{}", relative);
                let found = scanned.find_track_by_relative_path(&relative).unwrap();
                assert_eq!(found.filename, track.filename);
            }
        }
    }

    /// The path comes from the network, so nothing but a listed track may be
    /// reachable through it.
    #[test]
    fn finds_nothing_outside_the_listed_tracks() {
        let library = TempLibrary::new("relative-path-outside");
        library
            .file("Music/Album/01.mp3", "")
            .file("Music/Album/cover.jpg", "")
            .file("Music/Album/.hidden.mp3", "")
            .file("secret.mp3", "");

        let root = library.path.join("Music");
        let scanned = Library::new(root.to_str().unwrap().to_string());
        assert!(scanned.find_track_by_relative_path("Album/01.mp3").is_some());

        let secret = library.path.join("secret.mp3");
        for path in [
            "",
            "/",
            "Album",
            "Album/cover.jpg",
            "Album/.hidden.mp3",
            "../secret.mp3",
            "Album/../../secret.mp3",
            secret.to_str().unwrap(),
        ] {
            assert!(scanned.find_track_by_relative_path(path).is_none(), "{}", path);
        }
    }

    #[test]
    fn finds_a_playlists_track_before_its_folder_is_scanned() {
        let library = TempLibrary::new("relative-path-scanning");
        library
            .file("A/01.mp3", "")
            .file("Mix.m3u", "A/01.mp3\n");

        let mut scanned = library.scan();
        scanned.sources.retain(|source| source.kind == SourceKind::Playlist);
        assert!(scanned.find_track_by_relative_path("A/01.mp3").is_some());
    }

    #[test]
    fn only_a_scanned_library_is_complete() {
        let library = TempLibrary::new("complete");
        assert!(!Library::empty(library.path.to_str().unwrap().to_string()).is_complete);
        assert!(library.scan().is_complete);
    }
}
