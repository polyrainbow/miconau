# "Playlist" means an M3U file; a folder of tracks is a Folder

Until M3U support, a folder of tracks was called a Playlist in the code, the API and the UI, and an album in the README. Once M3U files could be played too, one word had to cover two things, and they behave differently: a folder's tracks all live in that folder, while an M3U's tracks can come from anywhere in the library. So "Playlist" now means only an M3U/M3U8 file, a folder that directly contains tracks is a **Folder**, and **Source** (already the code's word for whatever a white key plays) covers Streams, Folders and Playlists. The API moved with the words (`/api/playlists` became `/api/sources`, `playlist_name` became `source_name`); the web UI in this repo is its only client.

## Considered Options

- **Keep "Playlist" as the umbrella, with "Folder playlist" and "M3U playlist" as its kinds.** No API churn, but "playlist" stays ambiguous in every conversation and every log line.
- **Call folders "Album".** Matches the old README, but plenty of folders are not albums ("Singles", "Live recordings").
