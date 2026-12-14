# Miconau

A MIDI-controlled audio player: white keys start music from the library or a radio stream, black keys control playback.

## Language

**Library**:
The music folder miconau scans, together with everything found in it.

**Track**:
A single audio file in the library.
_Avoid_: Song, file

**Folder**:
A folder in the library that directly contains tracks, named by its path relative to the library root (e.g. `Artist/Album`). A folder that only holds other folders is not a Folder.
_Avoid_: Album, playlist

**Playlist**:
An M3U or M3U8 file in the library that lists tracks, wherever in the library those tracks live.
_Avoid_: M3U, list

**Stream**:
An internet radio station, configured outside the library, that plays from a URL rather than from tracks.
_Avoid_: Radio, station

**Source**:
Anything a white key can start: a Stream, a Folder or a Playlist.
_Avoid_: Collection, tracklist, album

**Active source**:
The Folder or Playlist that was last started, and the one "now playing" names. There is none while a Stream plays or after a stop.
