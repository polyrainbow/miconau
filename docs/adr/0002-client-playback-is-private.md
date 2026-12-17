# Client playback is private to the client

Clients can play the library on themselves instead of on the server. Such a playback lives entirely in the browser: its queue, position and play/pause state are kept there, and the server only hands out the library listing and the original files. The server therefore can't show or control what a client plays, and MIDI keys only ever act on server playback. We chose this because every client is meant to play independently, and it leaves the one shared `Player` and its mpv queue untouched.

## Considered Options

- **Sessions tracked by the server, as in Spotify Connect.** Any client could see and control any other, and a queue would follow the user between devices. It needs client identities, state sync and handling of clients that vanish, for something nobody asked for.

## Consequences

- A client's queue can outlive a scan or an upload, which shift source indices, so clients refer to tracks by their path relative to the library rather than by index.
