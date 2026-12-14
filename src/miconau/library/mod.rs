use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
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

/// Walks `dir` and all of its subfolders, handing every folder that directly
/// contains audio files to `on_source` as a Folder.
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
    let mut subfolders: Vec<PathBuf> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let filename = entry.file_name().to_string_lossy().to_string();
        if filename.starts_with(".") {
            continue;
        }

        // Windows trash folders, found on drives that were used on Windows.
        // Spelled `$RECYCLE.BIN` or `$Recycle.Bin` depending on the drive.
        if filename.to_uppercase().contains("$RECYCLE.BIN") {
            continue;
        }

        if path.is_dir() {
            subfolders.push(path);
            continue;
        }

        let is_audio_file = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| allowed_extensions.contains(&extension.to_lowercase().as_str()))
            .unwrap_or(false);

        if is_audio_file {
            tracks.push(read_track(path));
            progress.tracks += 1;
            progress.heartbeat(dir);
        }
    }

    if !tracks.is_empty() {
        tracks.sort_by_key(|a| a.filename.clone());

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
        };

        println!("Folder found: {} ({} tracks)", folder.title, folder.tracks.len());
        progress.sources += 1;
        on_source(folder);
    }

    subfolders.sort();
    for subfolder in subfolders {
        scan_folder(&subfolder, root, allowed_extensions, on_source, progress);
    }
}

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
        "Scan finished in {}: {} sources, {} tracks in {} folders.",
        format_duration(progress.started.elapsed()),
        progress.sources,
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
fn source_sort_key(title: &str) -> String {
    title.to_lowercase()
}

/// A Source that comes from the library rather than from the streams file.
pub struct LibrarySource {
    pub title: String,
    pub tracks: Vec<Track>,
    /// The audio file whose embedded cover represents this source, if any.
    /// Holding the path instead of the image keeps a large library's covers
    /// out of memory.
    pub cover_source: Option<PathBuf>,
}

impl LibrarySource {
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
    /// The Folders, sorted by title. Streams are Sources too, but they come
    /// from outside the library and are kept apart in `streams`.
    pub sources: Vec<LibrarySource>,
    pub streams: Vec<Stream>,
}

impl Library {
    /// An unscanned library, used while the real scan runs in the background.
    pub fn empty(library_folder: String) -> Library {
        Library {
            folder: library_folder,
            sources: Vec::new(),
            streams: Vec::new(),
        }
    }

    /// Inserts a source at its sorted position, so the library stays ordered
    /// even while a background scan is still adding to it.
    pub fn insert_source(&mut self, source: LibrarySource) {
        let key = source_sort_key(&source.title);
        let position = self
            .sources
            .partition_point(|existing| source_sort_key(&existing.title) <= key);
        self.sources.insert(position, source);
    }

    /// Finds the source and track a file belongs to. Tracks are grouped by
    /// the folder they live in, so the file's own path says which source to
    /// look in and no scan of the whole library is needed.
    pub fn find_track(&self, file_path: &Path) -> Option<(&LibrarySource, &Track)> {
        let folder = file_path.parent()?;
        let title = folder_title(folder, Path::new(&self.folder));
        let source = self.sources.iter().find(|source| source.title == title)?;
        let track = source.tracks.iter().find(|track| track.filename == file_path)?;
        Some((source, track))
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
            .find_track(&library.path.join("Artist/Album/02.mp3"))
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
            .find_track(&library.path.join("01.mp3"))
            .expect("track should be found");
        assert_eq!(source.title, library.name());
    }

    #[test]
    fn finds_no_track_for_files_outside_the_library() {
        let library = TempLibrary::new("find-nothing");
        library.file("Album/01.mp3", "");
        let scanned = library.scan();

        // a stream, and a file in a folder the library does know
        assert!(scanned.find_track(Path::new("http://example.com/stream")).is_none());
        assert!(scanned.find_track(&library.path.join("Album/99.mp3")).is_none());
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
}

