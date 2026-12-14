# Miconau (MIDI controlled audio player)

A audio player that is controlled via MIDI note-on events.
On startup, the application will scan your audio library and assign every folder of audio files, and every M3U playlist, to a white key on the keyboard.
You can control the audio with the black keys. Uses mpv under the hood which can play a lot of audio file and stream formats.

## Usage
Make sure mpv is installed and in PATH. Windows is not supported.
Make sure, `error.wav` is in the same folder as the executable `miconau`.

```
cargo run --bin miconau -- --library-folder [PATH_TO_LIBRARY] --streams-folder [PATH_TO_STREAMS] --midi-device-index [MIDI_INPUT_DEVICE_INDEX] --start-octave [START_OCTAVE] --output-device [AUDIO_OUTPUT_DEVICE] --mpv-socket [MPV_SOCKET_PATH]
```
Example: 
```
cargo run --bin miconau -- --library-folder /mnt/usb1/Music --streams-folder ~/.config/miconau --midi-device-index 1 --start-octave 4 --output-device alsa/plughw:CARD=Audio,DEV=0
```

## Streams

Streams are configured separately from the music library. Point
`--streams-folder` at a folder containing a `streams.txt`, and the streams in it
are assigned to the lowest white keys, below the folders. The argument is
optional: without it, the white keys start at the first folder.

`streams.txt` holds one block per stream, separated by blank lines. A block is
the name, the URL, and optionally the file name of a logo:

```
Radio Example
http://example.com/stream.mp3
example.svg

Another Station
http://example.org/live
```

Logos are SVGs in a `logos/` folder next to `streams.txt`, and are shown in the
web UI:

```
~/.config/miconau/
  streams.txt
  logos/
    example.svg
```

## Playlists

`.m3u` and `.m3u8` files anywhere in the library are played as playlists, sorted
in among the folders by their path (without the extension). Entries can be
relative to the playlist file, absolute, or `file://` URLs, with `/` or `\`
between folders. Names don't have to match exactly: case, Unicode normalization
(playlists written on a Mac) and the audio extension may differ, and absolute
paths from another machine (`D:\Musik\Artist\01.mp3`) are found by their tail in
the library or next to the playlist. Only audio files inside the library folder
are played; URLs, missing files and nested playlists are skipped and logged. A
playlist that only lists the tracks of its own folder, like the `Album.m3u` many
rippers write, is skipped, since the folder already plays those.

## List available audio devices

Use mpv to list available audio devices:

```
mpv --audio-device=help
```

## Key bindings

![Key bindings](./assets/keys.jpg)

- All white keys starting from note C in `start-octave`: play stream 1-n, then folders and playlists 1-n
- D#: Stop
- F#: Previous track
- G#: Play/pause
- A#: Next track


