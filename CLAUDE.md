# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

A MIDI-controlled audio player: white keys play folders, M3U playlists and streams, black keys are transport controls. mpv does the actual playback, driven over its JSON IPC socket. An optional web UI exposes the same controls plus a queue and folder upload, and can play the library in the browser itself instead. Vocabulary (Folder, Playlist, Source, …) is in `GLOSSARY.md`; ADRs in `docs/adr/`. Linux/macOS only (Windows unsupported).

## Commands

```bash
cargo build
cargo test                                   # 68 unit tests, all inline #[cfg(test)] modules
cargo test library::tests::skips_hidden_files_and_folders   # single test
cargo test library::                         # one module's tests
cargo run --bin miconau -- --library-folder <lib> --start-octave 4 \
    --address 127.0.0.1:8899 --mpv-socket /tmp/mic-test.sock \
    --streams-folder <streams>   # optional
```

`mpv` must be on PATH. No MIDI device is needed to run: the main thread parks and the web UI still works. `--mpv-socket` must be a **short** path — a long one (e.g. inside a scratchpad dir) panics with `ConnectError("path must be shorter than SUN_LEN")`.

Generate a test library with tagged files:
```bash
ffmpeg -f lavfi -i "anullsrc=r=44100:cl=mono" -t 1 -metadata artist=X -metadata title=Y out.mp3
```

## Architecture

Everything hangs off one `Arc<Mutex<Player>>` shared by four concurrent parts:

- **main thread** (`main.rs`) — blocking `mpsc` loop receiving `MainThreadEvent::MIDIEvent`, dispatched through `utils::handle_midi_key_press`.
- **MIDI callback** (`midi_listener/`) — midir thread, forwards note-on messages into the channel.
- **library scan** (`spawn_library_scan` in `main.rs`) — a plain OS thread, not a tokio task, because the scan is long and fully blocking. Calls `library::scan_sources` with a callback that takes the lock per source and inserts it via `Library::insert_source`, so the library is progressively playable while scanning. Notifications to the web UI are coalesced to one every `SCAN_NOTIFY_INTERVAL`.
- **mpv event listener** (`spawn_mpv_event_listener` in `player/`) — second mpv IPC connection on its own thread; on `StartFile` it calls `Player::on_track_started`, on `Idle` (mpv's playlist played out, stream dropped, stop) `Player::on_idle`; both spin on `try_lock`. `on_idle` re-checks mpv's `idle-active` before showing Stopped, because a stop's `Idle` can be handled after the next key has already loaded a file.
- **axum server** (`web.rs`) — tokio tasks, `/api/*` routes plus static files.

The player never blocks the lock on disk I/O. Anything that reads files while serving (cover art, upload rescan) clones the path out of the library, drops the lock, and does the read in `spawn_blocking`.

### Key invariants

**Source indices.** White keys map to a single flat index space: streams first, then `Library::sources` (`utils::resolve_source`). Streams are loaded *before* the scan starts so source keys don't shift as sources arrive. They come from `--streams-folder`, which is optional and unrelated to the library folder — `Library::new` deliberately leaves `streams` empty, so anything replacing a library wholesale (the upload rescan in `web.rs`) has to carry the streams across itself. These counts are `usize` deliberately — a `u8` truncated libraries over 255 sources; there's a regression test for it.

**Source index stability.** `GET /api/sources?filter=` numbers sources *before* filtering, so an index always addresses the same source regardless of the filter. Filtering runs server-side because the track titles it searches are only fetched into the browser one source at a time.

**mpv is never handed a folder or an M3U file.** `play_source` loads the first track with `Replace` and appends the rest one by one, so mpv's playlist is exactly the library's tracks. Handed the folder instead, mpv enumerates it itself (`--directory-filter-types` defaults to video,audio,image,archive,playlist) and plays everything the scan filtered out — the `cover.jpg` in every album folder included — while `queue` still mirrors only the scanned tracks. The same goes for a Playlist: its resolved tracks are loaded one by one, never the `.m3u` itself.

**Queue vs. mpv playlist.** `Player::queue` is a UI mirror of what mpv has appended after the current position; `remove_from_queue`/`clear_queue` translate queue indices to mpv playlist indices via `playlist-pos + 1 + i`. `on_track_started` decides direction by comparing mpv's `path` property against the head of the queue rather than by position — going back and playing on are indistinguishable from position alone.

**Folder identity.** A Folder is a *folder that directly contains audio files*; its title is the path relative to the library root (`Artist/Album`), which is what makes `Library::find_track` a folder lookup rather than a full scan (it only ever matches `SourceKind::Folder`, since a Playlist can share a Folder's title). Only `.mp3`, `.flac`, `.wav`, `.ogg`, `.oga` and `.opus`, case-insensitive; dotfiles and Windows `$RECYCLE.BIN` folders skipped. A dotfile is a dot followed by a letter or `_` (`.DS_Store`, `._01.mp3`): titles like `...Hits` or `.38 Special` are not hidden. (The upload form in the web UI is separately FLAC-only, hardcoded in `static/index.html` and `static/script.js`.)

**Playlist identity.** A Playlist is an `.m3u`/`.m3u8` file (case-insensitive) found by the same scan; its title is its relative path without the extension, and on a title tie the Folder sorts first. `read_playlist` keeps an entry only if it resolves (relative to the M3U, `\` as separator, `file://` decoded) to an existing audio file *inside the library* and outside skipped folders — the download endpoint serves any listed track, so this boundary is a security check, not a nicety. URLs and nested playlists are skipped. Matching is loose where M3U files from other machines need it (`locate`): a component that isn't spelled exactly is matched by `name_key` (NFC, lowercased) against the folder listing, the file may have another audio extension, and an absolute path that doesn't lead into the library is tried by its tail against the library root and the playlist's folder (`D:\Musik\A\01.mp3` → `Musik/A/01.mp3`). The match always returns the disk's spelling, so it compares equal to the Folder's paths; that is why it reads listings instead of asking the file system, which on macOS says yes to the wrong case. A Playlist with nothing left, or whose entries are all tracks of its own folder (rippers' `Album.m3u`), is dropped. `#EXTINF` is ignored; non-UTF-8 files are read as Latin-1. Its tracks are read with `read_track` again, so they show up progressively like Folders.

**Active source.** A track can be in a Folder and any number of Playlists, so its path can't say what is playing. `Player::active_source` (a `SourceId`: kind + title, since indices shift during a scan) is set by `play_source`/`play_source_track` and cleared by streams, stop, the error sound and `on_idle`; `source_info_for_file` passes it to `find_track` as the preferred source.

**Format and bitrate.** `read_track` takes the format from lofty's `file_type()` (the contents, not the extension, so `.ogg`/`.oga` show their real codec) and records a bitrate only for lossy formats. A source row shows every format it contains and an average bitrate only when all its tracks are lossy with a known bitrate.

**Track paths.** Source and track indices shift while a scan runs and after an upload, so client playback, whose queue outlives both, refers to a track by its path relative to the library (`TrackInfo::path`, served by `GET /api/track?path=`). `Library::find_track_by_relative_path` only finds tracks the scan listed, which is what keeps the endpoint inside the library. A track that isn't found is a 503 rather than a 404 until `Library::is_complete`: clients skip a missing track, so a 404 during the scan after a restart would make them skip through their whole queue. Anything that fills a `Library` has to set `is_complete`.

**Cover art.** The scan records only `has_cover_art` and a `cover_source` path — never the image bytes, which would be gigabytes for a large library. `read_cover_art` re-reads the file when a cover is actually served.

**mpv stdout must keep being drained** (`player/mpv_process.rs`). Dropping the reader after startup closes the pipe; mpv (started with `-v`) writes more, gets SIGPIPE, and dies mid-IPC-handshake surfacing as `ConnectionReset`. A thread reads it for the process lifetime.

### Path resolution quirk

`assets/error.wav` and `src/miconau/static/` are located by popping three components off `current_exe()`, i.e. they assume the binary sits at `target/<profile>/miconau` inside the repo. Running the binary from anywhere else breaks the error sound and the web UI's static files.

## Frontend

`src/miconau/static/` — vanilla JS, no build step, served directly from the source tree with caching disabled. State arrives over SSE at `/api/notifications` (`playerState`, `libraryUpdated`, `queueUpdated`); everything else is fetch against `/api`. `libraryUpdated` triggers a full source reload, so `updateSourceIndex` re-points already-expanded rows instead of collapsing them. Rows are keyed by `kind:name` (`sourceKey`), because a Folder and a Playlist can share a name.

The Output switch decides what `playback()` returns: `serverPlayback` (`script.js`, every control is a request) or `clientPlayback` (`client_playback.js`, plays in the browser). Both have the same methods, and all controls and rendering go through `playback()`. MIDI only ever reaches server playback.

`ClientPlayback` follows `Player`'s rules, so a button does the same for either output; change both together. What isn't obvious about it:

- It is private to the browser (ADR 0002) and never reports to the server. Items and position are saved in `localStorage` and restored paused; a `BroadcastChannel` keeps it to one playing tab, and only the tab that played last saves.
- There are two `<audio>` elements, swapped on each track so the next one can preload. Events are ignored unless they come from the current element while `isLoaded`.
- A browser reports an unreachable server, a missing track and an undecodable one with the same error, so `onError` asks the server with a HEAD request: skip the track, or pause and keep the place. A dropped connection often raises no error at all, which is what `watchForStall` is for.
- Files are sent as they are, without transcoding. Chrome on Android and desktop is what it is tested for; Safari on iOS may not start the next track while the screen is locked.

## Streams folder conventions

`--streams-folder` (optional; nothing is read from the library folder):

- `streams.txt`: blocks separated by blank lines, each `name` / `url` / optional `logo.svg` filename on its own line.
- `logos/` alongside it holds the SVGs referenced by `streams.txt`. A missing logo file is logged and leaves the stream itself intact.
