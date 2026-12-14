async function loadStreams() {
  try {
    const response = await fetch('/api/streams');
    const streams = await response.json();
    const streamsContainer = document.getElementById('streams');
    streamsContainer.innerHTML = streams.map(stream => `
            <button class="stream-item" 
                 onclick="playStream(${stream.index})"
                 data-name="${stream.name}">
                 ${stream.logo_svg
        ? `<img src="/api/stream-logo/${stream.name}" alt="${stream.name} icon" class="stream-icon">`
        : ''
      }
                <span class="stream-title">${stream.name}</span>
            </button>
        `).join('');
  } catch (error) {
    console.error('Error loading streams:', error);
  }
}

let filterTimeout;

/// Reloads the list a moment after the last keystroke, so typing a word does
/// not fire a request per letter.
function filterSources() {
  clearTimeout(filterTimeout);
  filterTimeout = setTimeout(loadSources, 200);
}

/// The rows currently on screen, by `sourceKey`. Reusing them instead of
/// rebuilding the list keeps expanded sources open, their tracks loaded and
/// their covers displayed while a scan keeps filling the library.
const sourceRows = new Map();

/// Identifies a row across reloads. The name alone is not enough: a Folder
/// and a Playlist can share one (`Mixes/Summer/` and `Mixes/Summer.m3u8`).
function sourceKey(source) {
  return `${source.kind}:${source.name}`;
}

/// Builds the row for a source. The row keeps its source index in
/// `row.sourceIndex` and every handler reads it from there, because a scan
/// inserts sources in sorted order and so shifts the indices of the rows
/// already on screen.
function createSourceRow(source) {
  // Wrapper div for the source row
  const sourceWrapper = document.createElement('div');
  sourceWrapper.className = 'source';
  sourceWrapper.sourceIndex = source.index;

  // Details element for expandable tracks
  const details = document.createElement('details');
  details.className = 'source-details';

  const summary = document.createElement('summary');
  summary.className = 'source-summary';

  if (source.has_cover) {
    const coverImg = document.createElement('img');
    coverImg.src = `/api/source/${source.index}/cover`;
    coverImg.alt = '';
    coverImg.className = 'source-cover';
    coverImg.loading = 'lazy';
    summary.appendChild(coverImg);
  }

  const titleSpan = document.createElement('span');
  titleSpan.textContent = source.name;
  titleSpan.className = 'source-title';

  summary.appendChild(titleSpan);
  if (source.kind === 'playlist') {
    const kindBadge = document.createElement('span');
    kindBadge.textContent = 'M3U';
    kindBadge.className = 'source-kind';
    kindBadge.title = 'Playlist';
    summary.appendChild(kindBadge);
  }
  summary.insertAdjacentHTML('beforeend', audioFormatHtml(source.format, source.bitrate_kbps));
  details.appendChild(summary);

  // Inner play button (visible when expanded, outside summary for accessibility)
  const innerPlayBtn = document.createElement('button');
  innerPlayBtn.textContent = '▶ Play';
  innerPlayBtn.className = 'source-play-button-inner';
  innerPlayBtn.addEventListener('click', () => {
    playSource(sourceWrapper.sourceIndex);
  });
  details.appendChild(innerPlayBtn);

  const trackList = document.createElement('ul');
  trackList.className = 'track-list';
  trackList.innerHTML = '<li>Loading...</li>';
  details.appendChild(trackList);

  // The track buttons only carry their track index, so the row survives a
  // shifting source index without having to be re-rendered.
  trackList.addEventListener('click', (event) => {
    const button = event.target.closest('button');
    if (!button || !button.dataset.trackIndex) return;
    const trackIndex = Number(button.dataset.trackIndex);
    if (button.classList.contains('track-play-button')) {
      playSourceTrack(sourceWrapper.sourceIndex, trackIndex);
    } else if (button.classList.contains('track-download-button')) {
      downloadTrack(sourceWrapper.sourceIndex, trackIndex);
    } else {
      addToQueue(sourceWrapper.sourceIndex, trackIndex);
    }
  });

  // Play button outside details/summary for accessibility
  const playBtn = document.createElement('button');
  playBtn.textContent = '▶';
  playBtn.className = 'source-play-button';
  playBtn.addEventListener('click', () => {
    playSource(sourceWrapper.sourceIndex);
  });

  // Lazy load tracks when opening
  details.addEventListener('toggle', async () => {
    if (details.open && !details.dataset.loaded) {
      try {
        const trackResponse = await fetch(
          `/api/source/${sourceWrapper.sourceIndex}/tracks`,
        );
        if (!trackResponse.ok) throw new Error('Failed to load tracks');
        const tracks = await trackResponse.json();
        if (tracks.length === 0) {
          trackList.innerHTML = '<li><em>No tracks</em></li>';
        } else {
          trackList.innerHTML = tracks.map(track =>
            `<li>
              <button class="track-play-button" data-track-index="${track.index}">
                <span class="track-title">${escapeHtml(track.title)}</span>
                ${track.artist ? `<span class="track-artist">${escapeHtml(track.artist)}</span>` : ''}
              </button>
              ${audioFormatHtml(track.format, track.bitrate_kbps)}
              <button class="track-queue-button" data-track-index="${track.index}">
                <img src="/icons/queue_music.svg" alt="Add to queue" class="queue-icon">
              </button>
              <button class="track-download-button" data-track-index="${track.index}">
                <img src="/icons/download.svg" alt="Download" class="download-icon">
              </button>
            </li>`
          ).join('');
        }
        details.dataset.loaded = 'true';
      } catch (err) {
        console.error('Error loading tracks:', err);
        trackList.innerHTML = '<li><em>Error loading tracks</em></li>';
      }
    }
  });

  sourceWrapper.appendChild(details);
  sourceWrapper.appendChild(playBtn);
  return sourceWrapper;
}

/// Points an existing row at the index the source now has. Only a cover that
/// has not been fetched yet needs a new URL; one that is already on screen
/// shows the right image no matter which index it was loaded from.
function updateSourceIndex(row, index) {
  if (row.sourceIndex === index) return;
  row.sourceIndex = index;

  const coverImg = row.querySelector('.source-cover');
  if (coverImg && !coverImg.complete) {
    coverImg.src = `/api/source/${index}/cover`;
  }
}

async function loadSources() {
  try {
    const filter = document.getElementById('sourceFilter').value.trim();
    const response = await fetch(`/api/sources?filter=${encodeURIComponent(filter)}`);
    const sources = await response.json();
    const sourcesContainer = document.getElementById('sources');
    document.getElementById('sourcesEmpty').style.display =
      sources.length === 0 && filter ? 'block' : 'none';

    // Move the rows that are already there into their new position instead of
    // recreating them, and only build the ones that are new.
    let previousRow = null;
    for (const source of sources) {
      let row = sourceRows.get(sourceKey(source));
      if (row) {
        updateSourceIndex(row, source.index);
      } else {
        row = createSourceRow(source);
        sourceRows.set(sourceKey(source), row);
      }

      const expectedNext = previousRow ? previousRow.nextSibling : sourcesContainer.firstChild;
      if (row !== expectedNext) {
        sourcesContainer.insertBefore(row, expectedNext);
      }
      previousRow = row;
    }

    // Drop what the filter or a rescan removed.
    const keys = new Set(sources.map(sourceKey));
    for (const [key, row] of sourceRows) {
      if (!keys.has(key)) {
        row.remove();
        sourceRows.delete(key);
      }
    }
  } catch (error) {
    console.error('Error loading sources:', error);
  }
}

/// The format of a track or source with, for lossy formats, the bitrate
/// below it. The server only sends a bitrate for lossy formats.
function audioFormatHtml(format, bitrateKbps) {
  if (!format) return '';
  return `<span class="audio-format">
    <span class="audio-format-name">${escapeHtml(format)}</span>
    ${bitrateKbps ? `<span class="audio-format-bitrate">${bitrateKbps} kbit/s</span>` : ''}
  </span>`;
}

function escapeHtml(str) {
  return str
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#039;');
}

async function playStream(index) {
  await fetch(`/api/play/stream/${index}`, { method: 'POST' });
}

async function playSource(index) {
  await fetch(`/api/play/source/${index}`, { method: 'POST' });
}

async function playSourceTrack(sourceIndex, trackIndex) {
  await fetch(
    `/api/play/source/${sourceIndex}/${trackIndex}`,
    { method: 'POST' },
  );
}

async function playPause() {
  await fetch('/api/play/pause', { method: 'POST' });
}

async function stop() {
  await fetch('/api/stop', { method: 'POST' });
}

async function nextTrack() {
  await fetch('/api/next', { method: 'POST' });
}

async function previousTrack() {
  await fetch('/api/previous', { method: 'POST' });
}

async function loadQueue() {
  try {
    const response = await fetch('/api/queue');
    const queue = await response.json();
    renderQueue(queue);
  } catch (error) {
    console.error('Error loading queue:', error);
  }
}

function renderQueue(queue) {
  const queueList = document.getElementById('queue');
  const queueEmpty = document.getElementById('queueEmpty');
  const clearBtn = document.getElementById('clearQueueBtn');

  if (queue.length === 0) {
    queueList.innerHTML = '';
    queueEmpty.style.display = 'block';
    clearBtn.style.display = 'none';
  } else {
    queueEmpty.style.display = 'none';
    clearBtn.style.display = 'inline-block';
    queueList.innerHTML = queue.map((item, index) => `
      <li class="queue-item">
        <span class="queue-item-position">${index + 1}.</span>
        <div class="queue-item-info">
          <span class="queue-item-title">${escapeHtml(item.track_title)}</span>
          ${item.track_artist ? `<span class="queue-item-artist">${escapeHtml(item.track_artist)}</span>` : ''}
          <span class="queue-item-source">${escapeHtml(item.source_name)}</span>
        </div>
        <button class="queue-remove-button" onclick="removeFromQueue(${index})">Remove</button>
      </li>
    `).join('');
  }
}

async function addToQueue(sourceIndex, trackIndex) {
  try {
    const response = await fetch('/api/queue/add', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ source_index: sourceIndex, track_index: trackIndex }),
    });
    if (!response.ok) {
      const error = await response.text();
      console.error('Error adding to queue:', error);
    }
  } catch (error) {
    console.error('Error adding to queue:', error);
  }
}

// A plain download link, so the browser streams the file to disk and takes
// the filename from the server's Content-Disposition. Built on click because
// the source index can shift while the library is still loading.
function downloadTrack(sourceIndex, trackIndex) {
  const link = document.createElement('a');
  link.href = `/api/source/${sourceIndex}/track/${trackIndex}/download`;
  link.download = '';
  link.click();
}

async function removeFromQueue(index) {
  try {
    const response = await fetch(`/api/queue/remove/${index}`, { method: 'POST' });
    if (!response.ok) {
      const error = await response.text();
      console.error('Error removing from queue:', error);
    }
  } catch (error) {
    console.error('Error removing from queue:', error);
  }
}

async function clearQueue() {
  try {
    await fetch('/api/queue/clear', { method: 'POST' });
  } catch (error) {
    console.error('Error clearing queue:', error);
  }
}

async function uploadFolder() {
  const folderName = document.getElementById('folderName').value.trim();
  const fileInput = document.getElementById('flacFiles');
  const files = fileInput.files;
  const statusDiv = document.getElementById('uploadStatus');
  const uploadButton = document.querySelector('.upload-button');

  // Validation
  if (!folderName) {
    statusDiv.textContent = 'Please enter a folder name';
    statusDiv.className = 'error';
    return;
  }

  if (files.length === 0) {
    statusDiv.textContent = 'Please select at least one FLAC file';
    statusDiv.className = 'error';
    return;
  }

  // Check that all files are FLAC
  for (let i = 0; i < files.length; i++) {
    if (!files[i].name.toLowerCase().endsWith('.flac')) {
      statusDiv.textContent = 'All files must be FLAC format';
      statusDiv.className = 'error';
      return;
    }
  }

  try {
    uploadButton.disabled = true;
    statusDiv.textContent = 'Uploading...';
    statusDiv.className = 'info';

    // Create FormData with files and folder name
    const formData = new FormData();
    formData.append('folderName', folderName);
    for (let i = 0; i < files.length; i++) {
      formData.append(`file-${i}`, files[i], files[i].name);
    }

    const response = await fetch('/api/upload-folder', {
      method: 'POST',
      body: formData,
    });

    if (!response.ok) {
      const error = await response.text();
      throw new Error(error || `Upload failed with status ${response.status}`);
    }

    statusDiv.textContent = 'Folder uploaded successfully!';
    statusDiv.className = 'success';

    // Clear the form
    document.getElementById('folderName').value = '';
    fileInput.value = '';

    // Clear status after a delay (the library is reloaded via SSE)
    setTimeout(() => {
      statusDiv.textContent = '';
    }, 1500);
  } catch (error) {
    console.error('Upload error:', error);
    statusDiv.textContent = `Error: ${error.message}`;
    statusDiv.className = 'error';
  } finally {
    uploadButton.disabled = false;
  }
}

function renderState(state) {
  const symbol = state.mode === "Stopped"
    ? "⏹"
    : (state.mode === "Playing"
      ? "▶️"
      : "⏸️");

  let statusText = `${symbol}`;

  if (state.mode === "Playing" || state.mode === "Paused") {
    if (state.source_info) {
      if (state.source_info.Stream) {
        statusText += ` ${escapeHtml(state.source_info.Stream.stream_name)}`;
      } else if (state.source_info.Track) {
        const info = state.source_info.Track;
        if (info.track_title) {
          statusText += ` ${escapeHtml(info.track_title)}`;
          if (info.artist) {
            statusText += ` - ${escapeHtml(info.artist)}`;
          }
          statusText += ` (${escapeHtml(info.source_name)})`;
        } else {
          statusText += ` ${escapeHtml(info.source_name)}`;
        }
      }
    }
  } else {
    statusText += ` Stopped`;
  }

  document.getElementById('status').innerHTML = statusText;
}

function connectToEvents() {
  const eventSource = new EventSource('/api/notifications');

  eventSource.onmessage = function (event) {
    const data = JSON.parse(event.data);
    
    if (data.type === 'playerState') {
      renderState(data);
    } else if (data.type === 'libraryUpdated') {
      // Sent repeatedly while a scan fills the library, so both lists grow
      // as folders are read.
      loadStreams();
      loadSources();
    } else if (data.type === 'queueUpdated') {
      renderQueue(data.queue);
    }
  }
};

// Initial load
document.addEventListener('DOMContentLoaded', () => {
  loadStreams();
  loadSources();
  loadQueue();
  connectToEvents();
  fetch('/api/state')
    .then(response => response.json())
    .then(renderState)
    .catch(error => console.error('Error fetching initial status:', error));
}); 