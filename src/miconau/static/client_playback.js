/// How long before the end of a track the next one is loaded.
const PRELOAD_SECONDS = 20;
/// How long playback may wait for data before the server is checked on. A
/// dropped Wi-Fi connection doesn't fail a download, it just stops it.
const STALL_TIMEOUT_MS = 10000;
const PROBE_TIMEOUT_MS = 5000;
/// How far playback may run before the position is saved again.
const SAVE_INTERVAL_SECONDS = 5;

const ITEMS_KEY = 'clientPlaybackItems';
const POSITION_KEY = 'clientPlaybackPosition';

/// Music played by this browser. It lives here entirely: the server lists and
/// sends the tracks but doesn't know what is playing (see ADR 0002).
///
/// Follows the rules of the server's Player, so every button does the same for
/// either output. Like mpv, it holds one list of items and a position in it;
/// the queue is whatever comes after the position.
class ClientPlayback {
  /// `onChange` is called when the state, queue or message changed, and
  /// `onProgress` when only the position within the track did.
  constructor({ onChange, onProgress }) {
    this.onChange = onChange;
    this.onProgress = onProgress;

    /// What plays, in order: tracks `{ path, track_title, track_artist,
    /// source_name }`, or a Stream `{ stream_name, url }`, which is only ever
    /// the first item.
    this.items = [];
    /// Index of the current item, or of the last one when stopped.
    this.position = -1;
    this.mode = 'Stopped';
    /// Why something doesn't play, for the user.
    this.message = '';

    /// Where to start once the current item is loaded, and how long it is
    /// said to be until then. Only used while `isLoaded` is false.
    this.resumeTime = 0;
    this.knownDuration = 0;
    /// Whether `audio` holds the current item. It doesn't after a page
    /// reload or a lost connection, and is then loaded when playback goes on.
    this.isLoaded = false;

    /// Counts what was asked for, so that an answer arriving late can tell
    /// that something else has been started since.
    this.request = 0;
    this.stallTimer = null;
    this.savedTime = 0;

    // Two elements, so the next track can load while the current one plays.
    this.audio = this.createAudio();
    this.nextAudio = this.createAudio();

    this.restore();
    this.connectToOtherTabs();
    window.addEventListener('pagehide', () => this.savePosition());
  }

  // What is playing

  get current() {
    return this.mode === 'Stopped' ? null : this.items[this.position];
  }

  get queue() {
    return this.items.slice(this.position + 1);
  }

  /// In the shape the server sends its own state.
  get state() {
    const item = this.current;
    if (!item) return { mode: 'Stopped', source_info: null };
    return {
      mode: this.mode,
      source_info: item.url
        ? { Stream: { stream_name: item.stream_name } }
        : {
          Track: {
            track_title: item.track_title,
            artist: item.track_artist,
            source_name: item.source_name,
          },
        },
    };
  }

  /// Position and length of the current track in seconds, or null if there
  /// is nothing to seek in.
  get progress() {
    const item = this.current;
    if (!item || item.url) return null;
    const isKnown = this.isLoaded && Number.isFinite(this.audio.duration);
    return {
      time: isKnown ? this.audio.currentTime : this.resumeTime,
      duration: isKnown ? this.audio.duration : this.knownDuration,
    };
  }

  // Controls

  playStream(stream) {
    this.request++;
    this.message = '';
    this.items = [{ stream_name: stream.name, url: stream.url }];
    this.saveItems();
    this.start(0);
  }

  async playSource(source) {
    const tracks = await this.fetchTracks(source);
    if (!tracks) return;
    this.items = tracks;
    this.saveItems();
    this.start(0);
  }

  async playSourceTrack(source, trackIndex) {
    const tracks = await this.fetchTracks(source);
    if (!tracks) return;
    this.items = tracks.slice(trackIndex, trackIndex + 1);
    this.saveItems();
    this.start(0);
  }

  playPause() {
    this.message = '';
    if (this.mode === 'Playing') {
      this.pause();
    } else if (this.mode === 'Paused') {
      this.resume();
    } else {
      this.next();
    }
  }

  pause() {
    if (this.mode !== 'Playing') return;
    this.mode = 'Paused';
    this.audio.pause();
    clearTimeout(this.stallTimer);
    this.savePosition();
    this.onChange();
  }

  stop() {
    this.request++;
    this.message = '';
    this.finish();
  }

  next() {
    this.message = '';
    if (this.position + 1 < this.items.length) {
      this.start(this.position + 1);
    } else {
      // Like mpv, which ignores this on the last track and plays on.
      this.onChange();
    }
  }

  previous() {
    this.message = '';
    if (this.mode === 'Stopped' || this.position <= 0) return;
    this.start(this.position - 1);
  }

  seek(time) {
    if (!this.progress) return;
    if (this.isLoaded) {
      this.audio.currentTime = time;
    } else {
      this.resumeTime = time;
    }
    this.savePosition();
    this.onProgress();
  }

  async addToQueue(source, trackIndex) {
    // Not `fetchTracks`: adding a track must not cancel what is starting.
    const tracks = await this.requestTracks(source);
    const track = tracks && tracks[trackIndex];
    if (!track) return;
    this.items.push(track);
    this.saveItems();
    this.onChange();
  }

  removeFromQueue(index) {
    this.items.splice(this.position + 1 + index, 1);
    this.saveItems();
    this.onChange();
  }

  clearQueue() {
    this.items.length = this.position + 1;
    this.saveItems();
    this.onChange();
  }

  // Tracks of a source

  /// The tracks to play next, or null if something else was started meanwhile.
  async fetchTracks(source) {
    const request = ++this.request;
    this.message = '';
    const tracks = await this.requestTracks(source);
    if (request !== this.request || !tracks || tracks.length === 0) return null;
    return tracks;
  }

  async requestTracks(source) {
    try {
      const response = await fetch(`/api/source/${source.index}/tracks`);
      if (!response.ok) throw new Error(`Status ${response.status}`);
      const tracks = await response.json();
      return tracks.map(track => ({
        path: track.path,
        track_title: track.title,
        track_artist: track.artist,
        source_name: source.name,
      }));
    } catch (error) {
      console.error('Error loading tracks:', error);
      this.message = `Could not load ${source.name}`;
      this.onChange();
      return null;
    }
  }

  // Playing

  createAudio() {
    const audio = new Audio();
    audio.preload = 'auto';
    // Events of the element that only preloads, or of one that was just
    // replaced, say nothing about the current track.
    const on = (name, handler) => audio.addEventListener(name, () => {
      if (audio === this.audio && this.isLoaded) handler();
    });
    on('ended', () => this.onEnded());
    on('error', () => this.onError());
    on('timeupdate', () => this.onTimeUpdate());
    on('durationchange', () => this.onProgress());
    on('waiting', () => this.watchForStall());
    on('playing', () => clearTimeout(this.stallTimer));
    // The browser can pause and resume by itself: headphones are unplugged,
    // a call comes in, or its own media controls are used.
    on('pause', () => {
      if (audio.paused && !audio.ended && !audio.error) this.pause();
    });
    on('play', () => {
      if (!audio.paused && this.mode === 'Paused') this.markPlaying();
    });
    return audio;
  }

  itemUrl(item) {
    return item.url || `/api/track?path=${encodeURIComponent(item.path)}`;
  }

  /// Empties an element, which also ends its download.
  unload(audio) {
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
    audio.itemUrl = null;
  }

  /// Starts the item at `position` from its beginning.
  start(position) {
    this.request++;
    this.position = position;
    this.resumeTime = 0;
    this.knownDuration = 0;
    this.isLoaded = false;

    const url = this.itemUrl(this.items[position]);
    if (this.nextAudio.itemUrl === url && !this.nextAudio.error) {
      [this.audio, this.nextAudio] = [this.nextAudio, this.audio];
      this.isLoaded = true;
    }
    this.unload(this.nextAudio);
    this.resume();
    this.savePosition();
  }

  /// Plays the current item, loading it first if necessary.
  async resume() {
    const audio = this.audio;
    if (!this.isLoaded) {
      const url = this.itemUrl(this.items[this.position]);
      audio.src = url;
      audio.itemUrl = url;
      if (this.resumeTime > 0) audio.currentTime = this.resumeTime;
      this.isLoaded = true;
    }
    this.markPlaying();

    const request = this.request;
    try {
      await audio.play();
    } catch (error) {
      // A failed load is handled by the error event, and a play() that was
      // interrupted by a pause or the next track is nothing to handle.
      if (error.name === 'NotAllowedError' && request === this.request) this.pause();
    }
  }

  markPlaying() {
    this.mode = 'Playing';
    this.claimPlayback();
    this.onChange();
  }

  /// Nothing plays any more, but the queue stays.
  finish() {
    this.mode = 'Stopped';
    this.isLoaded = false;
    this.resumeTime = 0;
    clearTimeout(this.stallTimer);
    this.unload(this.audio);
    this.unload(this.nextAudio);
    this.savePosition();
    this.onChange();
  }

  onEnded() {
    if (this.position + 1 < this.items.length) {
      this.start(this.position + 1);
    } else {
      this.finish();
    }
  }

  onTimeUpdate() {
    const { currentTime, duration } = this.audio;
    if (duration - currentTime < PRELOAD_SECONDS) this.preloadNext();
    if (Math.abs(currentTime - this.savedTime) >= SAVE_INTERVAL_SECONDS) this.savePosition();
    this.onProgress();
  }

  preloadNext() {
    const next = this.items[this.position + 1];
    if (!next) return;
    const url = this.itemUrl(next);
    if (this.nextAudio.itemUrl === url) return;
    this.nextAudio.src = url;
    this.nextAudio.itemUrl = url;
  }

  // When it doesn't play

  async onError() {
    const item = this.current;
    if (!item) return;
    const { error } = this.audio;
    console.error('Error playing', this.itemUrl(item), error);
    clearTimeout(this.stallTimer);

    if (item.url) {
      this.finish();
      this.message = `${item.stream_name} can't be played on this device`;
      this.onChange();
      return;
    }
    if (error?.code === MediaError.MEDIA_ERR_NETWORK) {
      this.loseConnection();
      return;
    }

    // The browser reports an unreachable server, a missing track and a format
    // it can't decode all the same, so ask the server which one it is.
    const request = this.request;
    const status = await this.probe(item);
    if (request !== this.request || item !== this.current) return;
    if (status === 'unreachable') {
      this.loseConnection();
      return;
    }
    // Paused while the server was asked: the next track must not start now.
    // Playing on loads this one again, and then skips it.
    if (this.mode === 'Paused') {
      this.isLoaded = false;
      return;
    }

    const message = status === 'missing'
      ? `Skipped ${item.track_title}: it is no longer in the library`
      : `Skipped ${item.track_title}: it can't be played on this device`;
    this.onEnded();
    this.message = message;
    this.onChange();
  }

  /// Whether the server can send a track: 'available', 'missing', or
  /// 'unreachable' if it doesn't answer or has not scanned its library yet.
  async probe(item) {
    try {
      const response = await fetch(this.itemUrl(item), {
        method: 'HEAD',
        signal: AbortSignal.timeout(PROBE_TIMEOUT_MS),
      });
      if (response.ok) return 'available';
      return response.status === 404 ? 'missing' : 'unreachable';
    } catch {
      return 'unreachable';
    }
  }

  watchForStall() {
    clearTimeout(this.stallTimer);
    const item = this.current;
    if (!item || item.url) return;
    this.stallTimer = setTimeout(async () => {
      const request = this.request;
      const status = await this.probe(item);
      const isWaiting = this.mode === 'Playing'
        && this.audio.readyState < HTMLMediaElement.HAVE_FUTURE_DATA;
      if (request !== this.request || !isWaiting) return;
      if (status === 'unreachable') {
        this.loseConnection();
      } else {
        this.watchForStall();
      }
    }, STALL_TIMEOUT_MS);
  }

  /// Pauses where it is. Skipping instead would run through the whole queue,
  /// since no other track can be loaded either.
  loseConnection() {
    const { time, duration } = this.progress;
    this.resumeTime = time;
    this.knownDuration = duration;
    this.isLoaded = false;
    this.unload(this.audio);
    this.unload(this.nextAudio);
    clearTimeout(this.stallTimer);
    this.mode = 'Paused';
    this.message = 'The server can\'t be reached. Press play to try again.';
    this.savePosition();
    this.onChange();
  }

  // Surviving a reload

  restore() {
    try {
      const items = JSON.parse(localStorage.getItem(ITEMS_KEY));
      const saved = JSON.parse(localStorage.getItem(POSITION_KEY));
      if (!Array.isArray(items) || !saved || saved.position >= items.length) return;
      this.items = items;
      this.position = saved.position;
      this.resumeTime = saved.time;
      this.knownDuration = saved.duration;
      // Never playing: browsers don't let a page start audio by itself.
      this.mode = saved.mode === 'Stopped' ? 'Stopped' : 'Paused';
    } catch (error) {
      console.error('Error restoring playback:', error);
    }
  }

  save(key, value) {
    if (!this.ownsSavedPlayback) return;
    try {
      localStorage.setItem(key, JSON.stringify(value));
    } catch (error) {
      console.error('Error saving playback:', error);
    }
  }

  /// Kept apart from the position, which changes all the time while the items
  /// can be thousands of tracks.
  saveItems() {
    this.save(ITEMS_KEY, this.items);
    this.savePosition();
  }

  savePosition() {
    const { time, duration } = this.progress || { time: 0, duration: 0 };
    this.savedTime = time;
    this.save(POSITION_KEY, { position: this.position, mode: this.mode, time, duration });
  }

  // Other tabs of this browser

  /// Only one tab plays at a time, and what is saved is the playback of the
  /// tab that played last.
  connectToOtherTabs() {
    this.ownsSavedPlayback = true;
    this.hasPlayed = false;
    this.tabs = new BroadcastChannel('miconau-client-playback');
    this.tabs.onmessage = ({ data }) => {
      if (data === 'claim') {
        this.ownsSavedPlayback = false;
        this.pause();
      } else if (data === 'hello' && this.hasPlayed && this.ownsSavedPlayback) {
        this.tabs.postMessage('claim');
      }
    };
    this.tabs.postMessage('hello');
  }

  claimPlayback() {
    this.hasPlayed = true;
    this.tabs.postMessage('claim');
    if (!this.ownsSavedPlayback) {
      this.ownsSavedPlayback = true;
      this.saveItems();
    }
  }
}
