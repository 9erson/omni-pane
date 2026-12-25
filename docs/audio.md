# Audio in Omni Pane

## Listen and inspect

Use Space to play or pause, click the channel display to seek, and use Set A and Set B to loop a range. The loop follows the playback timer and can overshoot by a tick. Add marker stores a timestamp for this tab. Next marker also visits WAV cues, FLAC tracks and chapters reported by the container. Loop chapter makes the current interval available for export. Changing the display to a spectrogram keeps the transport and loop intact.

Play mode keeps the in-content action buttons in labeled groups computed by a GPUI-free descriptor (`control_groups()`), so group membership, ordering and gating are pinned by unit tests rather than by the layout: **Selection** — the Set A/Set B/Clear loop button, Clear selection while a range is active, Add marker, Next marker and Loop chapter when markers exist — **Playback** — Next stream for multi-stream files, Cycle solo for multi-channel audio, and the Waveform/Spectrogram toggle — and **File** — Edit a WAV Copy and Cancel export while a conversion runs. The transport pill stays the play/pause home and belongs to no group. Editing verbs (Undo, Redo, Cut, Copy, Paste, Trim, **Effects** with Normalize, Fade In and Fade Out, **Tags** with Edit Audio Metadata… and Copy Audio Technical Details, **Convert** with Edit a WAV Copy, Convert Audio…, Split Audio by Markers / Chapters… and presets, and **Save**) live in the docked tab toolbar instead of the content area or Inspector; tools blocked by a locked WAV length stay visible grayed out with the reason. Export buttons live in File > Export and ⌘K. Every button dispatches the same registered `AudioCommand` as the palette, shortcuts and context menu.

Exactly one waveform is drawn: the shared timeline canvas, in both Play and Edit modes. The transport's seek bar is a plain progress track — unplayed track, accent fill for the played portion and a distinct playhead marker at the current position — and clicking it seeks without selecting.

The Inspector separates format, stream codec, bit depth, channel layout and tags when available. Copy Audio Technical Details copies the displayed fields. Analysis covers up to 30 minutes. The view leaves the remaining timeline blank and labels the unavailable tail. Peak, RMS level and the count of samples reaching full scale refer to the analyzed portion. The count flags potential clipping. The waveform shows up to eight channels. The spectrogram samples short windows of the first channel and serves as an overview.

## Edit and save

One shared canvas serves Play and Edit: the same timeline, selection and transport stay live across the mode switch, and playback continues over the edited samples. Edit requires a writable PCM16 RIFF/WAVE file up to 128 MiB. Drag over the waveform to select, or click to set the paste point. `[` pins the selection start and `]` pins the end at the playhead; Escape clears the selection. Select All selects the whole timeline.

Every edit verb — Cut, Copy, Paste, Trim, Normalize, Fade In, Fade Out, Undo, Redo and Select All — is one registered `AudioCommand`. The docked tab toolbar, Command Palette, Shortcuts cheatsheet, right-click context menu and the standard workspace shortcuts (⌘Z undo, ⌘⇧Z redo, ⌘X cut, ⌘C copy, ⌘V paste, ⌘A select all) all dispatch the same commands, so availability and behavior are identical everywhere. The standard verbs act on the audio buffer whenever the audio viewer holds focus; a focused inline tag field keeps its usual text editing keys. Fades, normalization, cuts, trims and pastes share one undo history, and every change re-renders the waveform, spectrogram and meters.

Save preserves RIFF chunks, their order and padding; ⌘S saves pending edits in place. When a cue, loop or unrecognized chunk might depend on sample positions, editing keeps the timeline length fixed and Cut, Paste, Trim, Fade In and Fade Out stay grayed out on the toolbar with the reason (and omitted from ⌘K). Export a selection to start a new timeline. Save checks the loaded revision, including a fingerprint of the entire file, even after a disk change has been reported. If the file changed, select all and export a WAV copy to keep both versions.

The Edit-mode header labels how saves work for the open format: Save in place (native PCM/float WAV), Save in place · FFmpeg (compressed formats re-encoded in place), Copy only (no in-place save; export a `-copy` instead) or Save unavailable.

## Export a copy

Edit a WAV Copy creates a sibling PCM16 file and opens it for editing. The toolbar's **Convert** group and command palette also offer WAV, FLAC, AAC in M4A, MP3 and tag JSON. The palette includes Opus, cover PNG, AAC stream extraction, raw AAC remux to M4A and Cancel Audio Export. Files use a `-copy` suffix and a number when needed. Publishing requires a writable source directory and a filesystem supporting hard links.

Audio conversions in Edit use the selected samples from the current buffer. In Play they use the full unsaved buffer if one exists, otherwise the selected stream on disk or its A/B interval. Solo affects monitoring. AAC extraction and remux use the entire compatible disk stream. Artwork and tag reports come from the source. These fields are temporary export options.

Converted audio omits original tags, artwork, cue points and extra chunks. PCM16 conversion reduces higher bit depths. Lossless encoding of a decoded lossy recording cannot recover missing detail. AAC, MP3 and Opus listening copies use lossy encoding.

## Edit tags and cover art

`Edit Audio Metadata…` (the toolbar's Tags group, context menu, ⌘K and the Explorer menu) edits Title, Artist, Album, Album Artist, Track and Disc Number (`n` or `n/total`), Year, Genre, Composer, Comment and the cover (PNG or JPEG, up to 10 MiB) in MP3, FLAC, M4A/MP4, OGG Vorbis, Opus, AIFF and WAV. Audio is not re-encoded and FFmpeg is not needed. It acts on the Explorer multi-selection, otherwise on the active audio tab.

With several files, a field they agree on is shown and a field they disagree on is left blank. Only what you change is written, so per-file titles and track numbers survive. **Clear all** removes a differing field. Replacing or removing the cover affects the front or untyped picture; back covers and other pictures stay.

**Save** tags a private copy, reads it back and renames it over the original. It is refused if the file changed on disk since the sheet read it, if it is a link or read-only, or if an open tab holds unsaved audio edits of it. **Save Copy** writes a numbered `-copy` sibling and never replaces a file. A batch continues past a file that fails, and the sheet stays open with the first error and your values.

Saving updates every tag the file already has (for example ID3v1 beside ID3v2). WAV gets both an ID3v2 chunk and an INFO list. Several values in one field are shown joined with `; `, and editing that field writes them as one value. Raw AAC and CAF are not supported.

## Optional tools and limits

Built-in decoders handle common WAV, MP3, FLAC, Vorbis and AAC streams. Local FFmpeg and ffprobe add metadata, stream selection, solo, indexed raw AAC playback, Opus, ALAC, AIFF and CAF support, and additional export formats. Omni Pane checks `/opt/homebrew/bin`, `/usr/local/bin` and `/usr/bin`. Available codecs depend on the installed binaries. Without them, supported built-in decoders can still produce PCM16 editing copies.

Fallback playback decodes to a temporary WAV before starting. Jobs time out after two minutes. The size limits are 128 MiB for editing copies, 512 MiB for other FFmpeg outputs and 2 MiB for probe reports. Cancelled conversions discard staging files. Temporary playback files are released when replaced or the tab closes.
